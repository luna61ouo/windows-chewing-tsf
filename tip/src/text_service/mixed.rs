// SPDX-License-Identifier: GPL-3.0-or-later

//! 中英混打（mixed English / Bopomofo typing）判斷核心，純邏輯、不碰 Windows。
//!
//! 大千排列。直接打英文，畫面先顯示英文：
//! 1. 聲調鍵（3 4 6 7）＝一個字的結尾；聲調前的鍵不論順序，各歸其位（聲母／介音／韻母）。
//! 2. 按聲調就從聲調往前回推，同類位置被佔就停（靠近聲調的為準），取最長的合法音節，
//!    停點以前全部當雜訊丟掉（包括英文，要英文就按 Enter）。
//! 3. 空白：整段剛好是一個合法字（可亂序、不刪鍵）才轉一聲，否則當分隔、連同空白送出英文。
//! 4. Enter：把緩衝區照原樣送出英文。
//!
//! 與 Android 版（guileless-bopomofo-vr 的 `MixedComposer.kt`）行為一致。

use std::collections::HashSet;
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Slot {
    Initial,
    Medial,
    Final,
}

/// 大千鍵 → 注音符號。
fn key_to_symbol(key: char) -> Option<char> {
    Some(match key {
        '1' => 'ㄅ', 'q' => 'ㄆ', 'a' => 'ㄇ', 'z' => 'ㄈ',
        '2' => 'ㄉ', 'w' => 'ㄊ', 's' => 'ㄋ', 'x' => 'ㄌ',
        'e' => 'ㄍ', 'd' => 'ㄎ', 'c' => 'ㄏ',
        'r' => 'ㄐ', 'f' => 'ㄑ', 'v' => 'ㄒ',
        '5' => 'ㄓ', 't' => 'ㄔ', 'g' => 'ㄕ', 'b' => 'ㄖ',
        'y' => 'ㄗ', 'h' => 'ㄘ', 'n' => 'ㄙ',
        'u' => 'ㄧ', 'j' => 'ㄨ', 'm' => 'ㄩ',
        '8' => 'ㄚ', 'i' => 'ㄛ', 'k' => 'ㄜ', ',' => 'ㄝ',
        '9' => 'ㄞ', 'o' => 'ㄟ', 'l' => 'ㄠ', '.' => 'ㄡ',
        '0' => 'ㄢ', 'p' => 'ㄣ', ';' => 'ㄤ', '/' => 'ㄥ', '-' => 'ㄦ',
        _ => return None,
    })
}

/// 聲調鍵 → 聲調符號；一聲由空白鍵表示，符號為空字串。
fn tone_mark(key: char) -> Option<&'static str> {
    match key {
        '6' => Some("ˊ"),
        '3' => Some("ˇ"),
        '4' => Some("ˋ"),
        '7' => Some("˙"),
        _ => None,
    }
}

fn slot_of(symbol: char) -> Slot {
    if "ㄅㄆㄇㄈㄉㄊㄋㄌㄍㄎㄏㄐㄑㄒㄓㄔㄕㄖㄗㄘㄙ".contains(symbol) {
        Slot::Initial
    } else if "ㄧㄨㄩ".contains(symbol) {
        Slot::Medial
    } else {
        Slot::Final
    }
}

/// 合法音節（含聲調符號，一聲不帶符號），由 libchewing 的 word.csv 第三欄產生。
fn valid_syllables() -> &'static HashSet<&'static str> {
    static TABLE: OnceLock<HashSet<&'static str>> = OnceLock::new();
    TABLE.get_or_init(|| {
        include_str!("mixed_syllables.txt")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect()
    })
}

/// 轉出來的一個字。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MixedSyllable {
    /// 注音（含聲調符號），例如 "ㄏㄠˇ"
    pub(crate) symbols: String,
    /// 照聲母、介音、韻母、聲調排好的大千鍵；一聲以空白結尾
    pub(crate) keys: String,
    /// 被當雜訊丟掉的前段原文
    pub(crate) dropped: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MixedAction {
    /// 鍵已收進英文緩衝區
    Pending,
    /// 湊成一個字了，把 keys 交給選字引擎；英文緩衝區已清空
    Convert(MixedSyllable),
    /// 直接送出這段英文
    CommitText(String),
    /// 緩衝區是空的，交還原本的流程
    PassThrough,
}

#[derive(Default, Debug)]
pub(crate) struct MixedComposer {
    raw: String,
}

impl MixedComposer {
    pub(crate) fn pending(&self) -> &str {
        &self.raw
    }

    /// 打字時給使用者看的注音提示：從尾巴往前取最長、能成為合法字（任何聲調）的那段，
    /// 照標準順序排好的注音。湊不出來就回傳 None。
    pub(crate) fn preview(&self) -> Option<String> {
        let chars: Vec<char> = self.raw.chars().collect();
        let mut used = HashSet::new();
        let mut max_len = 0;
        for &c in chars.iter().rev() {
            let Some(symbol) = key_to_symbol(c) else { break };
            if !used.insert(slot_of(symbol)) {
                break;
            }
            max_len += 1;
        }
        (1..=max_len).rev().find_map(|len| {
            let tail = &chars[chars.len() - len..];
            ["", "ˊ", "ˇ", "ˋ", "˙"].iter().find_map(|mark| {
                build(tail, "", mark, String::new())
                    .map(|syl| syl.symbols.trim_end_matches(*mark).to_string())
            })
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    pub(crate) fn reset(&mut self) {
        self.raw.clear();
    }

    /// 大千鍵，或緩衝區非空時的任何可列印字元，都由混打接手。
    pub(crate) fn wants_char(&self, c: char) -> bool {
        key_to_symbol(c).is_some()
            || c.is_ascii_alphanumeric()
            || (!self.raw.is_empty() && c.is_ascii_graphic())
    }

    pub(crate) fn on_char(&mut self, c: char) -> MixedAction {
        if let Some(mark) = tone_mark(c) {
            if let Some(syllable) = backtrack(&self.raw, c, mark) {
                self.raw.clear();
                return MixedAction::Convert(syllable);
            }
        }
        self.raw.push(c);
        MixedAction::Pending
    }

    pub(crate) fn on_space(&mut self) -> MixedAction {
        if self.raw.is_empty() {
            return MixedAction::PassThrough;
        }
        // Chinese first (12-21): space works like a tone key for the first tone. The
        // longest tail that is a valid syllable becomes Chinese and what is before it
        // is dropped; English needs Enter. Only a buffer with no syllable at its end
        // goes out as English + space.
        // ...unless the whole thing is an English word: hello + space stays "hello ".
        if self.raw.chars().all(|c| c.is_ascii_alphabetic())
            && is_english_word(&self.raw.to_ascii_lowercase())
        {
            return MixedAction::CommitText(format!("{} ", std::mem::take(&mut self.raw)));
        }
        match backtrack(&self.raw, ' ', "") {
            Some(syllable) => {
                self.raw.clear();
                MixedAction::Convert(syllable)
            }
            None => MixedAction::CommitText(format!("{} ", std::mem::take(&mut self.raw))),
        }
    }

    pub(crate) fn on_enter(&mut self) -> MixedAction {
        if self.raw.is_empty() {
            return MixedAction::PassThrough;
        }
        MixedAction::CommitText(std::mem::take(&mut self.raw))
    }

    pub(crate) fn on_backspace(&mut self) -> MixedAction {
        if self.raw.pop().is_none() {
            return MixedAction::PassThrough;
        }
        MixedAction::Pending
    }
}

/// 從聲調往前回推，取最長的合法後段。
fn backtrack(buffer: &str, tone_key: char, mark: &str) -> Option<MixedSyllable> {
    let chars: Vec<char> = buffer.chars().collect();
    let mut used = HashSet::new();
    let mut max_len = 0;
    for &c in chars.iter().rev() {
        let Some(symbol) = key_to_symbol(c) else { break };
        if !used.insert(slot_of(symbol)) {
            break;
        }
        max_len += 1;
    }
    (1..=max_len).rev().find_map(|len| {
        let split = chars.len() - len;
        let dropped: String = chars[..split].iter().collect();
        build(&chars[split..], &tone_key.to_string(), mark, dropped)
    })
}

/// Sorted, lowercase, one word per line (dwyl/english-words, public domain), without
/// words that are themselves a first-tone syllable (up = ㄧㄣ) so those stay Chinese.
const ENGLISH_WORDS: &str = include_str!("english_words.txt");

/// Binary search straight on the embedded text, no allocation.
fn is_english_word(word: &str) -> bool {
    let bytes = ENGLISH_WORDS.as_bytes();
    let (mut lo, mut hi) = (0usize, bytes.len());
    while lo < hi {
        let mut mid = (lo + hi) / 2;
        while mid > lo && bytes[mid - 1] != b'\n' {
            mid -= 1;
        }
        let end = bytes[mid..hi]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(hi, |p| mid + p);
        match ENGLISH_WORDS[mid..end].cmp(word) {
            std::cmp::Ordering::Equal => return true,
            std::cmp::Ordering::Less => lo = end + 1,
            std::cmp::Ordering::Greater => hi = mid,
        }
    }
    false
}

/// keys 裡每個位置最多一個鍵（呼叫端保證），排成標準順序再查表。
fn build(keys: &[char], tone_key: &str, mark: &str, dropped: String) -> Option<MixedSyllable> {
    let mut ordered: Vec<char> = keys.to_vec();
    ordered.sort_by_key(|&k| match slot_of(key_to_symbol(k).unwrap()) {
        Slot::Initial => 0,
        Slot::Medial => 1,
        Slot::Final => 2,
    });
    let mut symbols: String = ordered.iter().map(|&k| key_to_symbol(k).unwrap()).collect();
    symbols.push_str(mark);
    if !valid_syllables().contains(symbols.as_str()) {
        return None;
    }
    let mut key_seq: String = ordered.iter().collect();
    key_seq.push_str(tone_key);
    Some(MixedSyllable { symbols, keys: key_seq, dropped })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ' ' 走空白、'\n' 走 Enter，其他走 on_char。
    fn type_keys(input: &str, c: &mut MixedComposer) -> Vec<MixedAction> {
        input
            .chars()
            .map(|k| match k {
                ' ' => c.on_space(),
                '\n' => c.on_enter(),
                _ => c.on_char(k),
            })
            .collect()
    }

    fn converted(input: &str) -> Vec<MixedSyllable> {
        type_keys(input, &mut MixedComposer::default())
            .into_iter()
            .filter_map(|a| match a {
                MixedAction::Convert(s) => Some(s),
                _ => None,
            })
            .collect()
    }

    fn syl(symbols: &str, keys: &str, dropped: &str) -> MixedSyllable {
        MixedSyllable { symbols: symbols.into(), keys: keys.into(), dropped: dropped.into() }
    }

    #[test]
    fn table_loaded() {
        assert!(valid_syllables().len() > 1300);
    }

    #[test]
    fn in_order() {
        assert_eq!(converted("cl3"), vec![syl("ㄏㄠˇ", "cl3", "")]);
    }

    #[test]
    fn out_of_order() {
        assert_eq!(converted("lc3"), vec![syl("ㄏㄠˇ", "cl3", "")]);
    }

    #[test]
    fn stray_key_dropped() {
        assert_eq!(converted("dcl3"), vec![syl("ㄏㄠˇ", "cl3", "d")]);
    }

    #[test]
    fn long_junk_dropped() {
        assert_eq!(converted("asdjakfcl3"), vec![syl("ㄏㄠˇ", "cl3", "asdjakf")]);
    }

    #[test]
    fn english_before_chinese_is_eaten() {
        assert_eq!(converted("hellocl3"), vec![syl("ㄏㄠˇ", "cl3", "hello")]);
    }

    #[test]
    fn two_syllables() {
        let s: Vec<String> = converted("su3cl3").into_iter().map(|s| s.symbols).collect();
        assert_eq!(s, vec!["ㄋㄧˇ", "ㄏㄠˇ"]);
    }

    #[test]
    fn shorter_tail_when_longer_invalid() {
        assert_eq!(converted("jcl3"), vec![syl("ㄏㄠˇ", "cl3", "j")]);
    }

    #[test]
    fn space_without_syllable_stays_english() {
        let mut c = MixedComposer::default();
        assert_eq!(type_keys("abc ", &mut c).pop(), Some(MixedAction::CommitText("abc ".into())));
    }

    #[test]
    fn space_keeps_english_words() {
        let mut c = MixedComposer::default();
        assert_eq!(type_keys("hello ", &mut c).pop(), Some(MixedAction::CommitText("hello ".into())));
        assert!(is_english_word("zebra") && is_english_word("aardvark") && !is_english_word("up"));
    }

    #[test]
    fn space_takes_tail_like_tone_key() {
        assert_eq!(converted("eupvrvupv "), vec![syl("ㄒㄧㄣ", "vup ", "eupvrv")]);
    }

    #[test]
    fn space_first_tone_when_whole_is_syllable() {
        assert_eq!(converted("u "), vec![syl("ㄧ", "u ", "")]);
    }

    #[test]
    fn space_first_tone_out_of_order() {
        assert_eq!(converted("lc "), vec![syl("ㄏㄠ", "cl ", "")]);
    }

    #[test]
    fn tone_without_syllable_stays_english() {
        let mut c = MixedComposer::default();
        assert_eq!(type_keys("abc3", &mut c).pop(), Some(MixedAction::Pending));
        assert_eq!(c.pending(), "abc3");
    }

    #[test]
    fn enter_commits_english() {
        let mut c = MixedComposer::default();
        type_keys("abc", &mut c);
        assert_eq!(c.on_enter(), MixedAction::CommitText("abc".into()));
        assert!(c.is_empty());
        assert_eq!(c.on_enter(), MixedAction::PassThrough);
    }

    #[test]
    fn uppercase_is_never_bopomofo() {
        assert_eq!(converted("Hcl3"), vec![syl("ㄏㄠˇ", "cl3", "H")]);
    }

    #[test]
    fn preview_shows_bopomofo_of_tail() {
        let mut c = MixedComposer::default();
        type_keys("cl", &mut c);
        assert_eq!(c.preview().as_deref(), Some("ㄏㄠ"));
        let mut c = MixedComposer::default();
        type_keys("lc", &mut c);
        assert_eq!(c.preview().as_deref(), Some("ㄏㄠ"));
        let mut c = MixedComposer::default();
        type_keys("Hi", &mut c);
        assert_eq!(c.preview().as_deref(), Some("ㄛ"));
    }

    #[test]
    fn backspace() {
        let mut c = MixedComposer::default();
        type_keys("ab", &mut c);
        assert_eq!(c.on_backspace(), MixedAction::Pending);
        assert_eq!(c.pending(), "a");
        assert_eq!(c.on_backspace(), MixedAction::Pending);
        assert_eq!(c.on_backspace(), MixedAction::PassThrough);
    }
}
