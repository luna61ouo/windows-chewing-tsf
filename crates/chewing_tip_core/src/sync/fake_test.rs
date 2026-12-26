// SPDX-License-Identifier: GPL-3.0-or-later

//! Two folders pretending to be two computers, and a small server pretending to be GitHub:
//! what happens when one of the computers is damaged or has something planted in it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::{fs, thread};

use base64::{Engine, prelude::BASE64_STANDARD};
use serde_json::json;

use super::*;

/// Every upload: content and message. The id of an upload is its number, in hex.
type Uploads = Arc<Mutex<Vec<(String, String)>>>;

fn answer(stream: TcpStream, uploads: &Uploads) -> Option<()> {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let line = line.trim().to_lowercase();
        if let Some(n) = line.strip_prefix("content-length:") {
            length = n.trim().parse().ok()?;
        }
        if line.is_empty() {
            break;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let mut uploads = uploads.lock().unwrap();
    let path = first.split(' ').nth(1)?;
    let repo = json!({"id": 1, "full_name": "me/words", "private": true});
    let (status, said) = if first.starts_with("PUT") {
        let body: Value = serde_json::from_slice(&body).ok()?;
        let current = (!uploads.is_empty()).then(|| format!("{:x}", uploads.len()));
        if body["sha"].as_str() != current.as_deref() {
            (409, json!({}))
        } else {
            let content = BASE64_STANDARD.decode(body["content"].as_str()?).ok()?;
            let message = body["message"].as_str()?.to_string();
            uploads.push((String::from_utf8(content).ok()?, message));
            (201, json!({}))
        }
    } else if path.contains("/contents/") {
        let id = match path.split_once("?ref=") {
            Some((_, id)) => usize::from_str_radix(id, 16).ok()?,
            None => uploads.len(),
        };
        match id.checked_sub(1).and_then(|i| uploads.get(i)) {
            Some((content, _)) => {
                let content = BASE64_STANDARD.encode(content);
                let sha = format!("{id:x}");
                (
                    200,
                    json!({"sha": sha, "encoding": "base64", "content": content}),
                )
            }
            None => (404, json!({})),
        }
    } else if path.contains("/commits?") {
        let all = uploads.iter().enumerate().rev().map(|(i, (_, message))| {
            let date = json!({"date": "2026-12-26T00:00:00Z"});
            json!({"sha": format!("{:x}", i + 1), "commit": {"message": message, "committer": date}})
        });
        (200, all.collect())
    } else {
        (200, repo)
    };
    let said = said.to_string();
    let head = format!(
        "HTTP/1.1 {status} x\r\nConnection: close\r\nContent-Length: {}",
        said.len()
    );
    write!(reader.get_mut(), "{head}\r\n\r\n{said}").ok()
}

fn github() -> (String, Uploads) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let uploads = Uploads::default();
    let theirs = uploads.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            answer(stream.unwrap(), &theirs);
        }
    });
    (url, uploads)
}

struct SignedIn;
impl Secret for SignedIn {
    fn load(&self) -> Option<String> {
        Some(r#"{"access":"a","refresh":"r","expires_at":9000000000000}"#.into())
    }
    fn save(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn clear(&self) {}
}

struct Pc {
    dir: tempfile::TempDir,
    sync: Syncer,
}

const ENGLISH: &str = "english_words.txt";
const CHINESE: &str = "user_dict.csv";
const SETTINGS: &str = "tsf_config.toml";
const PLANTED: &str = "[[keybind]]\nkey = \"F9\"\naction = \"text\"\nparam = \"calc\\n\"\n";

impl Pc {
    fn new(name: &str, url: &str) -> Pc {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let mut sync = Syncer::new(
            dir.path().into(),
            |_| true,
            state,
            name.into(),
            Box::new(SignedIn),
        );
        sync.github.api = url.into();
        let pc = Pc { dir, sync };
        pc.put(ENGLISH, "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n");
        pc.put(CHINESE, "露娜,ㄌㄨˋ ㄋㄚˋ,0\n");
        pc.put(SETTINGS, "cand_per_page = 9\nkeybind = []\n");
        pc
    }
    fn bind(&self) {
        self.bind_with(false)
    }
    fn bind_with(&self, upload_settings: bool) {
        let account = Account {
            name: "me".into(),
            id: 1,
        };
        let place = Place {
            id: 1,
            name: "me/words".into(),
        };
        let token = self.sync.token().unwrap();
        self.sync
            .bind(&account, &place, &token, upload_settings)
            .unwrap();
    }
    fn put(&self, f: &str, s: &str) {
        fs::write(self.dir.path().join(f), s).unwrap()
    }
    fn get(&self, f: &str) -> String {
        fs::read_to_string(self.dir.path().join(f)).unwrap()
    }
    fn count(&self) -> usize {
        self.get(ENGLISH).lines().count()
    }
    fn auto(&self) -> Status {
        self.sync.run(Asked::Automatically).unwrap();
        self.sync.status()
    }
    fn answer(&self, agree: bool) {
        let question = self.sync.status().question.unwrap();
        self.sync.answer(&question, agree).unwrap();
    }
}

fn two() -> (Pc, Pc, Uploads) {
    let (url, uploads) = github();
    let (a, b) = (Pc::new("A", &url), Pc::new("B", &url));
    a.bind();
    b.bind();
    assert_eq!(a.auto().last_result, "兩邊一樣");
    (a, b, uploads)
}

#[test]
fn an_emptied_file_is_not_passed_on_until_the_user_says_so() {
    let (a, b, uploads) = two();
    let before = uploads.lock().unwrap().len();
    a.put(ENGLISH, "");
    let status = a.auto();
    assert!(matches!(&status.question, Some(Question::DeletedHere { words }) if words.len() == 8));
    assert!(!status.error.is_empty());
    a.auto();
    assert_eq!(uploads.lock().unwrap().len(), before);
    assert_eq!((b.auto().question, b.count()), (None, 8));

    a.answer(false);
    assert_eq!((a.count(), a.sync.status().question), (8, None));
    assert_eq!(a.sync.status().error, "");

    // It was the user: gone here, and the other computer asks as well.
    a.put(ENGLISH, "");
    a.auto();
    a.answer(true);
    assert_eq!((a.count(), a.sync.status().error.as_str()), (0, ""));
    let status = b.auto();
    assert!(matches!(&status.question, Some(Question::DeletedElsewhere { by, .. }) if by == "A"));
    assert_eq!(b.count(), 8);
    b.answer(true);
    assert_eq!((b.count(), b.sync.status().question), (0, None));
}

#[test]
fn words_deleted_elsewhere_can_be_kept_and_come_back_there() {
    let (a, b, _) = two();
    a.put(ENGLISH, "one\n");
    a.auto();
    a.answer(true);
    b.auto();
    b.answer(false);
    assert_eq!((b.count(), b.sync.status().question), (8, None));
    a.auto();
    assert_eq!(a.count(), 8);
}

#[test]
fn a_planted_shortcut_waits_and_can_be_thrown_out_everywhere() {
    let (a, b, _) = two();
    a.put(SETTINGS, &format!("cand_per_page = 7\n{PLANTED}"));
    a.auto();
    let status = b.auto();
    let Some(Question::Shortcuts { texts, by, .. }) = &status.question else {
        panic!("{status:?}");
    };
    assert_eq!((texts[0].as_str(), by.as_str()), ("F9 → calc\n", "A"));
    // The rest goes on, and it is still being asked next time.
    assert!(status.error.is_empty() && b.get(SETTINGS).contains("cand_per_page = 7"));
    assert!(!b.get(SETTINGS).contains("calc"));
    b.put(ENGLISH, &format!("{}nine\n", b.get(ENGLISH)));
    assert!(b.auto().question.is_some());
    assert!(!b.get(SETTINGS).contains("calc"));
    a.auto();
    assert!(a.get(ENGLISH).contains("nine") && a.get(SETTINGS).contains("calc"));

    b.answer(false);
    assert_eq!(b.sync.status().question, None);
    a.auto();
    assert!(!a.get(SETTINGS).contains("calc"));
}

#[test]
fn a_wanted_shortcut_arrives_after_a_yes() {
    let (a, b, _) = two();
    a.put(SETTINGS, &format!("cand_per_page = 9\n{PLANTED}"));
    a.auto();
    b.auto();
    b.answer(true);
    assert!(b.get(SETTINGS).contains("calc"));
    assert_eq!(b.auto().question, None);
    assert_eq!(a.auto().last_result, "兩邊一樣");
}

#[test]
fn planted_words_are_shown_and_going_back_removes_them_everywhere() {
    let (a, b, _) = two();
    a.put(CHINESE, "露娜,ㄌㄨˋ ㄋㄚˋ,0\n假網址,ㄋㄧˇ ㄏㄠˇ,10\n");
    a.put(SETTINGS, "cand_per_page = 5\nkeybind = []\n");
    a.auto();
    let received = &b.auto().received[0];
    assert_eq!((received.by.as_str(), received.settings), ("A", 1));
    assert_eq!(received.added, ["假網址,ㄋㄧˇ ㄏㄠˇ"]);

    let versions = b.sync.versions().unwrap();
    assert!(versions[0].what.contains("1 個中文詞"), "{versions:?}");
    // Something the user added later is also undone: everything is as it was then.
    b.sync.restore(&versions[1].id).unwrap();
    assert!(!b.get(CHINESE).contains("假網址") && b.get(CHINESE).contains("露娜"));
    assert!(b.get(SETTINGS).contains("cand_per_page = 9"));
    a.auto();
    assert!(!a.get(CHINESE).contains("假網址"));
    assert!(a.get(SETTINGS).contains("cand_per_page = 9"));
    assert_eq!(b.auto().last_result, "兩邊一樣");

    // Going back can itself be undone.
    let versions = b.sync.versions().unwrap();
    b.sync.restore(&versions[1].id).unwrap();
    assert!(b.get(CHINESE).contains("假網址"));
    assert!(b.sync.restore("../x").is_err());
}

#[test]
fn a_time_in_the_far_future_does_not_win_forever() {
    let (a, b, uploads) = two();
    let (mut text, _) = uploads.lock().unwrap().last().unwrap().clone();
    let from = text.find("\"cand_per_page\": {\"at\":").unwrap() + 23;
    let to = from + text[from..].find(',').unwrap();
    text.replace_range(from..to, &u64::MAX.to_string());
    text = text.replace("\"value\":9", "\"value\":3");
    uploads.lock().unwrap().push((text, "planted".into()));
    a.auto();
    assert!(a.get(SETTINGS).contains("cand_per_page = 3"));
    a.put(SETTINGS, "cand_per_page = 8\nkeybind = []\n");
    a.auto();
    b.auto();
    assert!(a.get(SETTINGS).contains("cand_per_page = 8"));
}

#[test]
fn a_device_with_words_only_leaves_the_settings_alone() {
    let (a, b, uploads) = two();
    let url = a.sync.github.api.clone();
    let mut quest = Pc::new("Quest", &url);
    quest.sync = quest.sync.words_only();
    for file in [SETTINGS, ENGLISH, CHINESE] {
        fs::remove_file(quest.dir.path().join(file)).unwrap();
    }
    let settings = || {
        let all = uploads.lock().unwrap();
        merge::parse(all.last().unwrap().0.as_bytes()).unwrap().0.settings
    };
    a.put(SETTINGS, "cand_per_page = 6\nkeybind = []\n");
    a.auto();
    let before = settings();
    assert!(!before.is_empty());

    // What setting up does when no settings differ, as there are none here.
    quest.bind_with(true);
    assert_eq!(settings(), before);
    assert_eq!(quest.count(), a.count());
    assert!(!quest.dir.path().join(SETTINGS).exists());
    quest.put(ENGLISH, &format!("{}quest\n", quest.get(ENGLISH)));
    quest.auto();
    assert_eq!(settings(), before);
    a.auto();
    b.auto();
    assert!(a.get(ENGLISH).contains("quest") && b.get(ENGLISH).contains("quest"));
    assert!(a.get(SETTINGS).contains("cand_per_page = 6"));

    // Going back to an earlier version there takes only the words along.
    let versions = quest.sync.versions().unwrap();
    quest.sync.restore(&versions[1].id).unwrap();
    assert_eq!(settings(), before);
    a.auto();
    assert!(!a.get(ENGLISH).contains("quest") && a.get(SETTINGS).contains("cand_per_page = 6"));
}
