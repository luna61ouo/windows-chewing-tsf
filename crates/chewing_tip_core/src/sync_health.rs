// SPDX-License-Identifier: GPL-3.0-or-later

//! Whether syncing still works. The hourly task can disappear without a word, so what
//! counts is when it last succeeded. Apart from `sync` because the input method asks, and
//! its 32-bit build has no `sync`; only reads what that one wrote.

use std::fmt;
use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde::de::IgnoredAny;

const MINUTE: u64 = 60 * 1000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// Hourly, so by now it missed a few.
const OVERDUE: u64 = 3 * HOUR;
/// Longer than a sync that waits for the network takes.
const PATIENCE: u64 = 10 * MINUTE;

/// Something only the user can solve.
#[derive(Clone, Debug, PartialEq)]
pub enum Trouble {
    SignedOut,
    Question,
    Stopped { days: u64 },
    NeverWorked,
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Trouble::SignedOut => write!(f, "同步停了，要重新登入 GitHub"),
            Trouble::Question => write!(f, "同步在等你決定"),
            Trouble::Stopped { days } => write!(f, "同步停了 {days} 天，按這裡處理"),
            Trouble::NeverWorked => write!(f, "同步還沒有成功過，按這裡處理"),
        }
    }
}

/// The part of `sync.json` that matters here.
#[derive(Default, Deserialize)]
#[serde(default)]
struct State {
    last_sync: u64,
    error: String,
    signed_out: bool,
    question: Option<IgnoredAny>,
}

impl State {
    /// `None`: not set up, or not readable from this program.
    fn load(dir: &Path) -> Option<State> {
        serde_json::from_slice(&fs::read(dir.join("sync.json")).ok()?).ok()
    }

    fn trouble(&self, now: u64, tried: bool) -> Option<Trouble> {
        let age = now.saturating_sub(self.last_sync);
        match self {
            _ if self.signed_out => Some(Trouble::SignedOut),
            _ if self.question.is_some() => Some(Trouble::Question),
            _ if !tried || age < DAY => None,
            _ if self.last_sync == 0 => Some(Trouble::NeverWorked),
            _ => Some(Trouble::Stopped { days: age / DAY }),
        }
    }
}

/// For a program that syncs by itself while it is used.
pub fn trouble(dir: &Path, now: u64) -> Option<Trouble> {
    let state = State::load(dir)?;
    // No error after a long time: it was just not used.
    state.trouble(now, !state.error.is_empty())
}

#[derive(Debug, Default, PartialEq)]
pub struct Health {
    pub trouble: Option<Trouble>,
    /// Start a sync now; it also puts the hourly task back.
    pub repair: bool,
    /// Look again soon, to notice when it is solved.
    pub watch: bool,
}

/// Where the programs that show the input method agree on who repairs: when that was tried
/// first and last, in a row.
const TRIED: &str = "repair.txt";

pub fn check(dir: &Path, now: u64) -> Health {
    let Some(state) = State::load(dir) else {
        return Health::default();
    };
    let overdue = now.saturating_sub(state.last_sync) >= OVERDUE;
    let waits_for_user = state.signed_out || state.question.is_some();
    if !overdue || waits_for_user {
        let trouble = state.trouble(now, false);
        let watch = trouble.is_some();
        return Health {
            trouble,
            repair: false,
            watch,
        };
    }
    // Older tries say nothing: the computer was off, or it worked in between.
    let tried = tried(dir).filter(|(first, last)| {
        *first > state.last_sync && *last <= now && now - *last < OVERDUE
    });
    let repair = tried.is_none_or(|(_, last)| now - last >= HOUR);
    let first = tried.map_or(now, |(first, _)| first);
    Health {
        trouble: state.trouble(now, now - first >= PATIENCE),
        // Without the note every program would try, over and over.
        repair: repair && fs::write(dir.join(TRIED), format!("{first} {now}")).is_ok(),
        watch: true,
    }
}

fn tried(dir: &Path) -> Option<(u64, u64)> {
    let text = fs::read_to_string(dir.join(TRIED)).ok()?;
    let (first, last) = text.split_once(' ')?;
    Some((first.parse().ok()?, last.parse().ok()?))
}

#[cfg(windows)]
pub use self::here::check_this_computer;
#[cfg(windows)]
pub(crate) use self::here::{PROGRAM, RUN_NOW};

#[cfg(windows)]
mod here {
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};
    use std::{env, io};

    use windows::Win32::System::Threading::CREATE_NO_WINDOW;

    use super::{Health, check};
    use crate::shell::program_dir;

    pub(crate) const PROGRAM: &str = "ChewingPreferences.exe";
    pub(crate) const RUN_NOW: &str = "--sync";

    /// Also starts the repair. Reads one small file, and does not wait for anything.
    pub fn check_this_computer() -> Health {
        let Some(dir) = env::var_os("LOCALAPPDATA") else {
            return Health::default();
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let health = check(&PathBuf::from(dir).join("LunaIME"), now);
        if health.repair
            && let Err(e) = start()
        {
            log::error!("cannot start syncing: {e}");
        }
        health
    }

    fn start() -> io::Result<()> {
        let dir = program_dir().map_err(io::Error::other)?;
        Command::new(dir.join(PROGRAM))
            .arg(RUN_NOW)
            // Not the folder of whatever program the user is typing in.
            .current_dir(dir)
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 100 * DAY;

    fn dir(state: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("sync.json"), state).unwrap();
        dir
    }
    fn synced(at: u64) -> tempfile::TempDir {
        dir(&format!(r#"{{"last_sync":{at},"account":"me"}}"#))
    }

    #[test]
    fn quiet_when_not_set_up_or_fine() {
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(check(empty.path(), NOW), Health::default());
        assert_eq!(check(dir("{ half").path(), NOW), Health::default());
        assert_eq!(check(synced(NOW - 2 * HOUR).path(), NOW), Health::default());
        // A clock that was set back.
        assert_eq!(check(synced(NOW + DAY).path(), NOW), Health::default());
    }

    #[test]
    fn a_missing_task_is_repaired_without_a_word() {
        let d = synced(NOW - 2 * DAY);
        let first = check(d.path(), NOW);
        assert_eq!((first.trouble, first.repair, first.watch), (None, true, true));
        // Another program a moment later leaves it to the first.
        let second = check(d.path(), NOW + MINUTE);
        assert_eq!((second.trouble, second.repair), (None, false));
        fs::write(d.path().join("sync.json"), format!(r#"{{"last_sync":{NOW}}}"#)).unwrap();
        assert_eq!(check(d.path(), NOW + 2 * MINUTE), Health::default());
    }

    #[test]
    fn says_so_when_repairing_does_not_help() {
        let d = synced(NOW - 2 * DAY);
        check(d.path(), NOW);
        let later = check(d.path(), NOW + PATIENCE);
        assert_eq!(later.trouble, Some(Trouble::Stopped { days: 2 }));
        // It keeps trying and keeps saying so, also right after a try.
        let later = check(d.path(), NOW + HOUR);
        assert!(later.repair && later.trouble.is_some());
        assert!(check(d.path(), NOW + HOUR + MINUTE).trouble.is_some());
        // The next day the computer starts without a network yet.
        let morning = check(d.path(), NOW + DAY);
        assert_eq!((morning.trouble, morning.repair), (None, true));
    }

    #[test]
    fn a_few_hours_without_network_are_nothing_to_report() {
        let d = synced(NOW - 5 * HOUR);
        assert!(check(d.path(), NOW).repair);
        assert_eq!(check(d.path(), NOW + PATIENCE).trouble, None);
    }

    #[test]
    fn what_waits_for_the_user_is_said_at_once() {
        for (state, trouble) in [
            (r#""signed_out":true"#, Trouble::SignedOut),
            (r#""question":{"kind":"x","words":["a"]}"#, Trouble::Question),
        ] {
            for age in [HOUR, 9 * DAY] {
                let d = dir(&format!(r#"{{"last_sync":{},{state}}}"#, NOW - age));
                let health = check(d.path(), NOW);
                assert_eq!((health.trouble, health.repair), (Some(trouble.clone()), false));
            }
        }
        let d = dir(&format!(r#"{{"last_sync":{NOW},"question":null}}"#));
        assert_eq!(check(d.path(), NOW), Health::default());
    }

    #[test]
    fn never_worked() {
        let d = dir(r#"{"last_sync":0,"error":"x"}"#);
        assert!(check(d.path(), NOW).repair);
        let later = check(d.path(), NOW + PATIENCE).trouble;
        assert_eq!(later, Some(Trouble::NeverWorked));
    }

    #[test]
    fn a_device_not_used_for_a_week_has_no_trouble() {
        assert_eq!(trouble(synced(NOW - 7 * DAY).path(), NOW), None);
        let failing = |age| dir(&format!(r#"{{"last_sync":{},"error":"x"}}"#, NOW - age));
        assert_eq!(trouble(failing(HOUR).path(), NOW), None);
        let week = trouble(failing(7 * DAY).path(), NOW);
        assert_eq!(week, Some(Trouble::Stopped { days: 7 }));
    }
}
