// SPDX-License-Identifier: GPL-3.0-or-later

//! Setting up on one computer. The window asks every second where things stand; how often
//! GitHub is really asked is decided here.

use std::time::{Duration, Instant};

use serde::Serialize;

use super::github::{Account, DeviceCode, Error, LOGIN_PAGE, Login, Place, Token, create_page};
use super::merge::{self, Doc, Saved};
use super::{Asked, Syncer, now};

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// Type this code on GitHub's page.
    Login {
        code: String,
    },
    /// Make the repository. We cannot see it until the next step, so the user says when.
    Create,
    /// Let the app use that one repository.
    Allow,
    /// GitHub already has settings, and they are not the ones here.
    Choose {
        saved_at: u64,
        saved_by: String,
    },
    Done,
}

struct SignedIn {
    token: Token,
    account: Account,
    allow_page: String,
}

pub struct Setup {
    step: Step,
    code: DeviceCode,
    ask_again: Instant,
    signed_in: Option<SignedIn>,
    place: Option<Place>,
}

const LOOK_EVERY: Duration = Duration::from_secs(3);

impl Setup {
    pub fn start(sync: &Syncer) -> Result<Setup, Error> {
        let code = sync.github.start_login()?;
        Ok(Setup {
            step: Step::Login {
                code: code.user_code.clone(),
            },
            ask_again: Instant::now() + code.interval,
            code,
            signed_in: None,
            place: None,
        })
    }

    pub fn step(&self) -> Step {
        self.step.clone()
    }

    /// The page the current step is about.
    pub fn page(&self) -> String {
        match (&self.step, &self.signed_in) {
            (Step::Create, _) => create_page(),
            (Step::Allow, Some(user)) => user.allow_page.clone(),
            _ => LOGIN_PAGE.into(),
        }
    }

    /// The user says the repository is there.
    pub fn created(&mut self) {
        if self.step == Step::Create {
            self.step = Step::Allow;
        }
    }

    /// It is not in the list on GitHub, so it has not been made after all. We cannot tell:
    /// to us, a repository we may not use and one that is not there look the same.
    pub fn not_created(&mut self) {
        if self.step == Step::Allow {
            self.step = Step::Create;
        }
    }

    pub fn check(&mut self, sync: &Syncer) -> Result<Step, Error> {
        if matches!(self.step, Step::Choose { .. } | Step::Done) || Instant::now() < self.ask_again
        {
            return Ok(self.step());
        }
        let asked = match self.step {
            Step::Login { .. } => self.check_login(sync),
            _ => self.check_place(sync),
        };
        self.ask_again = Instant::now()
            + match self.step {
                Step::Login { .. } => self.code.interval,
                _ => LOOK_EVERY,
            };
        match asked {
            // A hiccup while waiting is not the end of it.
            Err(Error::Offline) => {}
            other => other?,
        }
        Ok(self.step())
    }

    fn check_login(&mut self, sync: &Syncer) -> Result<(), Error> {
        match sync.github.check_login(&self.code, now())? {
            Login::Waiting => Ok(()),
            Login::SlowDown => {
                self.code.interval += Duration::from_secs(5);
                Ok(())
            }
            Login::Expired => {
                *self = Setup::start(sync)?;
                Ok(())
            }
            Login::Denied => Err(Error::Other("你在 GitHub 上按了取消，沒有綁定".into())),
            Login::Done(token) => {
                let account = sync.github.account(&token)?;
                self.signed_in = Some(SignedIn {
                    token,
                    account,
                    allow_page: String::new(),
                });
                self.step = Step::Create;
                self.check_place(sync)
            }
        }
    }

    fn check_place(&mut self, sync: &Syncer) -> Result<(), Error> {
        let Some(user) = &mut self.signed_in else {
            return Ok(());
        };
        let (place, page) = sync.github.find_place(&user.token, &user.account)?;
        user.allow_page = page;
        let Some(place) = place else {
            return Ok(());
        };
        // Signing in again to the same place: carry on where it stopped.
        if let Some(state) = sync.load()?
            && state.place.id == place.id
        {
            sync.locked(|| {
                sync.keep(&user.token)?;
                sync.run_locked(Asked::Automatically)
            })?;
            self.step = Step::Done;
            return Ok(());
        }
        let saved = sync.github.read(&user.token, &place)?;
        let (cloud, saved) = match &saved {
            Some((content, _)) => merge::parse(content).map_err(Error::Other)?,
            None => (Doc::default(), Saved::default()),
        };
        self.place = Some(place);
        let here = sync.files.read().map_err(super::disk)?.settings;
        let differs = here.is_some_and(|here| {
            merge::values(&cloud.settings)
                .iter()
                .any(|(k, v)| here.get(k).is_some_and(|ours| ours != v))
        });
        if differs {
            self.step = Step::Choose {
                saved_at: saved.at,
                saved_by: saved.by,
            };
            return Ok(());
        }
        self.finish(sync, true)
    }

    /// `upload`: the settings here replace those on GitHub; otherwise the other way round.
    /// Words from both sides are kept either way.
    pub fn finish(&mut self, sync: &Syncer, upload: bool) -> Result<(), Error> {
        if let (Some(user), Some(place)) = (&self.signed_in, &self.place) {
            sync.bind(&user.account, place, &user.token, upload)?;
            self.step = Step::Done;
        }
        Ok(())
    }
}
