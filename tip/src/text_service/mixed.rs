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
//! 實驗性（exp_avoid_lone_bopomofo，預設關）：打了不只一個鍵、卻只湊得出單一注音時，
//! 當成尾巴打錯，見 [`MixedComposer::resolve`]。
//!
//! 使用者的英文字庫（english_words.txt）：裡面的字按空白一定留英文；後面直接接中文時
//! 也不會被當雜訊丟掉，見 [`MixedComposer::convert`] 和 [`MixedComposer::space_word`]。
//!
//! 與 Android 版（guileless-bopomofo-vr 的 `MixedComposer.kt`）行為一致。

use std::collections::{HashMap, HashSet};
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

/// 合法音節（含聲調符號，一聲不帶符號）→ 有多常用。音節由 libchewing 的 word.csv 第三欄產生；
/// 常用度是 tsi.csv 裡用到它的詞頻總和取 log2，只給 [`super::learn`] 猜英文字切在哪裡用。
fn valid_syllables() -> &'static HashMap<&'static str, u8> {
    static TABLE: OnceLock<HashMap<&'static str, u8>> = OnceLock::new();
    TABLE.get_or_init(|| {
        include_str!("mixed_syllables.txt")
            .lines()
            .filter_map(|l| l.trim().split_once(' '))
            .map(|(syllable, common)| (syllable, common.parse().unwrap_or(0)))
            .collect()
    })
}

pub(crate) const TONES: [(char, &str); 5] =
    [(' ', ""), ('6', "ˊ"), ('3', "ˇ"), ('4', "ˋ"), ('7', "˙")];

/// 這幾個鍵剛好是一個字、一個不剩：這個音節有多常用（log2）、鍵是不是照一般順序打的。
pub(crate) fn whole_syllable(keys: &str, mark: &str) -> Option<(u8, bool)> {
    let slots: Vec<Slot> = keys
        .chars()
        .map(|k| key_to_symbol(k).map(slot_of))
        .collect::<Option<_>>()?;
    let distinct: HashSet<&Slot> = slots.iter().collect();
    if slots.is_empty() || distinct.len() != slots.len() {
        return None;
    }
    let chars: Vec<char> = keys.chars().collect();
    let syllable = build(&chars, "", mark, String::new())?;
    let common = *valid_syllables().get(syllable.symbols.as_str())?;
    Some((common, syllable.keys == keys))
}

/// 轉出來的一個字。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MixedSyllable {
    /// 注音（含聲調符號），例如 "ㄏㄠˇ"
    pub(crate) symbols: String,
    /// 照聲母、介音、韻母、聲調排好的大千鍵；一聲以空白結尾
    pub(crate) keys: String,
    /// 被當雜訊丟掉的前段原文
    pub(crate) dropped: String,
    /// 被當成打錯、跳過的尾巴原文（只有 exp_avoid_lone_bopomofo 會用到）
    pub(crate) stray: String,
    /// 前面是字庫裡的英文字，要留下來、排在這個字前面
    pub(crate) kept: String,
    /// 打出這個字的所有按鍵原文，含最後的聲調鍵或空白
    pub(crate) typed: String,
}

impl MixedSyllable {
    /// 只有一個注音符號（喔、是、ㄎ）
    fn is_lone(&self) -> bool {
        self.symbols.chars().filter(|c| !"ˊˇˋ˙".contains(*c)).count() == 1
    }
}

/// 尾巴最多當成打錯跳過幾個鍵。
const MAX_STRAY: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MixedAction {
    /// 鍵已收進英文緩衝區
    Pending,
    /// 湊成一個字了，把 keys 交給選字引擎；英文緩衝區已清空
    Convert(MixedSyllable),
    /// 直接送出這段英文
    CommitText(String),
    /// 剛才的 undo 個中文字其實是字庫裡的英文字（mp4 的 4 會先變成「運」）：
    /// 刪掉那幾個字，改送出 text
    Replace { undo: usize, text: String },
    /// 緩衝區是空的，交還原本的流程
    PassThrough,
}

#[derive(Default, Debug)]
pub(crate) struct MixedComposer {
    raw: String,
    /// 實驗性：exp_avoid_lone_bopomofo
    avoid_lone: bool,
    /// 使用者的英文字庫：小寫 → 存的寫法
    words: HashMap<String, String>,
    /// 從上一個分隔到現在，已經用聲調鍵轉成中文的每一段原文（一段一個字）
    converted: Vec<String>,
}

impl MixedComposer {
    pub(crate) fn pending(&self) -> &str {
        &self.raw
    }

    pub(crate) fn set_avoid_lone(&mut self, on: bool) {
        self.avoid_lone = on;
    }

    pub(crate) fn set_words(&mut self, words: HashMap<String, String>) {
        self.words = words;
    }

    pub(crate) fn is_library_word(&self, typed: &str) -> bool {
        self.words.contains_key(&typed.to_ascii_lowercase())
    }

    pub(crate) fn has_converted(&self) -> bool {
        !self.converted.is_empty()
    }

    /// 已轉的字被動過（移游標、選字、刪字、送出）之後，就不能再換回英文了。
    pub(crate) fn forget_converted(&mut self) {
        self.converted.clear();
    }

    /// 字庫裡有這個字就回傳要輸出的寫法：全小寫打的照字庫的大小寫，自己打了大寫就照打的。
    fn library_word(&self, typed: &str) -> Option<String> {
        let word = self.words.get(&typed.to_ascii_lowercase())?;
        Some(if typed.chars().any(|c| c.is_ascii_uppercase()) {
            typed.to_string()
        } else {
            word.clone()
        })
    }

    /// 這時按空白，會不會是字庫裡的字：（要收回幾個已轉的中文字, 那個字）。
    /// 有 3 4 6 7 的字（LM3886）打到一半已經被轉成中文，所以要把那幾段原文接回來比，長的優先。
    fn space_word(&self) -> Option<(usize, String)> {
        if self.words.is_empty() {
            return None;
        }
        let n = self.converted.len();
        (0..=n).find_map(|from| {
            let typed = self.converted[from..].concat() + &self.raw;
            Some((n - from, self.library_word(&typed)?))
        })
    }

    /// [`Self::resolve`] 加上字庫：前面有要被丟掉的東西，而且開頭剛好是字庫裡的字、
    /// 後面接得出中文，那個英文字就留下來（formovacl3 → FORMOVA好）。
    fn convert(&self, raw: &str, tone_key: char, mark: &str) -> Option<MixedSyllable> {
        let plain = self.resolve(raw, tone_key, mark);
        if self.words.is_empty()
            || plain.as_ref().is_some_and(|s| s.dropped.is_empty() && s.stray.is_empty())
        {
            return plain;
        }
        (1..raw.len())
            .rev()
            .find_map(|n| {
                let (head, rest) = raw.split_at_checked(n)?;
                let word = self.library_word(head)?;
                let syllable = self.convert(rest, tone_key, mark)?;
                Some(MixedSyllable { kept: word + &syllable.kept, ..syllable })
            })
            .or(plain)
    }

    /// 這時按下聲調鍵（或空白，mark 為空字串）會變成什麼字。
    ///
    /// avoid_lone 開著、而且緩衝區不只一個鍵時，單一注音多半是尾巴打錯（hjii 的第二個 i）：
    /// - 空白：跳過尾巴 1～2 個鍵，找兩個注音以上的字；找不到就不轉，留給英文（ok、pdf）。
    /// - 聲調鍵：尾巴兩個鍵是同一類（撞在一起）才往前找；找不到仍出單一注音，
    ///   不然前面多碰一個鍵，「是」「十」「以」就打不出來。
    fn resolve(&self, raw: &str, tone_key: char, mark: &str) -> Option<MixedSyllable> {
        let found = backtrack(raw, tone_key, mark);
        let chars: Vec<char> = raw.chars().collect();
        if !self.avoid_lone || chars.len() <= 1 || found.as_ref().is_some_and(|s| !s.is_lone()) {
            return found;
        }
        let is_space = mark.is_empty();
        // An uppercase letter means English (iPhone); do not guess a syllable out of it.
        let may_skip = !chars.iter().any(char::is_ascii_uppercase)
            && (is_space || same_slot(chars[chars.len() - 2], chars[chars.len() - 1]));
        if may_skip {
            for skip in 1..=MAX_STRAY.min(chars.len() - 1) {
                let (rest, stray) = chars.split_at(chars.len() - skip);
                if key_to_symbol(stray[0]).is_none() {
                    break;
                }
                let rest: String = rest.iter().collect();
                if let Some(syllable) =
                    backtrack(&rest, tone_key, mark).filter(|s| !s.is_lone())
                {
                    return Some(MixedSyllable { stray: stray.iter().collect(), ..syllable });
                }
            }
        }
        if is_space { None } else { found }
    }

    /// 打字時給使用者看的注音提示：接下來按空白或任一聲調鍵會成的字裡，優先兩個注音以上、
    /// 不用跳過尾巴、最長的那個，照標準順序排好（不含聲調）。湊不出來就回傳 None。
    /// 按空白會是字庫裡的字時，直接顯示那個字。
    pub(crate) fn preview(&self) -> Option<String> {
        if let Some((_, word)) = self.space_word() {
            return Some(word);
        }
        TONES
            .into_iter()
            .filter_map(|(key, mark)| {
                let syllable = self.convert(&self.raw, key, mark)?;
                let symbols = syllable.symbols.trim_end_matches(mark).to_string();
                let rank = (
                    syllable.is_lone(),
                    syllable.stray.chars().count(),
                    std::cmp::Reverse(symbols.chars().count()),
                );
                Some((rank, symbols))
            })
            // min_by_key keeps the first of equals, i.e. the order above
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, symbols)| symbols)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    pub(crate) fn reset(&mut self) {
        self.raw.clear();
        self.converted.clear();
    }

    /// 大千鍵，或緩衝區非空時的任何可列印字元，都由混打接手。
    pub(crate) fn wants_char(&self, c: char) -> bool {
        key_to_symbol(c).is_some()
            || c.is_ascii_alphanumeric()
            || (!self.raw.is_empty() && c.is_ascii_graphic())
    }

    pub(crate) fn on_char(&mut self, c: char) -> MixedAction {
        if let Some(mark) = tone_mark(c) {
            if let Some(mut syllable) = self.convert(&self.raw, c, mark) {
                syllable.typed = std::mem::take(&mut self.raw) + &c.to_string();
                if syllable.kept.is_empty() {
                    self.converted.push(syllable.typed.clone());
                } else {
                    self.converted.clear();
                }
                return MixedAction::Convert(syllable);
            }
        }
        self.raw.push(c);
        MixedAction::Pending
    }

    pub(crate) fn on_space(&mut self) -> MixedAction {
        // The user's own words win over everything, bopomofo included.
        let word = self.space_word();
        self.converted.clear();
        if let Some((undo, word)) = word {
            self.raw.clear();
            let text = word + " ";
            return if undo == 0 {
                MixedAction::CommitText(text)
            } else {
                MixedAction::Replace { undo, text }
            };
        }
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
        match self.convert(&self.raw, ' ', "") {
            Some(mut syllable) => {
                syllable.typed = std::mem::take(&mut self.raw) + " ";
                MixedAction::Convert(syllable)
            }
            None => MixedAction::CommitText(format!("{} ", std::mem::take(&mut self.raw))),
        }
    }

    pub(crate) fn on_enter(&mut self) -> MixedAction {
        self.converted.clear();
        if self.raw.is_empty() {
            return MixedAction::PassThrough;
        }
        MixedAction::CommitText(std::mem::take(&mut self.raw))
    }

    pub(crate) fn on_backspace(&mut self) -> MixedAction {
        if self.raw.pop().is_none() {
            self.converted.clear();
            return MixedAction::PassThrough;
        }
        MixedAction::Pending
    }
}

/// 兩個鍵是不是同一類（都是聲母、都是介音、或都是韻母）。
fn same_slot(a: char, b: char) -> bool {
    match (key_to_symbol(a), key_to_symbol(b)) {
        (Some(a), Some(b)) => slot_of(a) == slot_of(b),
        _ => false,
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
pub(crate) fn is_english_word(word: &str) -> bool {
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
    if !valid_syllables().contains_key(symbols.as_str()) {
        return None;
    }
    let mut key_seq: String = ordered.iter().collect();
    key_seq.push_str(tone_key);
    Some(MixedSyllable { symbols, keys: key_seq, dropped, ..Default::default() })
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
                MixedAction::Convert(s) => Some(MixedSyllable { typed: String::new(), ..s }),
                _ => None,
            })
            .collect()
    }

    fn syl(symbols: &str, keys: &str, dropped: &str) -> MixedSyllable {
        MixedSyllable {
            symbols: symbols.into(),
            keys: keys.into(),
            dropped: dropped.into(),
            ..Default::default()
        }
    }

    fn with_words(words: &str) -> MixedComposer {
        let mut c = MixedComposer::default();
        c.set_words(words.split(' ').map(|w| (w.to_lowercase(), w.to_string())).collect());
        c
    }

    #[test]
    fn library_word_survives_space() {
        for (words, input, want) in [
            ("FORMOVA", "formova ", "en:FORMOVA "),
            ("formova", "Formova ", "en:Formova "),
            ("ok", "ok ", "en:ok "),
            ("wi-fi", "wi-fi ", "en:wi-fi "),
            // beats bopomofo on purpose: up is ㄧㄣ, but the user asked for it
            ("up", "up ", "en:up "),
            ("MY241", "my241 ", "en:MY241 "),
            // Enter stays the literal way out
            ("FORMOVA", "formova\n", "en:formova"),
            // other keys are not affected
            ("FORMOVA", "cl3", "ㄏㄠˇ"),
            ("FORMOVA", "hellocl3", "ㄏㄠˇ"),
        ] {
            assert_eq!(last(input, with_words(words)), want, "{input:?}");
        }
        assert_eq!(last("formova ", MixedComposer::default()), "ㄇ");
    }

    #[test]
    fn library_word_is_kept_before_chinese() {
        let convert = |words: &str, input: &str| {
            match type_keys(input, &mut with_words(words)).pop() {
                Some(MixedAction::Convert(s)) => (s.kept, s.symbols, s.dropped),
                other => panic!("{input}: {other:?}"),
            }
        };
        let got = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
        assert_eq!(convert("FORMOVA", "formovacl3"), got("FORMOVA", "ㄏㄠˇ", ""));
        assert_eq!(convert("FORMOVA", "formovacl "), got("FORMOVA", "ㄏㄠ", ""));
        assert_eq!(convert("FORMOVA", "formovaddcl3"), got("FORMOVA", "ㄏㄠˇ", "dd"));
        // the word wins over ㄑㄧˇ, which would eat its last letter
        assert_eq!(convert("pdf", "pdfu3"), got("pdf", "ㄧˇ", ""));
        assert_eq!(convert("Luna Pi", "lunapicl3"), got("LunaPi", "ㄏㄠˇ", ""));
        // a complete syllable is never split, even if it starts with a word
        assert_eq!(convert("ru", "ru84"), got("", "ㄐㄧㄚˋ", ""));
        assert_eq!(convert("ru", "xru84"), got("", "ㄐㄧㄚˋ", "x"));
    }

    #[test]
    fn library_word_with_tone_digits_is_taken_back_on_space() {
        let replace = |undo, text: &str| Some(MixedAction::Replace { undo, text: text.into() });
        let run = |words: &str, input: &str| type_keys(input, &mut with_words(words)).pop();
        assert_eq!(run("mp4", "mp4 "), replace(1, "mp4 "));
        assert_eq!(run("LM3886", "lm3886 "), replace(2, "LM3886 "));
        // only the word itself is taken back, not the Chinese before it
        assert_eq!(run("LM3886", "su3cl3lm3886 "), replace(2, "LM3886 "));
        // without the space it is ordinary Chinese
        assert_eq!(last("mp4", with_words("mp4")), "ㄩㄣˋ");
        assert_eq!(run("mp4", "mp4\n"), Some(MixedAction::PassThrough));
        assert_eq!(run("mp4", "mp4cl3"), run("", "cl3"));
        // once something else touched the characters there is no way back
        let mut c = with_words("mp4");
        type_keys("mp4", &mut c);
        assert_eq!(c.preview().as_deref(), Some("mp4"));
        c.forget_converted();
        assert_eq!((c.preview(), c.on_space()), (None, MixedAction::PassThrough));
        let mut c = with_words("mp4");
        type_keys("mp4", &mut c);
        assert_eq!(c.on_backspace(), MixedAction::PassThrough);
        assert_eq!(c.on_space(), MixedAction::PassThrough);
    }

    #[test]
    fn library_word_in_preview() {
        let mut c = with_words("FORMOVA");
        type_keys("formova", &mut c);
        assert_eq!(c.preview().as_deref(), Some("FORMOVA"));
        type_keys("cl", &mut c);
        assert_eq!(c.preview().as_deref(), Some("ㄏㄠ"));
    }

    fn avoid_lone() -> MixedComposer {
        let mut c = MixedComposer::default();
        c.set_avoid_lone(true);
        c
    }

    /// 依序打完後，最後一個動作的結果：注音、送出的英文、或還留著的英文。
    fn last(input: &str, mut c: MixedComposer) -> String {
        match type_keys(input, &mut c).pop().unwrap() {
            MixedAction::Convert(s) => s.symbols,
            MixedAction::CommitText(t) => format!("en:{t}"),
            MixedAction::Replace { undo, text } => format!("replace {undo}:{text}"),
            MixedAction::Pending => format!("pending:{}", c.pending()),
            MixedAction::PassThrough => "pass".into(),
        }
    }

    #[test]
    fn avoid_lone_is_off_by_default() {
        assert_eq!(last("sjdifshjii ", MixedComposer::default()), "ㄛ");
        assert_eq!(last("ok ", MixedComposer::default()), "ㄜ");
    }

    #[test]
    fn avoid_lone_skips_stray_tail() {
        for (input, want) in [
            ("sjdifshjii ", "ㄘㄨㄛ"),
            ("hjio ", "ㄘㄨㄛ"),
            ("hjid ", "ㄘㄨㄛ"),
            ("hjii4", "ㄘㄨㄛˋ"),
            ("cll3", "ㄏㄠˇ"),
        ] {
            assert_eq!(last(input, avoid_lone()), want, "{input}");
        }
        let mut c = avoid_lone();
        let Some(MixedAction::Convert(s)) = type_keys("sjdifshjii ", &mut c).pop() else {
            panic!("not converted");
        };
        assert_eq!((s.keys.as_str(), s.dropped.as_str(), s.stray.as_str()), ("hji ", "sjdifs", "i"));
        assert!(c.is_empty());
    }

    #[test]
    fn avoid_lone_keeps_single_key_and_tone_key_characters() {
        for (input, want) in [
            ("i ", "ㄛ"),
            ("u ", "ㄧ"),
            ("5 ", "ㄓ"),
            ("g4", "ㄕˋ"),
            // a stray key in front, or leftovers of a failed try, must not block 是 / 五
            ("dg4", "ㄕˋ"),
            ("abc3g4", "ㄕˋ"),
            ("uj3", "ㄨˇ"),
            // 你 without its tone key, then 是: g and u are different kinds, nothing skipped
            ("sug4", "ㄕˋ"),
            ("cl3", "ㄏㄠˇ"),
            ("lc ", "ㄏㄠ"),
        ] {
            assert_eq!(last(input, avoid_lone()), want, "{input}");
        }
    }

    #[test]
    fn avoid_lone_leaves_english_on_space() {
        for w in ["ok", "hi", "pdf", "usb", "github", "iPhone", "hello", "win7", "dg"] {
            assert_eq!(last(&format!("{w} "), avoid_lone()), format!("en:{w} "));
        }
    }

    #[test]
    fn avoid_lone_preview() {
        for (input, want) in [
            ("hjii", Some("ㄘㄨㄛ")),
            ("cl", Some("ㄏㄠ")),
            ("i", Some("ㄛ")),
            ("dg", Some("ㄕ")),
            ("ok", Some("ㄜ")),
            // f and d collide, so a tone key would skip the f: pdf3 = ㄎㄣˇ
            ("pdf", Some("ㄎㄣ")),
            ("aq", None),
        ] {
            let mut c = avoid_lone();
            type_keys(input, &mut c);
            assert_eq!(c.preview().as_deref(), want, "{input}");
        }
    }

    /// The hint used to be computed on its own; with the switch off it must still show the
    /// longest tail that is a syllable in any tone.
    #[test]
    fn preview_unchanged_when_off() {
        let old = |raw: &str| -> Option<String> {
            let chars: Vec<char> = raw.chars().collect();
            (1..=chars.len().min(3)).rev().find_map(|len| {
                let tail = &chars[chars.len() - len..];
                let mut used = HashSet::new();
                if !tail.iter().all(|&c| key_to_symbol(c).is_some_and(|s| used.insert(slot_of(s)))) {
                    return None;
                }
                ["", "ˊ", "ˇ", "ˋ", "˙"].iter().find_map(|mark| {
                    build(tail, "", mark, String::new())
                        .map(|s| s.symbols.trim_end_matches(*mark).to_string())
                })
            })
        };
        let keys: Vec<char> = "1qaz2wsxedcrfv5tgbyhnujm8ik,9ol.0p;/-3H".chars().collect();
        for &a in &keys {
            for &b in &keys {
                for &d in &keys {
                    let raw: String = [a, b, d].iter().collect();
                    let c = MixedComposer { raw: raw.clone(), ..Default::default() };
                    assert_eq!(c.preview(), old(&raw), "{raw}");
                }
            }
        }
    }

    #[test]
    fn table_loaded() {
        assert!(valid_syllables().len() > 1300);
    }

    #[test]
    fn typed_is_what_was_pressed() {
        let typed = |input: &str| match type_keys(input, &mut with_words("Pi")).pop() {
            Some(MixedAction::Convert(s)) => s.typed,
            other => panic!("{input}: {other:?}"),
        };
        for input in ["cl3", "kicadji3", "lc ", "Hcl3", "picl3"] {
            assert_eq!(typed(input), input);
        }
        assert_eq!(typed("su3xcl3"), "xcl3");
    }

    #[test]
    fn how_common_a_whole_syllable_is() {
        let (me, _) = whole_syllable("ji", "ˇ").unwrap();
        let (rare, _) = whole_syllable("dji", "ˇ").unwrap();
        assert!(me > rare + 5, "{me} {rare}");
        assert!(whole_syllable("ji", "ˇ").unwrap().1);
        assert!(!whole_syllable("ij", "ˇ").unwrap().1);
        for keys in ["", "aji", "jj", "Ji", "j3"] {
            assert_eq!(whole_syllable(keys, "ˇ"), None, "{keys}");
        }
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
