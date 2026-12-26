// SPDX-License-Identifier: GPL-3.0-or-later

//! Keeps the settings and the user's words the same on every computer, through one file in
//! a private repository of the user's own GitHub account.
//!
//! Each computer only ever compares itself with that file, never with another computer.
//! `merge` decides, `local` reads and writes the user's files, `github` talks to GitHub,
//! `setup` is the first-time flow, and this file runs one sync from start to end.

mod caution;
#[cfg(test)]
mod fake_test;
mod github;
#[cfg(test)]
mod live_test;
mod local;
mod merge;
pub mod setup;
#[cfg(windows)]
mod windows;

use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use self::caution::{SHORTCUTS, many_deleted, new_texts};
use self::github::{Account, Github, Place, Token};
pub use self::local::replace_file;
use self::local::{Files, Here, Refused};
use self::merge::{
    Changes, Doc, Item, Items, Saved, Values, first_known, merge_doc, stamp, values,
};

pub use self::caution::Question;
pub use self::github::{Error, LOGIN_PAGE, Version};
#[cfg(windows)]
pub use self::windows::{
    RUN_LATER, RUN_NOW, keep_running_in_background, run_in_background, saved_something,
};

/// Where the sign-in is kept; not in a file next to the words.
pub trait Secret: Send + Sync {
    fn load(&self) -> Option<String>;
    fn save(&self, secret: &str) -> Result<(), String>;
    fn clear(&self);
}

/// Who asks for a sync.
#[derive(Clone, Copy, PartialEq)]
pub enum Asked {
    /// The button: always upload.
    ByUser,
    /// By the clock or after a save: upload if the user wants that.
    Automatically,
}

/// Everything this computer remembers about syncing. Not there: not set up.
#[derive(Clone, Serialize, Deserialize)]
struct State {
    account: String,
    place: Place,
    #[serde(default = "yes")]
    include_settings: bool,
    #[serde(default = "yes")]
    auto_upload: bool,
    #[serde(default)]
    last_sync: u64,
    #[serde(default)]
    last_result: String,
    #[serde(default)]
    error: String,
    #[serde(default)]
    signed_out: bool,
    /// Changes made here that are not on GitHub yet.
    #[serde(default)]
    not_uploaded: Changes,
    #[serde(default)]
    question: Option<Question>,
    /// The question the user said yes to; forgotten once it has been acted on.
    #[serde(default)]
    agreed: Option<Question>,
    /// Newest first.
    #[serde(default)]
    received: Vec<Received>,
    /// What this computer had after the last sync, with the time of every change.
    known: Doc,
}

impl State {
    /// `Ok`: go ahead.
    fn ask(&mut self, question: Question) -> Result<(), Error> {
        if self.agreed.as_ref().is_some_and(|a| a.covers(&question)) {
            return Ok(());
        }
        self.question = Some(question);
        Err(Error::Asking)
    }
}

/// What came from other computers in one sync, so that the user can see it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Received {
    pub at: u64,
    /// The computer that saved last. With more than two, some of it may be from another.
    pub by: String,
    /// The first of them; `more` says how many are left out.
    pub added: Vec<String>,
    pub deleted: Vec<String>,
    pub more: usize,
    pub settings: usize,
}

impl Received {
    const KEPT: usize = 20;
    const WORDS: usize = 100;

    fn between(before: &Doc, after: &Doc, settings: usize, by: &str) -> Option<Received> {
        let (mut added, mut deleted) = (vec![], vec![]);
        for (before, after) in [
            (&before.english, &after.english),
            (&before.learned, &after.learned),
            (&before.chinese, &after.chinese),
        ] {
            let (before, after) = (values(before), values(after));
            added.extend(after.keys().filter(|k| !before.contains_key(*k)).cloned());
            deleted.extend(before.keys().filter(|k| !after.contains_key(*k)).cloned());
        }
        let more =
            added.len().saturating_sub(Self::WORDS) + deleted.len().saturating_sub(Self::WORDS);
        added.truncate(Self::WORDS);
        deleted.truncate(Self::WORDS);
        (settings + added.len() + deleted.len() > 0).then(|| Received {
            at: now(),
            by: by.into(),
            added,
            deleted,
            more,
            settings,
        })
    }
}

fn yes() -> bool {
    true
}

/// For the settings window.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Status {
    pub provider: Option<&'static str>,
    pub account: String,
    pub place: String,
    /// Milliseconds since 1970; 0: never.
    pub last_sync: u64,
    pub last_result: String,
    pub error: String,
    pub signed_out: bool,
    pub include_settings: bool,
    pub auto_upload: bool,
    /// Ready to show; empty when everything is on GitHub.
    pub not_uploaded: String,
    pub question: Option<Question>,
    pub received: Vec<Received>,
}

pub struct Syncer {
    files: Files,
    /// Where this module keeps its own files.
    dir: PathBuf,
    computer: String,
    secret: Box<dyn Secret>,
    github: Github,
    /// Whether there are settings here to share. The Android version has its own.
    has_settings: bool,
}

const STATE: &str = "sync.json";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn disk(e: impl std::fmt::Display) -> Error {
    Error::Other(format!("讀寫這台電腦的檔案時出錯：{e}"))
}

impl Syncer {
    pub fn new(
        user_dir: PathBuf,
        accepts: fn(&toml::Table) -> bool,
        dir: PathBuf,
        computer: String,
        secret: Box<dyn Secret>,
    ) -> Syncer {
        Syncer {
            files: Files {
                dir: user_dir,
                accepts,
            },
            dir,
            computer,
            secret,
            github: Github::default(),
            has_settings: true,
        }
    }

    /// Only the words; the settings on GitHub are left as they are.
    pub fn words_only(mut self) -> Syncer {
        self.has_settings = false;
        self
    }

    fn load(&self) -> Result<Option<State>, Error> {
        match fs::read(self.dir.join(STATE)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(disk),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(disk(e)),
        }
    }

    fn save(&self, state: &State) -> Result<(), Error> {
        let text = serde_json::to_string(state).map_err(disk)?;
        replace_file(&self.dir.join(STATE), &text).map_err(disk)
    }

    /// One at a time on this computer, across programs: the refresh code of the sign-in
    /// works only once, and two syncs would overwrite each other's memory.
    fn locked<T>(&self, work: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
        fs::create_dir_all(&self.dir).map_err(disk)?;
        let lock = File::create(self.dir.join("sync.lock")).map_err(disk)?;
        lock.lock().map_err(disk)?;
        work()
    }

    pub fn status(&self) -> Status {
        match self.load() {
            Ok(None) => Status::default(),
            Ok(Some(state)) => Status {
                provider: Some("github"),
                account: state.account,
                place: state.place.name,
                last_sync: state.last_sync,
                last_result: state.last_result,
                error: state.error,
                signed_out: state.signed_out,
                include_settings: state.include_settings,
                auto_upload: state.auto_upload,
                not_uploaded: state.not_uploaded.to_string(),
                question: state.question,
                received: state.received,
            },
            Err(e) => Status {
                provider: Some("github"),
                error: e.to_string(),
                ..Status::default()
            },
        }
    }

    pub fn is_set_up(&self) -> bool {
        self.dir.join(STATE).exists()
    }

    fn change(&self, edit: impl FnOnce(&mut State)) -> Result<(), Error> {
        self.locked(|| {
            let Some(mut state) = self.load()? else {
                return Ok(());
            };
            edit(&mut state);
            self.save(&state)
        })
    }

    pub fn set_include_settings(&self, include: bool) -> Result<(), Error> {
        self.change(|s| s.include_settings = include)
    }

    pub fn set_auto_upload(&self, auto_upload: bool) -> Result<(), Error> {
        self.change(|s| s.auto_upload = auto_upload)
    }

    /// Forgets the sign-in and what was synced; nothing the user made is deleted.
    pub fn unbind(&self) -> Result<(), Error> {
        self.locked(|| {
            self.secret.clear();
            match fs::remove_file(self.dir.join(STATE)) {
                Err(e) if e.kind() != ErrorKind::NotFound => Err(disk(e)),
                _ => Ok(()),
            }
        })
    }

    fn token(&self) -> Result<Token, Error> {
        let token: Token = self
            .secret
            .load()
            .and_then(|s| serde_json::from_str(&s).ok())
            .ok_or(Error::SignedOut)?;
        if !token.expired(now()) {
            return Ok(token);
        }
        let token = self.github.renew(&token, now())?;
        self.keep(&token)?;
        Ok(token)
    }

    fn keep(&self, token: &Token) -> Result<(), Error> {
        let text = serde_json::to_string(token).map_err(disk)?;
        self.secret.save(&text).map_err(Error::Other)
    }

    /// One sync. The outcome is also kept for `status`.
    pub fn run(&self, asked: Asked) -> Result<(), Error> {
        self.locked(|| self.run_locked(asked))
    }

    fn run_locked(&self, asked: Asked) -> Result<(), Error> {
        let Some(mut state) = self.load()? else {
            return Ok(());
        };
        let result = self.exchange(&mut state, asked);
        match &result {
            Ok(said) => {
                state.last_sync = now();
                state.last_result = said.clone();
                state.error.clear();
                state.agreed = None;
                state.signed_out = false;
            }
            Err(e) => {
                state.error = e.to_string();
                state.signed_out = *e == Error::SignedOut;
            }
        }
        self.save(&state)?;
        match result {
            // Not a failure; the question is in the state.
            Err(Error::Asking) => Ok(()),
            result => result.map(drop),
        }
    }

    /// `state.known` with what changed on this computer since the last look.
    fn look(&self, state: &State) -> Result<(Here, Doc), Error> {
        let here = self.files.read().map_err(disk)?;
        let known = &state.known;
        // A file that is not there does not mean the user deleted every word in it.
        let section = |known: &Items, here: &Option<Values>, is_words| match here {
            Some(values) => stamp(known, values, now(), is_words),
            None => known.clone(),
        };
        let mine = Doc {
            settings: match state.include_settings {
                true => section(&known.settings, &here.settings, false),
                false => known.settings.clone(),
            },
            english: section(&known.english, &here.english, true),
            learned: section(&known.learned, &here.learned, true),
            chinese: section(&known.chinese, &here.chinese, true),
            other: known.other.clone(),
        };
        Ok((here, mine))
    }

    /// As `look`, but asks first when it finds that a lot was deleted.
    fn look_carefully(&self, state: &mut State) -> Result<(Here, Doc), Error> {
        let (here, mine) = self.look(state)?;
        let words = many_deleted(&state.known, &mine);
        if !words.is_empty() {
            state.ask(Question::DeletedHere { words })?;
        }
        Ok((here, mine))
    }

    /// The user's answer to `question`, then a sync.
    pub fn answer(&self, question: &Question, agree: bool) -> Result<(), Error> {
        self.locked(|| {
            let Some(mut state) = self.load()? else {
                return Ok(());
            };
            // Something else is being asked by now: show that one first.
            if state.question.as_ref() != Some(question) {
                return Ok(());
            }
            state.question = None;
            match question {
                _ if agree => state.agreed = Some(question.clone()),
                Question::DeletedHere { .. } => self.bring_back(&state)?,
                Question::DeletedElsewhere { words, at, .. } => {
                    let at = now().max(at.saturating_add(1));
                    for items in [
                        &mut state.known.english,
                        &mut state.known.learned,
                        &mut state.known.chinese,
                    ] {
                        caution::keep(items, words, at);
                    }
                }
                Question::Shortcuts { item, .. } => {
                    let mine = self.look(&state)?.1.settings.remove(SHORTCUTS);
                    let ours = Item {
                        at: now().max(item.at.saturating_add(1)),
                        value: mine.and_then(|i| i.value).or(Some(Value::Array(vec![]))),
                    };
                    state.known.settings.insert(SHORTCUTS.into(), ours);
                }
            }
            self.save(&state)?;
            self.run_locked(Asked::ByUser)
        })
    }

    /// Writes the words that are gone from the files back into them.
    fn bring_back(&self, state: &State) -> Result<(), Error> {
        let (here, mut mine) = self.look(state)?;
        for (mine, known) in [
            (&mut mine.english, &state.known.english),
            (&mut mine.learned, &state.known.learned),
            (&mut mine.chinese, &state.known.chinese),
        ] {
            for (key, item) in known {
                if item.value.is_some() && mine.get(key).is_none_or(|i| i.value.is_none()) {
                    mine.insert(key.clone(), item.clone());
                }
            }
        }
        self.files.write(&here, &mine, false).map_err(disk)?;
        Ok(())
    }

    /// The uploads that can be gone back to, newest first.
    pub fn versions(&self) -> Result<Vec<Version>, Error> {
        self.locked(|| {
            let state = self.load()?.ok_or(Error::NoPlace)?;
            let token = self.token()?;
            let place = self.github.check_place(&token, state.place.id)?;
            self.github.versions(&token, &place)
        })
    }

    /// Makes everything as it was in that upload, here and then on the other computers. A
    /// change like any other, so it can be undone the same way.
    pub fn restore(&self, id: &str) -> Result<(), Error> {
        self.locked(|| {
            let mut state = self.load()?.ok_or(Error::NoPlace)?;
            let token = self.token()?;
            state.place = self.github.check_place(&token, state.place.id)?;
            let read = |id| match self.github.read_at(&token, &state.place, id)? {
                Some((content, _)) => Ok(merge::parse(&content).map_err(Error::Other)?.0),
                None => Err(Error::NoPlace),
            };
            let (old, cloud) = (read(id)?, read("")?);
            let (here, mine) = self.look(&state)?;
            // Newer than both, or the next sync would undo it.
            let base = merge_doc(&mine, &cloud);
            let back =
                |base: &Items, old: &Items, is_words| stamp(base, &values(old), now(), is_words);
            let wanted = Doc {
                settings: match state.include_settings {
                    true => back(&base.settings, &old.settings, false),
                    false => mine.settings.clone(),
                },
                english: back(&base.english, &old.english, true),
                learned: back(&base.learned, &old.learned, true),
                chinese: back(&base.chinese, &old.chinese, true),
                other: base.other,
            };
            let refused = self
                .files
                .write(&here, &wanted, state.include_settings)
                .map_err(disk)?;
            state.known = without(&wanted, &mine, &refused);
            state.question = None;
            state.agreed = None;
            self.save(&state)?;
            self.run_locked(Asked::ByUser)
        })
    }

    fn exchange(&self, state: &mut State, asked: Asked) -> Result<String, Error> {
        // Even if GitHub cannot be reached, remember when these changes were made.
        let before = state.known.clone();
        state.known = self.look_carefully(state)?.1;
        if state.known != before {
            self.save(state)?;
        }

        let token = self.token()?;
        state.place = self.github.check_place(&token, state.place.id)?;
        let mut downloaded = Changes::default();
        for _ in 0..5 {
            let saved = self.github.read(&token, &state.place)?;
            let ((mut cloud, last), version) = match &saved {
                Some((content, version)) => (
                    merge::parse(content).map_err(Error::Other)?,
                    Some(version.as_str()),
                ),
                None => Default::default(),
            };
            // Look again: the user may have added a word while GitHub was answering.
            let (here, mine) = self.look_carefully(state)?;
            let cloud_settings = cloud.settings.clone();
            if !state.include_settings {
                cloud.settings = mine.settings.clone();
            }
            let mut merged = merge_doc(&mine, &cloud);
            let words = many_deleted(&mine, &merged);
            if !words.is_empty() {
                let at = [&merged.english, &merged.learned, &merged.chinese]
                    .into_iter()
                    .flat_map(|items| words.iter().filter_map(|w| Some(items.get(w)?.at)))
                    .max()
                    .unwrap_or(0);
                let by = last.by.clone();
                state.ask(Question::DeletedElsewhere { words, by, at })?;
            }
            // Held back, unlike the above, without stopping the rest.
            let ours = mine.settings.get(SHORTCUTS);
            let theirs = merged.settings.get(SHORTCUTS);
            let texts = new_texts(ours, theirs);
            let mut question = None;
            let mut wanted = merged.clone();
            if let Some(item) = theirs.filter(|_| !texts.is_empty()) {
                let by = last.by.clone();
                let item = item.clone();
                let new = Question::Shortcuts { texts, by, item };
                if !state.agreed.as_ref().is_some_and(|a| a.covers(&new)) {
                    question = Some(new);
                    match ours {
                        Some(ours) => wanted.settings.insert(SHORTCUTS.into(), ours.clone()),
                        None => wanted.settings.remove(SHORTCUTS),
                    };
                }
            }
            let mut refused = self
                .files
                .write(&here, &wanted, state.include_settings)
                .map_err(disk)?;
            if question.is_some() {
                refused.settings.push(SHORTCUTS.into());
            }
            state.question = question;
            let changed = Changes::between(&mine, &merged);
            downloaded = Changes {
                settings: downloaded.settings
                    + changed.settings.saturating_sub(refused.settings.len()),
                english: downloaded.english + changed.english,
                learned: downloaded.learned + changed.learned,
                chinese: downloaded.chinese + changed.chinese.saturating_sub(refused.chinese.len()),
            };
            // Only now, with the files written: were it the other way round and writing
            // failed, the old files would look like changes made here.
            state.known = without(&merged, &mine, &refused);
            let settings = changed.settings.saturating_sub(refused.settings.len());
            if let Some(new) = Received::between(&mine, &state.known, settings, &last.by) {
                state.received.insert(0, new);
                state.received.truncate(Received::KEPT);
            }
            state.not_uploaded = Changes::between(&cloud, &merged);
            self.save(state)?;

            if !state.include_settings {
                merged.settings = cloud_settings.clone();
                cloud.settings = cloud_settings;
            }
            let upload = merged != cloud || version.is_none();
            if !upload || (asked == Asked::Automatically && !state.auto_upload) {
                return Ok(said(&downloaded, &Changes::default()));
            }
            let uploading = state.not_uploaded;
            let text = merge::render(
                &merged,
                &Saved {
                    at: now(),
                    by: self.computer.clone(),
                },
            );
            let message = format!("{}：{uploading}", self.computer);
            match self.github.write(
                &token,
                &state.place,
                &text,
                version,
                message.trim_end_matches('：'),
            ) {
                Ok(()) => {
                    state.not_uploaded = Changes::default();
                    return Ok(said(&downloaded, &uploading));
                }
                Err(Error::Conflict) => continue,
                Err(e) => return Err(e),
            }
        }
        Err(Error::Conflict)
    }

    /// Starts syncing with `place`. `keep_here`: where the two sides differ, this
    /// computer's version replaces the one on GitHub instead of the other way round.
    fn bind(
        &self,
        account: &Account,
        place: &Place,
        token: &Token,
        keep_here: bool,
    ) -> Result<(), Error> {
        self.locked(|| {
            let cloud = match self.github.read(token, place)? {
                Some((content, _)) => merge::parse(&content).map_err(Error::Other)?.0,
                None => Doc::default(),
            };
            let here = self.files.read().map_err(disk)?;
            let first = |cloud: &Items, here: &Option<Values>| match here {
                Some(values) => first_known(cloud, values, keep_here),
                None => Items::new(),
            };
            let state = State {
                account: account.name.clone(),
                place: place.clone(),
                include_settings: self.has_settings,
                auto_upload: true,
                last_sync: 0,
                last_result: String::new(),
                error: String::new(),
                signed_out: false,
                not_uploaded: Changes::default(),
                question: None,
                agreed: None,
                received: vec![],
                known: Doc {
                    settings: first(&cloud.settings, &here.settings),
                    english: first(&cloud.english, &here.english),
                    learned: first(&cloud.learned, &here.learned),
                    chinese: first(&cloud.chinese, &here.chinese),
                    other: Default::default(),
                },
            };
            self.keep(token)?;
            self.save(&state)?;
            self.run_locked(Asked::ByUser)
        })
    }

    /// For the background: waits for the network after the computer starts, and lets a
    /// burst of saves end in a single sync. `true`: there is a question to show the user
    /// that was not there before.
    pub fn run_quietly(&self, settle: Duration) -> bool {
        if !self.is_set_up() {
            return false;
        }
        if !settle.is_zero() {
            let Ok(waiting) = File::create(self.dir.join("waiting.lock")) else {
                return false;
            };
            match waiting.try_lock() {
                Ok(()) => sleep(settle),
                // Another one is about to start and will see this change too.
                Err(TryLockError::WouldBlock) => return false,
                Err(TryLockError::Error(_)) => {}
            }
        }
        let before = self.status().question;
        for wait in [20, 60, 0] {
            match self.run(Asked::Automatically) {
                Err(Error::Offline) if wait > 0 => sleep(Duration::from_secs(wait)),
                _ => break,
            }
        }
        let after = self.status().question;
        match (&before, &after) {
            (Some(before), Some(after)) => !before.covers(after),
            (_, after) => after.is_some(),
        }
    }
}

/// `merged`, except that items this computer could not take in stay as it knew them, so
/// they are neither uploaded as changes made here nor forgotten.
fn without(merged: &Doc, mine: &Doc, refused: &Refused) -> Doc {
    let mut known = merged.clone();
    let put_back = |known: &mut Items, mine: &Items, keys: &[String]| {
        for key in keys {
            match mine.get(key) {
                Some(item) => known.insert(key.clone(), item.clone()),
                None => known.remove(key),
            };
        }
    };
    put_back(&mut known.settings, &mine.settings, &refused.settings);
    put_back(&mut known.chinese, &mine.chinese, &refused.chinese);
    known
}

fn said(downloaded: &Changes, uploaded: &Changes) -> String {
    let parts: Vec<String> = [("下載", downloaded), ("上傳", uploaded)]
        .into_iter()
        .filter(|(_, c)| c.total() > 0)
        .map(|(what, c)| format!("{what}了 {c}"))
        .collect();
    match parts.is_empty() {
        true => "兩邊一樣".into(),
        false => parts.join("，"),
    }
}
