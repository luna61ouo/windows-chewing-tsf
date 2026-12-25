// SPDX-License-Identifier: GPL-3.0-or-later

//! How two copies are brought together. Nothing here touches files or the network.
//!
//! Every setting and every word is one item with the time it last changed. For each item
//! the later change wins, so only what differs moves, and it does not matter which computer
//! syncs first. A deleted word stays as an item without a value; otherwise the next
//! computer to sync would bring it back.

use std::collections::BTreeMap;
use std::fmt::Write;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The layout of the file on GitHub. Raised only when an older version would misread it.
const FORMAT: u32 = 1;

pub type Items = BTreeMap<String, Item>;
/// What is on this computer right now; no times, no deleted items.
pub type Values = BTreeMap<String, Value>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// Milliseconds since 1970.
    pub at: u64,
    /// `None`: deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Doc {
    pub settings: Items,
    pub english: Items,
    pub learned: Items,
    pub chinese: Items,
    /// Kinds of items a newer version added; carried along untouched.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

/// `known` plus what changed on this computer since then, stamped `now`.
///
/// `gone_means_deleted`: an item that is in `known` but not here was deleted here.
pub fn stamp(known: &Items, here: &Values, now: u64, gone_means_deleted: bool) -> Items {
    let mut items = known.clone();
    // Later than the version it replaces even when this computer's clock is behind.
    let later_than = |old: Option<&Item>| now.max(old.map_or(0, |i| i.at.saturating_add(1)));
    for (key, value) in here {
        let old = known.get(key);
        if old.and_then(|i| i.value.as_ref()) != Some(value) {
            items.insert(
                key.clone(),
                Item {
                    at: later_than(old),
                    value: Some(value.clone()),
                },
            );
        }
    }
    if gone_means_deleted {
        for (key, item) in &mut items {
            if item.value.is_some() && !here.contains_key(key) {
                item.at = later_than(Some(item));
                item.value = None;
            }
        }
    }
    items
}

/// What to pretend this computer knew before its very first sync, so that the first one can
/// go through the same steps as every other: words from both sides are kept, and where the
/// two sides differ `keep_here` says which one wins.
pub fn first_known(cloud: &Items, here: &Values, keep_here: bool) -> Items {
    here.iter()
        .filter_map(|(key, value)| {
            let theirs = cloud.get(key)?;
            let same_or_replace = keep_here || theirs.value.is_none();
            let item = if theirs.value.as_ref() == Some(value) || same_or_replace {
                theirs.clone()
            } else {
                Item {
                    at: 0,
                    value: Some(value.clone()),
                }
            };
            Some((key.clone(), item))
        })
        .collect()
}

pub fn merge(a: &Items, b: &Items) -> Items {
    let mut items = a.clone();
    for (key, theirs) in b {
        match items.get(key) {
            Some(ours) if !newer(theirs, ours) => {}
            _ => {
                items.insert(key.clone(), theirs.clone());
            }
        }
    }
    items
}

/// Two changes in the same millisecond still have to end the same way on every computer.
fn newer(a: &Item, b: &Item) -> bool {
    let rank = |i: &Item| {
        (
            i.at,
            i.value.is_some(),
            i.value.as_ref().map(Value::to_string),
        )
    };
    rank(a) > rank(b)
}

pub fn merge_doc(a: &Doc, b: &Doc) -> Doc {
    let mut other = a.other.clone();
    other.extend(b.other.clone());
    Doc {
        settings: merge(&a.settings, &b.settings),
        english: merge(&a.english, &b.english),
        learned: merge(&a.learned, &b.learned),
        chinese: merge(&a.chinese, &b.chinese),
        other,
    }
}

pub fn values(items: &Items) -> Values {
    items
        .iter()
        .filter_map(|(k, i)| Some((k.clone(), i.value.clone()?)))
        .collect()
}

/// How many items are different, for telling the user what a sync did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Changes {
    pub settings: usize,
    pub english: usize,
    pub learned: usize,
    pub chinese: usize,
}

impl Changes {
    pub fn between(a: &Doc, b: &Doc) -> Changes {
        let count = |a: &Items, b: &Items| {
            let (a, b) = (values(a), values(b));
            a.keys().filter(|k| !b.contains_key(*k)).count()
                + b.iter().filter(|(k, v)| a.get(*k) != Some(v)).count()
        };
        Changes {
            settings: count(&a.settings, &b.settings),
            english: count(&a.english, &b.english),
            learned: count(&a.learned, &b.learned),
            chinese: count(&a.chinese, &b.chinese),
        }
    }
    pub fn total(&self) -> usize {
        self.settings + self.english + self.learned + self.chinese
    }
}

impl std::fmt::Display for Changes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<String> = [
            (self.settings, "項設定"),
            (self.english, "個英文字"),
            (self.learned, "個自動學的字"),
            (self.chinese, "個中文詞"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect();
        f.write_str(&parts.join("、"))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Saved {
    pub at: u64,
    pub by: String,
}

/// One item a line, so GitHub's history shows exactly which word or setting changed.
pub fn render(doc: &Doc, saved: &Saved) -> String {
    let mut out = format!(
        "{{\n\"format\": {FORMAT},\n\"saved_at\": {},\n\"saved_by\": {}",
        saved.at,
        json(&saved.by)
    );
    for (name, items) in [
        ("settings", &doc.settings),
        ("english", &doc.english),
        ("learned", &doc.learned),
        ("chinese", &doc.chinese),
    ] {
        let lines: Vec<String> = items
            .iter()
            .map(|(k, item)| format!("{}: {}", json(k), json(item)))
            .collect();
        let _ = write!(out, ",\n\"{name}\": {{\n{}\n}}", lines.join(",\n"));
    }
    for (name, value) in &doc.other {
        let _ = write!(out, ",\n{}: {value}", json(name));
    }
    out.push_str("\n}\n");
    out
}

fn json<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("strings, numbers and maps always serialize")
}

pub fn parse(bytes: &[u8]) -> Result<(Doc, Saved), String> {
    let unreadable = "GitHub 上的 luna-ime.json 讀不懂，可能被手動改壞了。\
                      可以在 GitHub 的歷史紀錄裡還原，或把那個檔案刪掉再同步一次";
    let mut top: Map<String, Value> = serde_json::from_slice(bytes).map_err(|_| unreadable)?;
    let format = top
        .remove("format")
        .and_then(|v| v.as_u64())
        .ok_or(unreadable)?;
    if format > FORMAT.into() {
        return Err("GitHub 上的資料是新版露娜輸入法存的，請先更新這台電腦的輸入法".into());
    }
    let saved = Saved {
        at: top.remove("saved_at").and_then(|v| v.as_u64()).unwrap_or(0),
        by: match top.remove("saved_by") {
            Some(Value::String(s)) => s,
            _ => String::new(),
        },
    };
    let mut doc: Doc = serde_json::from_value(Value::Object(top)).map_err(|_| unreadable)?;
    // A time no clock will reach would beat every later change.
    for items in [
        &mut doc.settings,
        &mut doc.english,
        &mut doc.learned,
        &mut doc.chinese,
    ] {
        items.values_mut().for_each(|i| i.at = i.at.min(1 << 52));
    }
    Ok((doc, saved))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn vals(pairs: &[(&str, i64)]) -> Values {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect()
    }

    /// One computer: what it last knew and what it has now.
    struct Pc(Items, Values);
    impl Pc {
        fn sync(&mut self, cloud: &mut Items, now: u64) {
            let mine = stamp(&self.0, &self.1, now, true);
            let merged = merge(&mine, cloud);
            self.1 = values(&merged);
            self.0 = merged.clone();
            *cloud = merged;
        }
    }

    #[test]
    fn different_changes_on_two_computers_both_survive() {
        let mut cloud = Items::new();
        let (mut a, mut b) = (
            Pc(Items::new(), vals(&[("x", 1), ("y", 1)])),
            Pc(Items::new(), vals(&[])),
        );
        a.sync(&mut cloud, 10);
        b.sync(&mut cloud, 11);
        assert_eq!(b.1, a.1);
        a.1.insert("x".into(), json!(2));
        b.1.insert("y".into(), json!(3));
        b.1.insert("z".into(), json!(9));
        a.sync(&mut cloud, 20);
        b.sync(&mut cloud, 21);
        a.sync(&mut cloud, 22);
        assert_eq!(a.1, vals(&[("x", 2), ("y", 3), ("z", 9)]));
        assert_eq!(b.1, a.1);
    }

    #[test]
    fn the_later_change_of_the_same_item_wins_whoever_syncs_first() {
        for order in [[0, 1], [1, 0]] {
            let start: Items = stamp(&Items::new(), &vals(&[("x", 1)]), 1, true);
            let mut cloud = start.clone();
            // Both changed while offline: the first at 10, the second at 20.
            let changed = |v, at| {
                let known = stamp(&start, &vals(&[("x", v)]), at, true);
                Pc(known, vals(&[("x", v)]))
            };
            let mut pcs = [changed(5, 10), changed(7, 20)];
            for i in order {
                pcs[i].sync(&mut cloud, 100);
            }
            pcs[0].sync(&mut cloud, 200);
            pcs[1].sync(&mut cloud, 201);
            assert_eq!(values(&cloud), vals(&[("x", 7)]));
            assert_eq!(pcs[0].1, pcs[1].1);
        }
    }

    #[test]
    fn a_deleted_word_stays_deleted_until_added_again() {
        let mut cloud = Items::new();
        let (mut a, mut b) = (
            Pc(Items::new(), vals(&[("x", 1), ("y", 1)])),
            Pc(Items::new(), vals(&[])),
        );
        a.sync(&mut cloud, 1);
        b.sync(&mut cloud, 2);
        b.1.remove("x");
        b.sync(&mut cloud, 3);
        a.sync(&mut cloud, 4);
        assert_eq!(a.1, vals(&[("y", 1)]));
        b.sync(&mut cloud, 5);
        assert_eq!(b.1, vals(&[("y", 1)]));
        a.1.insert("x".into(), json!(1));
        a.sync(&mut cloud, 6);
        b.sync(&mut cloud, 7);
        assert_eq!(b.1, vals(&[("x", 1), ("y", 1)]));
    }

    #[test]
    fn a_slow_clock_does_not_lose_changes() {
        let mut cloud = Items::new();
        let (mut a, mut b) = (
            Pc(Items::new(), vals(&[("x", 1)])),
            Pc(Items::new(), vals(&[])),
        );
        a.sync(&mut cloud, 1_000_000);
        b.sync(&mut cloud, 5);
        b.1.insert("x".into(), json!(2));
        b.sync(&mut cloud, 6);
        a.sync(&mut cloud, 1_000_001);
        assert_eq!(a.1, vals(&[("x", 2)]));
        b.1.remove("x");
        b.sync(&mut cloud, 7);
        a.sync(&mut cloud, 1_000_002);
        assert_eq!(a.1, vals(&[]));
    }

    #[test]
    fn first_sync_keeps_words_from_both_sides() {
        let cloud_start: Items = [
            ("both", Some(1)),
            ("differs", Some(1)),
            ("only_cloud", Some(1)),
            ("deleted_there", None),
        ]
        .into_iter()
        .map(|(k, v)| {
            (
                k.to_string(),
                Item {
                    at: 50,
                    value: v.map(|v| json!(v)),
                },
            )
        })
        .collect();
        let here = vals(&[
            ("both", 1),
            ("differs", 2),
            ("only_here", 1),
            ("deleted_there", 1),
        ]);
        for (keep_here, differs) in [(true, 2), (false, 1)] {
            let mut cloud = cloud_start.clone();
            // even when this computer's clock is behind
            for now in [10, 100] {
                let mut pc = Pc(first_known(&cloud_start, &here, keep_here), here.clone());
                cloud = cloud_start.clone();
                pc.sync(&mut cloud, now);
                assert_eq!(
                    pc.1,
                    vals(&[
                        ("both", 1),
                        ("differs", differs),
                        ("only_cloud", 1),
                        ("only_here", 1),
                        ("deleted_there", 1)
                    ])
                );
            }
            assert_eq!(cloud["both"].at, 50, "an unchanged item is not touched");
        }
    }

    #[test]
    fn a_missing_setting_is_not_a_deletion() {
        let known = stamp(
            &Items::new(),
            &vals(&[("new_option", 1), ("x", 1)]),
            1,
            false,
        );
        let mine = stamp(&known, &vals(&[("x", 2)]), 5, false);
        assert_eq!(values(&mine), vals(&[("new_option", 1), ("x", 2)]));
        assert_eq!(mine["new_option"].at, 1);
    }

    #[test]
    fn file_round_trip_one_item_a_line() {
        let mut doc = Doc::default();
        doc.english = stamp(
            &Items::new(),
            &[("strinova".to_string(), json!("Strinova"))].into(),
            7,
            true,
        );
        doc.chinese
            .insert("露娜,ㄌㄨˋ ㄋㄚˋ".into(), Item { at: 3, value: None });
        doc.settings.insert(
            "symbols.dat".into(),
            Item {
                at: 1,
                value: Some(json!("a=\"b\"\n")),
            },
        );
        doc.other.insert("phrases".into(), json!({"k": [1, 2]}));
        let saved = Saved {
            at: 9,
            by: "PC \"1\"".into(),
        };
        let text = render(&doc, &saved);
        assert!(
            text.contains("\n\"strinova\": {\"at\":7,\"value\":\"Strinova\"}\n"),
            "{text}"
        );
        assert_eq!(parse(text.as_bytes()).unwrap(), (doc, saved));
        let empty = render(&Doc::default(), &Saved::default());
        assert_eq!(parse(empty.as_bytes()).unwrap().0, Doc::default());
    }

    #[test]
    fn learned_words_written_by_a_newer_version_are_found_after_updating() {
        // 26.12.828 knows nothing about them, but carries them along.
        let item = json!({"at": 5, "value": "kicad"});
        let text = json!({"format": 1, "learned": {"kicad": item}}).to_string();
        assert_eq!(values(&parse(text.as_bytes()).unwrap().0.learned).len(), 1);
        let old: Changes =
            serde_json::from_value(json!({"settings": 1, "english": 2, "chinese": 0})).unwrap();
        assert_eq!((old.total(), old.learned), (3, 0));
    }

    #[test]
    fn a_broken_or_newer_file_is_refused() {
        assert!(parse(b"{").is_err());
        assert!(parse(b"{}").is_err());
        assert!(parse(b"[]").is_err());
        assert!(parse(br#"{"format":1,"english":3}"#).is_err());
        assert!(parse(br#"{"format":2}"#).unwrap_err().contains("更新"));
    }

    #[test]
    fn changes_in_words() {
        let mut a = Doc::default();
        a.english = stamp(&Items::new(), &vals(&[("a", 1), ("b", 1)]), 1, true);
        let mut b = a.clone();
        b.english = stamp(&a.english, &vals(&[("a", 2), ("c", 1)]), 2, true);
        b.settings = stamp(&Items::new(), &vals(&[("s", 1)]), 2, true);
        assert_eq!(Changes::between(&a, &b).to_string(), "1 項設定、3 個英文字");
        assert_eq!(Changes::between(&a, &a).total(), 0);
    }
}
