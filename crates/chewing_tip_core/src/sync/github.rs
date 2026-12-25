// SPDX-License-Identifier: GPL-3.0-or-later

//! The few GitHub calls the sync needs, straight from the user's computer to the user's own
//! account. The app has no client secret and no private key: nobody but the user can get at
//! what is stored, us included.

use std::time::Duration;

use base64::{Engine, prelude::BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ureq::Agent;

/// Public by design: it only says which app is asking.
const CLIENT_ID: &str = "Iv23liehEoP6qViRaCYT";
const APP_PAGE: &str = "https://github.com/apps/luna-ime-sync";
pub const REPO_NAME: &str = "luna-ime-sync";
const FILE: &str = "luna-ime.json";
const MAX_FILE: u64 = 64 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub enum Error {
    /// No answer from GitHub; trying again later may help.
    Offline,
    /// The user has to sign in again.
    SignedOut,
    /// Someone else saved in between: read again, merge again.
    Conflict,
    /// The repository is gone, or the permission was taken back.
    NoPlace,
    /// Anyone could read it.
    Public,
    /// Stopped until the user has answered.
    Asking,
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Error::Offline => "連不上 GitHub，過一陣子會自動再試",
            Error::SignedOut => "GitHub 的登入失效了，請重新登入",
            Error::Conflict => "別的電腦正好也在同步，請再試一次",
            Error::NoPlace => {
                "GitHub 上找不到存放的地方：可能被刪掉，或收回了權限。請解除綁定，再綁定一次"
            }
            Error::Public => {
                "存放的地方是公開的，別人看得到你的字庫，所以先不同步。\
                 請到 GitHub 把它改成 Private（私人）"
            }
            Error::Asking => "同步先停下來，等你決定",
            Error::Other(text) => text,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Token {
    access: String,
    refresh: String,
    /// Milliseconds since 1970.
    expires_at: u64,
}

impl Token {
    fn from(answer: &Value, now: u64) -> Option<Token> {
        let text = |name| Some(answer.get(name)?.as_str()?.to_string());
        Some(Token {
            access: text("access_token")?,
            refresh: text("refresh_token")?,
            expires_at: now + answer.get("expires_in")?.as_u64()? * 1000,
        })
    }
    pub fn expired(&self, now: u64) -> bool {
        now + 5 * 60 * 1000 > self.expires_at
    }
}

pub struct DeviceCode {
    pub user_code: String,
    device_code: String,
    pub interval: Duration,
}

pub enum Login {
    Waiting,
    SlowDown,
    Expired,
    Denied,
    Done(Token),
}

#[derive(Clone, Debug)]
pub struct Account {
    pub name: String,
    pub id: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub id: u64,
    /// `account/repository`; follows a rename on GitHub.
    pub name: String,
}

/// One upload in the history of the file.
#[derive(Clone, Debug, Serialize)]
pub struct Version {
    pub id: String,
    /// As GitHub writes it: `2026-12-24T10:44:52Z`.
    pub at: String,
    /// `computer：what changed`
    pub what: String,
}

pub struct Github {
    agent: Agent,
    /// Without a slash at the end; the tests have their own.
    pub(super) api: String,
}

/// How a call was answered, before anyone decides what the status means here.
struct Answer {
    status: u16,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Result<Value, Error> {
        serde_json::from_slice(&self.body).map_err(|_| self.unexpected())
    }
    fn unexpected(&self) -> Error {
        let said = serde_json::from_slice::<Value>(&self.body)
            .ok()
            .and_then(|v| Some(v.get("message")?.as_str()?.to_string()))
            .unwrap_or_default();
        match self.status {
            401 => Error::SignedOut,
            403 if said.contains("rate limit") => {
                Error::Other("GitHub 說太頻繁了，過一陣子會自動再試".into())
            }
            403 | 404 => Error::NoPlace,
            500.. => Error::Other(format!("GitHub 暫時有問題（{}），會自動再試", self.status)),
            status => Error::Other(format!("GitHub 沒有接受（{status}）{said}")),
        }
    }
}

impl Default for Github {
    fn default() -> Self {
        Github {
            agent: crate::http::agent(|config| {
                config
                    .http_status_as_error(false)
                    .user_agent("luna-ime-sync")
            }),
            api: "https://api.github.com".into(),
        }
    }
}

impl Github {
    fn finish(
        answer: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<Answer, Error> {
        let mut answer = answer.map_err(|e| {
            log::error!("GitHub: {e}");
            Error::Offline
        })?;
        Ok(Answer {
            status: answer.status().as_u16(),
            body: answer
                .body_mut()
                .with_config()
                .limit(MAX_FILE)
                .read_to_vec()
                .map_err(|e| {
                    log::error!("GitHub: {e}");
                    Error::Offline
                })?,
        })
    }

    /// The sign-in endpoints; values are codes and ids that need no escaping.
    fn sign_in(&self, path: &str, fields: &[(&str, &str)]) -> Result<Value, Error> {
        let form: Vec<String> = fields.iter().map(|(k, v)| format!("{k}={v}")).collect();
        Self::finish(
            self.agent
                .post(format!("https://github.com/login/{path}"))
                .header("Accept", "application/json")
                .content_type("application/x-www-form-urlencoded")
                .send(form.join("&")),
        )?
        .json()
    }

    fn get(&self, token: &Token, path: &str, accept: &str) -> Result<Answer, Error> {
        Self::finish(
            self.agent
                .get(format!("{}{path}", self.api))
                .header("Authorization", format!("Bearer {}", token.access))
                .header("Accept", accept)
                .header("X-GitHub-Api-Version", "2022-11-28")
                .call(),
        )
    }

    fn get_json(&self, token: &Token, path: &str) -> Result<Value, Error> {
        let answer = self.get(token, path, "application/vnd.github+json")?;
        match answer.status {
            200 => answer.json(),
            _ => Err(answer.unexpected()),
        }
    }

    pub fn start_login(&self) -> Result<DeviceCode, Error> {
        let answer = self.sign_in("device/code", &[("client_id", CLIENT_ID)])?;
        let text = |name: &str| Some(answer.get(name)?.as_str()?.to_string());
        (|| {
            Some(DeviceCode {
                user_code: text("user_code")?,
                device_code: text("device_code")?,
                interval: Duration::from_secs(answer.get("interval")?.as_u64()?),
            })
        })()
        .ok_or_else(|| Error::Other("GitHub 沒有給登入代碼，請稍後再試".into()))
    }

    pub fn check_login(&self, code: &DeviceCode, now: u64) -> Result<Login, Error> {
        let answer = self.sign_in(
            "oauth/access_token",
            &[
                ("client_id", CLIENT_ID),
                ("device_code", &code.device_code),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ],
        )?;
        if let Some(token) = Token::from(&answer, now) {
            return Ok(Login::Done(token));
        }
        match answer.get("error").and_then(Value::as_str) {
            Some("authorization_pending") => Ok(Login::Waiting),
            Some("slow_down") => Ok(Login::SlowDown),
            Some("expired_token") => Ok(Login::Expired),
            Some("access_denied") => Ok(Login::Denied),
            other => Err(Error::Other(format!(
                "GitHub 登入沒有成功（{}）",
                other.unwrap_or("沒有說原因")
            ))),
        }
    }

    /// Each refresh code works once, so the new token must be stored before anything else.
    pub fn renew(&self, token: &Token, now: u64) -> Result<Token, Error> {
        let answer = self.sign_in(
            "oauth/access_token",
            &[
                ("client_id", CLIENT_ID),
                ("grant_type", "refresh_token"),
                ("refresh_token", &token.refresh),
            ],
        )?;
        match Token::from(&answer, now) {
            Some(token) => Ok(token),
            None if answer.get("error").is_some() => Err(Error::SignedOut),
            None => Err(Error::Offline),
        }
    }

    pub fn account(&self, token: &Token) -> Result<Account, Error> {
        let user = self.get_json(token, "/user")?;
        match (user["login"].as_str(), user["id"].as_u64()) {
            (Some(name), Some(id)) => Ok(Account {
                name: name.into(),
                id,
            }),
            _ => Err(Error::Other("GitHub 沒有說是哪個帳號".into())),
        }
    }

    /// The repository the user lets us use, if that has been set up, on this computer or
    /// another one. Also returns the page where the permission is given.
    pub fn find_place(
        &self,
        token: &Token,
        account: &Account,
    ) -> Result<(Option<Place>, String), Error> {
        let found = self.get_json(token, "/user/installations?per_page=100")?;
        let own = found["installations"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| i["account"]["id"].as_u64() == Some(account.id));
        let Some(installation) = own.and_then(|i| i["id"].as_u64()) else {
            let page = format!(
                "{APP_PAGE}/installations/new/permissions?target_id={}",
                account.id
            );
            return Ok((None, page));
        };
        let page = format!("https://github.com/settings/installations/{installation}");
        let answer = self.get(
            token,
            &format!("/repos/{}/{REPO_NAME}", account.name),
            "application/vnd.github+json",
        )?;
        let place = match answer.status {
            200 => Some(place(&answer.json()?)?),
            // The user may have picked another name; only guess when there is one choice.
            404 => {
                let repos = self.get_json(
                    token,
                    &format!("/user/installations/{installation}/repositories?per_page=2"),
                )?;
                match repos["repositories"].as_array().map(Vec::as_slice) {
                    Some([only]) => Some(place(only)?),
                    _ => None,
                }
            }
            _ => return Err(answer.unexpected()),
        };
        Ok((place, page))
    }

    /// Where the repository is now; it may have been renamed, or made public.
    pub fn check_place(&self, token: &Token, id: u64) -> Result<Place, Error> {
        place(&self.get_json(token, &format!("/repositories/{id}"))?)
    }

    /// The latest uploads, newest first.
    pub fn versions(&self, token: &Token, place: &Place) -> Result<Vec<Version>, Error> {
        let path = format!("/repos/{}/commits?path={FILE}&per_page=50", place.name);
        let found = self.get_json(token, &path)?;
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        Ok(found
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| Version {
                id: text(&v["sha"]),
                at: text(&v["commit"]["committer"]["date"]),
                what: text(&v["commit"]["message"]),
            })
            .collect())
    }

    /// The content and the version it is; `None`: nothing saved yet.
    pub fn read(&self, token: &Token, place: &Place) -> Result<Option<(Vec<u8>, String)>, Error> {
        self.read_at(token, place, "")
    }

    /// `id`: of a `Version`; empty: the latest.
    pub fn read_at(
        &self,
        token: &Token,
        place: &Place,
        id: &str,
    ) -> Result<Option<(Vec<u8>, String)>, Error> {
        let mut path = format!("/repos/{}/contents/{FILE}", place.name);
        if !id.is_empty() {
            if !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Error::NoPlace);
            }
            path.push_str(&format!("?ref={id}"));
        }
        let answer = self.get(token, &path, "application/vnd.github+json")?;
        if answer.status == 404 {
            return Ok(None);
        }
        if answer.status != 200 {
            return Err(answer.unexpected());
        }
        let file = answer.json()?;
        let strange = || Error::Other("GitHub 上的 luna-ime.json 讀不出來".into());
        let version = file["sha"].as_str().ok_or_else(strange)?.to_string();
        // Files over 1 MB come without their content.
        if file["encoding"] == "base64" {
            let text: String = file["content"]
                .as_str()
                .ok_or_else(strange)?
                .split_whitespace()
                .collect();
            let content = BASE64_STANDARD.decode(text).map_err(|_| strange())?;
            return Ok(Some((content, version)));
        }
        let blob = self.get(
            token,
            &format!("/repos/{}/git/blobs/{version}", place.name),
            "application/vnd.github.raw+json",
        )?;
        match blob.status {
            200 => Ok(Some((blob.body, version))),
            _ => Err(blob.unexpected()),
        }
    }

    /// `replaces`: the version this was merged with. Refused when it is no longer current.
    pub fn write(
        &self,
        token: &Token,
        place: &Place,
        content: &str,
        replaces: Option<&str>,
        message: &str,
    ) -> Result<(), Error> {
        let mut body = json!({"message": message, "content": BASE64_STANDARD.encode(content)});
        if let Some(version) = replaces {
            body["sha"] = version.into();
        }
        let answer = Self::finish(
            self.agent
                .put(format!("{}/repos/{}/contents/{FILE}", self.api, place.name))
                .header("Authorization", format!("Bearer {}", token.access))
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .content_type("application/json")
                .send(body.to_string()),
        )?;
        match answer.status {
            200 | 201 => Ok(()),
            409 => Err(Error::Conflict),
            // Created by another computer after we looked.
            422 if replaces.is_none() => Err(Error::Conflict),
            _ => Err(answer.unexpected()),
        }
    }
}

fn place(repo: &Value) -> Result<Place, Error> {
    if repo["private"] != true {
        return Err(Error::Public);
    }
    match (repo["id"].as_u64(), repo["full_name"].as_str()) {
        (Some(id), Some(name)) => Ok(Place {
            id,
            name: name.into(),
        }),
        _ => Err(Error::NoPlace),
    }
}

/// The new repository page with everything filled in, private included.
pub fn create_page() -> String {
    // 露娜輸入法的設定與字庫
    format!(
        "https://github.com/new?name={REPO_NAME}&visibility=private&description=\
         %E9%9C%B2%E5%A8%9C%E8%BC%B8%E5%85%A5%E6%B3%95%E7%9A%84%E8%A8%AD%E5%AE%9A%E8%88%87%E5%AD%97%E5%BA%AB"
    )
}

pub const LOGIN_PAGE: &str = "https://github.com/login/device";
