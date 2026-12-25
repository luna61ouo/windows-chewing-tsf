// SPDX-License-Identifier: GPL-3.0-or-later

//! What is not done without asking. Someone who gets at one computer can write to the files
//! of the input method there; syncing must not quietly carry the damage to the others.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::merge::{Doc, Item, Items, values};

/// The setting with the user's shortcuts.
pub const SHORTCUTS: &str = "keybind";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Question {
    /// Many words are gone from the files here. Nothing is synced until answered.
    DeletedHere { words: Vec<String> },
    /// Many words here were deleted on GitHub. Nothing is synced until answered.
    DeletedElsewhere {
        words: Vec<String>,
        by: String,
        /// When the last of them was deleted.
        at: u64,
    },
    /// Shortcuts that type a text for the user. Everything else is synced meanwhile.
    Shortcuts {
        /// `keys → text`, only those that are new here.
        texts: Vec<String>,
        by: String,
        item: Item,
    },
}

impl Question {
    /// Whether a yes to `self` is also a yes to `other`.
    pub fn covers(&self, other: &Question) -> bool {
        use Question::*;
        match (self, other) {
            (DeletedHere { words: a }, DeletedHere { words: b })
            | (DeletedElsewhere { words: a, .. }, DeletedElsewhere { words: b, .. }) => {
                b.iter().all(|w| a.contains(w))
            }
            (Shortcuts { item: a, .. }, Shortcuts { item: b, .. }) => a.value == b.value,
            _ => false,
        }
    }
}

/// The words that go away between `before` and `after`, if they are so many that it may not
/// be what the user wants; otherwise nothing.
pub fn many_deleted(before: &Doc, after: &Doc) -> Vec<String> {
    let mut words = vec![];
    for (before, after) in [
        (&before.english, &after.english),
        (&before.learned, &after.learned),
        (&before.chinese, &after.chinese),
    ] {
        let (before, after) = (values(before), values(after));
        let gone: Vec<_> = before.keys().filter(|k| !after.contains_key(*k)).collect();
        if gone.len() >= 50 || (gone.len() >= 5 && gone.len() * 5 >= before.len()) {
            words.extend(gone.into_iter().cloned());
        }
    }
    words
}

/// Shortcuts in `wanted` that type a text, and are not in `here` just like that.
pub fn new_texts(here: Option<&Item>, wanted: Option<&Item>) -> Vec<String> {
    let list = |item: Option<&Item>| match item.and_then(|i| i.value.clone()) {
        Some(Value::Array(list)) => list,
        _ => vec![],
    };
    let here = list(here);
    list(wanted)
        .iter()
        .filter(|s| s["action"] == "text" && !here.contains(s))
        .map(|s| {
            let text = |name: &str| s[name].as_str().unwrap_or_default().to_string();
            format!("{} → {}", text("key"), text("param"))
        })
        .collect()
}

/// `items` with these words changed last, so that they win over a deletion at `at`.
pub fn keep(items: &mut Items, words: &[String], at: u64) {
    for word in words {
        if let Some(item) = items.get_mut(word)
            && item.value.is_some()
        {
            item.at = item.at.max(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn words(n: usize) -> Doc {
        let item = |i| {
            (
                format!("w{i}"),
                Item {
                    at: 1,
                    value: Some(json!("w")),
                },
            )
        };
        Doc {
            english: (0..n).map(item).collect(),
            ..Doc::default()
        }
    }

    #[test]
    fn only_many_at_once_are_worth_a_question() {
        assert!(many_deleted(&words(9), &words(5)).is_empty());
        assert_eq!(many_deleted(&words(9), &words(0)).len(), 9);
        assert!(many_deleted(&words(1000), &words(960)).is_empty());
        assert_eq!(many_deleted(&words(1000), &words(950)).len(), 50);
        assert!(many_deleted(&words(0), &words(500)).is_empty());
    }

    #[test]
    fn a_text_that_is_new_or_changed_is_found() {
        let item = |v| Item {
            at: 1,
            value: Some(v),
        };
        let plain = json!({"key": "Ctrl+F12", "action": "toggle_simplified_chinese", "param": ""});
        let text = |t| json!({"key": "F9", "action": "text", "param": t});
        let here = item(json!([plain, text("hi")]));
        assert!(new_texts(Some(&here), Some(&here)).is_empty());
        assert!(new_texts(None, Some(&item(json!([plain])))).is_empty());
        let wanted = item(json!([text("hi"), text("calc\n")]));
        assert_eq!(new_texts(Some(&here), Some(&wanted)), ["F9 → calc\n"]);
        assert_eq!(new_texts(None, Some(&item(json!("odd")))).len(), 0);
    }
}
