// SPDX-License-Identifier: GPL-3.0-or-later

//! The user's files on this computer, read into items and written back. Lines and settings
//! this module does not understand stay in the files as they are.

use std::collections::HashSet;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use chewing::user::UserDict;
use chewing::zhuyin::SyllableVec;
use serde_json::Value;
use tempfile::NamedTempFile;

use super::merge::{Doc, Values, values};
use crate::english_words;

const SETTINGS: &str = "tsf_config.toml";
const CHINESE: &str = "user_dict.csv";
/// Only there when the user changed them; synced whole, as if each were one setting.
const SYMBOL_FILES: [&str; 2] = ["symbols.dat", "swkb.dat"];
/// Depends on the screen, or on which computer should try new versions first.
const NOT_SYNCED: [&str; 2] = ["font_size", "auto_check_update_channel"];

pub struct Files {
    pub dir: PathBuf,
    /// Whether the input method would accept these settings; a newer version may use
    /// values this one cannot read, and an unreadable file would reset everything.
    pub accepts: fn(&toml::Table) -> bool,
}

/// `None`: the file is not there, which says nothing about what the user deleted.
#[derive(Default, Debug)]
pub struct Here {
    pub settings: Option<Values>,
    pub english: Option<Values>,
    pub learned: Option<Values>,
    pub chinese: Option<Values>,
}

/// Items that could not be written here; to be left alone, not taken as changes made here.
#[derive(Default, Debug, PartialEq)]
pub struct Refused {
    pub settings: Vec<String>,
    pub chinese: Vec<String>,
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// The input method may read these files at any moment: never leave one half written.
pub fn replace_file(path: &Path, content: &str) -> io::Result<()> {
    let dir = path.parent().ok_or(ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let mut temp = NamedTempFile::new_in(dir)?;
    temp.write_all(content.as_bytes())?;
    temp.persist(path)?;
    Ok(())
}

impl Files {
    pub fn read(&self) -> io::Result<Here> {
        Ok(Here {
            settings: self.read_settings()?,
            english: self.read_english(english_words::FILENAME)?,
            learned: self.read_english(english_words::LEARNED_FILENAME)?,
            chinese: self
                .read_text(CHINESE)?
                .map(|text| text.lines().filter_map(chinese_item).collect()),
        })
    }

    fn read_english(&self, name: &str) -> io::Result<Option<Values>> {
        Ok(self.read_text(name)?.map(|text| {
            english_words::normalize(&text)
                .lines()
                .map(|w| (w.to_lowercase(), w.into()))
                .collect()
        }))
    }

    fn read_text(&self, name: &str) -> io::Result<Option<String>> {
        Ok(optional(fs::read(self.dir.join(name)))?.map(|b| english_words::decode(&b)))
    }

    fn read_table(&self) -> io::Result<Option<toml::Table>> {
        match self.read_text(SETTINGS)? {
            None => Ok(None),
            Some(text) => text.parse().map(Some).map_err(io::Error::other),
        }
    }

    fn read_settings(&self) -> io::Result<Option<Values>> {
        let Some(table) = self.read_table()? else {
            return Ok(None);
        };
        let mut settings: Values = table
            .into_iter()
            .filter(|(key, _)| !NOT_SYNCED.contains(&key.as_str()))
            .filter_map(|(key, value)| Some((key, serde_json::to_value(value).ok()?)))
            .collect();
        for name in SYMBOL_FILES {
            if let Some(text) = self.read_text(name)? {
                settings.insert(name.into(), text.into());
            }
        }
        Ok(Some(settings))
    }

    /// Makes the files match, touching only those that differ.
    pub fn write(&self, here: &Here, wanted: &Doc, with_settings: bool) -> io::Result<Refused> {
        let mut refused = Refused::default();
        if with_settings {
            self.write_settings(here, &values(&wanted.settings), &mut refused)?;
        }
        for (name, here, wanted) in [
            (english_words::FILENAME, &here.english, &wanted.english),
            (
                english_words::LEARNED_FILENAME,
                &here.learned,
                &wanted.learned,
            ),
        ] {
            let wanted = values(wanted);
            if here.as_ref().unwrap_or(&Values::new()) != &wanted {
                self.write_english(name, &wanted)?;
            }
        }
        let chinese = values(&wanted.chinese);
        if here.chinese.as_ref().unwrap_or(&Values::new()) != &chinese {
            self.write_chinese(&chinese, &mut refused)?;
        }
        Ok(refused)
    }

    fn write_settings(
        &self,
        here: &Here,
        wanted: &Values,
        refused: &mut Refused,
    ) -> io::Result<()> {
        let empty = Values::new();
        let here = here.settings.as_ref().unwrap_or(&empty);
        let mut table = self.read_table()?.unwrap_or_default();
        let mut changed = false;
        for (key, value) in wanted {
            if here.get(key) == Some(value) || NOT_SYNCED.contains(&key.as_str()) {
                continue;
            }
            if SYMBOL_FILES.contains(&key.as_str()) {
                match value {
                    Value::String(text) => replace_file(&self.dir.join(key), text)?,
                    _ => refused.settings.push(key.clone()),
                }
                continue;
            }
            let mut next = table.clone();
            match toml::Value::try_from(value) {
                Ok(value) => next.insert(key.clone(), value),
                Err(_) => {
                    refused.settings.push(key.clone());
                    continue;
                }
            };
            if (self.accepts)(&next) {
                table = next;
                changed = true;
            } else {
                refused.settings.push(key.clone());
            }
        }
        if changed {
            let content = toml::to_string_pretty(&table).map_err(io::Error::other)?;
            replace_file(&self.dir.join(SETTINGS), &content)?;
        }
        Ok(())
    }

    /// Words already here keep their place; new ones go to the end.
    fn write_english(&self, name: &str, wanted: &Values) -> io::Result<()> {
        let current = self.read_text(name)?.unwrap_or_default();
        let mut seen = HashSet::new();
        let mut out = String::new();
        let spelled = |key: &str| wanted.get(key).and_then(Value::as_str);
        for word in english_words::normalize(&current).lines() {
            let key = word.to_lowercase();
            if let Some(word) = spelled(&key) {
                out.push_str(&format!("{word}\n"));
            }
            seen.insert(key);
        }
        for key in wanted.keys().filter(|k| !seen.contains(*k)) {
            if let Some(word) = spelled(key) {
                out.push_str(&format!("{word}\n"));
            }
        }
        replace_file(&self.dir.join(name), &english_words::normalize(&out))
    }

    fn write_chinese(&self, wanted: &Values, refused: &mut Refused) -> io::Result<()> {
        let current = self.read_text(CHINESE)?.unwrap_or_default();
        let mut seen = HashSet::new();
        let mut out = String::new();
        for line in current.lines() {
            match chinese_item(line) {
                None if line.trim().is_empty() => {}
                None => out.push_str(&format!("{line}\n")),
                Some((key, _)) => {
                    if let Some(boost) = wanted.get(&key)
                        && seen.insert(key.clone())
                    {
                        out.push_str(&format!("{key},{boost}\n"));
                    }
                }
            }
        }
        for (key, boost) in wanted.iter().filter(|(k, _)| !seen.contains(*k)) {
            let line = format!("{key},{boost}");
            // One bad line can keep the input method from loading the others.
            let one_line = !line.contains(['\n', '\r']);
            if one_line && chinese_item(&line).as_ref() == Some(&(key.clone(), boost.clone())) {
                out.push_str(&format!("{line}\n"));
            } else {
                refused.chinese.push(key.clone());
            }
        }
        replace_file(&self.dir.join(CHINESE), &out)
    }
}

/// `word,bopomofo,boost` → (`word,bopomofo`, boost)
fn chinese_item(line: &str) -> Option<(String, Value)> {
    let mut parts = line.split(',').map(str::trim);
    let word = parts.next().filter(|w| !w.is_empty())?;
    let bopomofo = parts
        .next()?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if bopomofo.is_empty() || bopomofo.parse::<SyllableVec>().is_err() {
        return None;
    }
    let boost = parts
        .next()
        .and_then(|b| b.parse::<i8>().ok())
        .unwrap_or(0)
        .clamp(UserDict::MIN, UserDict::MAX);
    Some((format!("{word},{bopomofo}"), boost.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::merge::{Item, Items, stamp};
    use serde_json::json;

    fn files() -> (tempfile::TempDir, Files) {
        let dir = tempfile::tempdir().unwrap();
        let files = Files {
            dir: dir.path().into(),
            accepts: |t| t.get("cand_per_page").is_none_or(|v| v.is_integer()),
        };
        (dir, files)
    }
    fn put(files: &Files, name: &str, text: &str) {
        fs::write(files.dir.join(name), text).unwrap();
    }
    fn get(files: &Files, name: &str) -> String {
        fs::read_to_string(files.dir.join(name)).unwrap()
    }
    fn items(values: &Values) -> Items {
        stamp(&Items::new(), values, 1, true)
    }
    fn doc(settings: Items, english: Items, chinese: Items) -> Doc {
        Doc {
            settings,
            english,
            chinese,
            ..Doc::default()
        }
    }

    #[test]
    fn learned_words_have_their_own_file() {
        let (_d, files) = files();
        put(&files, english_words::FILENAME, "FORMOVA\n");
        put(&files, english_words::LEARNED_FILENAME, "kicad\nxyzw\n");
        let here = files.read().unwrap();
        let mut wanted = doc(
            Items::new(),
            items(here.english.as_ref().unwrap()),
            Items::new(),
        );
        wanted.learned = items(here.learned.as_ref().unwrap());
        wanted.learned.get_mut("xyzw").unwrap().value = None;
        wanted.learned.insert(
            "strinova".into(),
            Item {
                at: 2,
                value: Some("Strinova".into()),
            },
        );
        files.write(&here, &wanted, false).unwrap();
        assert_eq!(get(&files, english_words::FILENAME), "FORMOVA\n");
        assert_eq!(
            get(&files, english_words::LEARNED_FILENAME),
            "kicad\nStrinova\n"
        );
    }

    #[test]
    fn missing_files_say_nothing_and_nothing_is_created_for_nothing() {
        let (_d, files) = files();
        let here = files.read().unwrap();
        assert!(here.settings.is_none() && here.english.is_none() && here.chinese.is_none());
        files.write(&here, &Doc::default(), true).unwrap();
        assert_eq!(fs::read_dir(&files.dir).unwrap().count(), 0);
    }

    #[test]
    fn unchanged_items_do_not_touch_the_files() {
        let (_d, files) = files();
        put(
            &files,
            SETTINGS,
            "x = 1\nfont_size = 20\n[[keybind]]\nkey = \"Ctrl+F12\"\n",
        );
        put(&files, english_words::FILENAME, "FORMOVA\r\nPi\r\n");
        put(
            &files,
            CHINESE,
            "露娜, ㄌㄨˋ  ㄋㄚˋ\n# 這行看不懂\n泡殼,ㄆㄠˋ ㄎㄜˊ,-10\n",
        );
        let here = files.read().unwrap();
        assert!(!here.settings.as_ref().unwrap().contains_key("font_size"));
        assert_eq!(
            here.chinese.as_ref().unwrap()["泡殼,ㄆㄠˋ ㄎㄜˊ"],
            json!(-10)
        );
        let before: Vec<_> = [SETTINGS, english_words::FILENAME, CHINESE]
            .map(|n| get(&files, n))
            .into();
        let (s, e, c) = (
            items(here.settings.as_ref().unwrap()),
            items(here.english.as_ref().unwrap()),
            items(here.chinese.as_ref().unwrap()),
        );
        assert_eq!(
            files.write(&here, &doc(s, e, c), true).unwrap(),
            Refused::default()
        );
        let after: Vec<_> = [SETTINGS, english_words::FILENAME, CHINESE]
            .map(|n| get(&files, n))
            .into();
        assert_eq!(before, after);
    }

    #[test]
    fn words_keep_their_order_and_strange_lines_survive() {
        let (_d, files) = files();
        put(&files, english_words::FILENAME, "Zed\nClaude Code\nabc\n");
        put(
            &files,
            CHINESE,
            "露娜,ㄌㄨˋ ㄋㄚˋ,0\n# 這行看不懂\n泡殼,ㄆㄠˋ ㄎㄜˊ,-10\n",
        );
        let here = files.read().unwrap();
        let mut e = items(here.english.as_ref().unwrap());
        e.get_mut("abc").unwrap().value = None;
        e.insert(
            "zed".into(),
            Item {
                at: 2,
                value: Some(json!("ZED")),
            },
        );
        e.insert(
            "aaa".into(),
            Item {
                at: 2,
                value: Some(json!("AAA")),
            },
        );
        let mut c = items(here.chinese.as_ref().unwrap());
        c.get_mut("露娜,ㄌㄨˋ ㄋㄚˋ").unwrap().value = None;
        c.insert(
            "邁雅,ㄇㄞˋ ㄧㄚˇ".into(),
            Item {
                at: 2,
                value: Some(json!(10)),
            },
        );
        c.insert(
            "壞掉,abc".into(),
            Item {
                at: 2,
                value: Some(json!(0)),
            },
        );
        c.insert(
            "換\n行,ㄌㄨˋ".into(),
            Item {
                at: 2,
                value: Some(json!(0)),
            },
        );
        let refused = files.write(&here, &doc(Items::new(), e, c), false).unwrap();
        assert_eq!(refused.chinese, ["壞掉,abc", "換\n行,ㄌㄨˋ"]);
        assert_eq!(
            get(&files, english_words::FILENAME),
            "ZED\nClaude Code\nAAA\n"
        );
        assert_eq!(
            get(&files, CHINESE),
            "# 這行看不懂\n泡殼,ㄆㄠˋ ㄎㄜˊ,-10\n邁雅,ㄇㄞˋ ㄧㄚˇ,10\n"
        );
    }

    #[test]
    fn settings_only_change_what_differs_and_refuse_what_would_break() {
        let (_d, files) = files();
        put(
            &files,
            SETTINGS,
            "cand_per_page = 9\nfont_size = 20\nmine = true\n",
        );
        let here = files.read().unwrap();
        let wanted: Items = [
            ("cand_per_page", json!("nine")),
            ("font_size", json!(99)),
            ("keybind", json!([{"key": "Ctrl+F12", "action": "a"}])),
            ("from_newer_version", json!(3)),
            ("nothing", json!(null)),
            ("symbols.dat", json!("…=…\n")),
        ]
        .into_iter()
        .map(|(k, v)| {
            (
                k.to_string(),
                Item {
                    at: 1,
                    value: Some(v),
                },
            )
        })
        .collect();
        let refused = files
            .write(
                &here,
                &doc(wanted.clone(), Items::new(), Items::new()),
                true,
            )
            .unwrap();
        assert_eq!(refused.settings, ["cand_per_page", "nothing"]);
        let table: toml::Table = get(&files, SETTINGS).parse().unwrap();
        assert_eq!(table["cand_per_page"].as_integer(), Some(9));
        assert_eq!(table["font_size"].as_integer(), Some(20));
        assert_eq!(table["mine"].as_bool(), Some(true));
        assert_eq!(table["from_newer_version"].as_integer(), Some(3));
        assert_eq!(get(&files, "symbols.dat"), "…=…\n");
        assert_eq!(
            files.read().unwrap().settings.unwrap()["keybind"],
            wanted["keybind"].value.clone().unwrap()
        );
    }

    #[test]
    fn a_settings_file_that_cannot_be_read_stops_the_sync() {
        let (_d, files) = files();
        put(&files, SETTINGS, "x = = 1");
        assert!(files.read().is_err());
    }
}
