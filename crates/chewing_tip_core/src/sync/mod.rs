// SPDX-License-Identifier: GPL-3.0-or-later

//! Keeps the settings and the user's words the same on every computer, through one file in
//! a private repository of the user's own GitHub account.
//!
//! Each computer only ever compares itself with that file, never with another computer.
//! `merge` decides, `local` reads and writes the user's files, `github` talks to GitHub,
//! `setup` is the first-time flow, and this file runs one sync from start to end.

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

use self::github::{Account, Github, Place, Token};
use self::local::{Files, Here, Refused, replace_file};
use self::merge::{Changes, Doc, Items, Saved, Values, first_known, merge_doc, stamp};

pub use self::github::{Error, LOGIN_PAGE};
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
    /// What this computer had after the last sync, with the time of every change.
    known: Doc,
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
}

pub struct Syncer {
    files: Files,
    /// Where this module keeps its own files.
    dir: PathBuf,
    computer: String,
    secret: Box<dyn Secret>,
    github: Github,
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
        }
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
                state.signed_out = false;
            }
            Err(e) => {
                state.error = e.to_string();
                state.signed_out = *e == Error::SignedOut;
            }
        }
        self.save(&state)?;
        result.map(drop)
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

    fn exchange(&self, state: &mut State, asked: Asked) -> Result<String, Error> {
        // Even if GitHub cannot be reached, remember when these changes were made.
        let before = state.known.clone();
        state.known = self.look(state)?.1;
        if state.known != before {
            self.save(state)?;
        }

        let token = self.token()?;
        state.place = self.github.check_place(&token, state.place.id)?;
        let mut downloaded = Changes::default();
        for _ in 0..5 {
            let saved = self.github.read(&token, &state.place)?;
            let (mut cloud, version) = match &saved {
                Some((content, version)) => (
                    merge::parse(content).map_err(Error::Other)?.0,
                    Some(version.as_str()),
                ),
                None => (Doc::default(), None),
            };
            // Look again: the user may have added a word while GitHub was answering.
            let (here, mine) = self.look(state)?;
            let cloud_settings = cloud.settings.clone();
            if !state.include_settings {
                cloud.settings = mine.settings.clone();
            }
            let mut merged = merge_doc(&mine, &cloud);
            let refused = self
                .files
                .write(&here, &merged, state.include_settings)
                .map_err(disk)?;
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
                include_settings: true,
                auto_upload: true,
                last_sync: 0,
                last_result: String::new(),
                error: String::new(),
                signed_out: false,
                not_uploaded: Changes::default(),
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
    /// burst of saves end in a single sync.
    pub fn run_quietly(&self, settle: Duration) {
        if !self.is_set_up() {
            return;
        }
        if !settle.is_zero() {
            let Ok(waiting) = File::create(self.dir.join("waiting.lock")) else {
                return;
            };
            match waiting.try_lock() {
                Ok(()) => sleep(settle),
                // Another one is about to start and will see this change too.
                Err(TryLockError::WouldBlock) => return,
                Err(TryLockError::Error(_)) => {}
            }
        }
        for wait in [20, 60, 0] {
            match self.run(Asked::Automatically) {
                Err(Error::Offline) if wait > 0 => sleep(Duration::from_secs(wait)),
                _ => return,
            }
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
