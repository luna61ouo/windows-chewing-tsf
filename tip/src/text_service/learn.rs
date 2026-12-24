// SPDX-License-Identifier: GPL-3.0-or-later

//! 實驗性（exp_learn_english_words）：自動學英文字。純邏輯，不碰 Windows 也不碰檔案。
//!
//! 英文後面直接接中文時，英文會被當雜訊丟掉（kicad我 → 擃）。使用者看到就會把那個字刪掉
//! 重打。[`Watcher`] 認出「英文被吃掉、又被刪掉」，[`Log`] 記下來；同一個英文字兩次就學起來，
//! 刪掉後把它單獨打出來送出的，一次就學。
//!
//! 難的是英文字切在哪裡：`kicadji3` 可以是 kicad＋我，也可以是 kica＋擃。每轉出一個字，
//! 按鍵就重新算，所以英文字的開頭是確定的，只有結尾要猜，線索依可靠度：
//! 1. 刪掉以後，他把那個英文字單獨打出來送出了。
//! 2. 兩次後面接的中文不同，兩次都切得出來的才是。
//! 3. 後面剩下的那個音節常不常用。

use std::collections::BTreeMap;

use super::mixed::{MixedSyllable, TONES, is_english_word, whole_syllable};

pub(super) const LOG_FILENAME: &str = "english_learning.txt";

const DAY: u64 = 24 * 60 * 60;
/// 隔這麼久沒有第二次，就當作碰巧。
const FORGET_AFTER: u64 = 30 * DAY;
const MAX_ENTRIES: usize = 60;
/// 刪掉以後多久之內單獨打出來的英文，才算是在回答剛才那次（秒）。
pub(super) const ANSWER_WITHIN: u64 = 10 * 60;

// 分數都是 log2：差 1 分＝可能性差一倍。
/// 比這個少用的音節，不會是他要打的字。
const RARE: i32 = 7;
/// 只差這麼一點就是分不出來。
const TOO_CLOSE: i32 = 2;
/// 整段都是英文、空白只是分隔。
const NOTHING_AFTER: i32 = 17;
const SINGLE_KEY: i32 = -3;
const OUT_OF_ORDER: i32 = -8;
const IN_DICTIONARY: i32 = 6;
const TYPED_ON_ITS_OWN: i32 = 40;
/// 最多可以比最合理的切法差這麼多。最合理的那種可能根本不是英文（sscl3＝兩個手誤＋好），
/// 或是已經在字庫裡。
const NOT_THE_BEST: i32 = 4;

/// 短到看起來像手誤、其實常常接中文的字。
const SHORT_WORDS: &str = " 2d 3d 4d 2k 4k 8k 3c 4g 5g \
    ai qr pdf png jpg gif svg csv xml url css sql api app sdk cli gui ide git ssh dns ftp nas vpn \
    usb cpu gpu ram ssd hdd led lcd pcb nfc gps sim ios ocr tts stt llm mcp \
    cad cnc stl dxf bom erp crm seo sop kpi roi ceo faq npc dlc fps rpg mmo ntd usd ";

/// 還在組字、而且前面有英文被吃掉（或被字庫留下來）的一個字。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Suspect {
    /// 組字區裡第幾個字被刪掉，就算是「他不要這個結果」。
    at: usize,
    typed: String,
    kept: String,
}

/// 盯著組字區：被吃掉英文的那個字，後來有沒有被刪掉。
#[derive(Default)]
pub(super) struct Watcher {
    suspects: Vec<Suspect>,
    len: usize,
    was_backspace: bool,
}

impl Watcher {
    /// 混打剛轉出一個字；`len_before` 是轉出來以前組字區有幾個字。
    pub(super) fn converted(&mut self, syllable: &MixedSyllable, len_before: usize) {
        let kept = syllable.kept.chars().count();
        let at = if !syllable.dropped.is_empty() {
            len_before + kept
        } else if kept > 0 {
            // Deleting only the Chinese after it says nothing about the English.
            len_before + kept - 1
        } else {
            return;
        };
        self.suspects.push(Suspect {
            at,
            typed: syllable.typed.clone(),
            kept: syllable.kept.clone(),
        });
    }

    pub(super) fn forget(&mut self) {
        self.suspects.clear();
    }

    /// 每個鍵處理之前都要叫。`backspace`：這個鍵會刪掉組字區游標前的那個字。
    pub(super) fn before_key(
        &mut self,
        len: usize,
        cursor: usize,
        backspace: bool,
    ) -> Option<Suspect> {
        let left_the_buffer = len + usize::from(self.was_backspace) < self.len;
        if cursor != len || left_the_buffer {
            // The positions no longer mean anything.
            self.forget();
        }
        self.len = len;
        self.was_backspace = backspace;
        if !backspace {
            return None;
        }
        let deleted = self.suspects.iter().position(|s| s.at + 1 == cursor)?;
        Some(self.suspects.remove(deleted))
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Learned {
    pub(super) word: String,
    /// 之前自動學到、但其實切錯的字。
    pub(super) instead_of: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    at: u64,
    typed: String,
    kept: String,
    /// 後來單獨打出來的那個字。
    answer: String,
}

impl Entry {
    fn is_clearly_english(&self) -> bool {
        !self.answer.is_empty() || self.typed.chars().any(|c| c.is_ascii_uppercase())
    }

    /// 刪掉以後單獨打出來送出：一次就夠。整段都是注音的（rupwu0）可能只是又忘了打聲調，
    /// 除非是認得的英文或打了大寫。
    fn says_it_is(&self, word: &str) -> bool {
        self.answer.eq_ignore_ascii_case(word)
            && (is_known_english(word)
                || self.answer.chars().any(|c| c.is_ascii_uppercase())
                || !is_all_chinese(word))
    }
}

/// 被吃掉又被刪掉的紀錄。只留在這台電腦。
#[derive(Default, Debug, PartialEq)]
pub(super) struct Log(Vec<Entry>);

impl Log {
    pub(super) fn parse(text: &str, now: u64) -> Log {
        let entry = |line: &str| {
            let mut parts = line.split('\t').map(str::to_string);
            Some(Entry {
                at: parts.next()?.parse().ok()?,
                typed: parts.next()?,
                kept: parts.next()?,
                answer: parts.next()?,
            })
        };
        let fresh = |e: &Entry| e.at <= now && now - e.at < FORGET_AFTER;
        Log(text.lines().filter_map(entry).filter(fresh).collect())
    }

    pub(super) fn render(&self) -> String {
        let skip = self.0.len().saturating_sub(MAX_ENTRIES);
        self.0[skip..]
            .iter()
            .map(|e| format!("{}\t{}\t{}\t{}\n", e.at, e.typed, e.kept, e.answer))
            .collect()
    }

    /// 他把這個字刪掉了。`known`：字庫裡已經有的字。
    pub(super) fn deleted(
        &mut self,
        suspect: Suspect,
        now: u64,
        known: impl Fn(&str) -> bool,
    ) -> Option<Learned> {
        let entry = Entry {
            at: now,
            typed: suspect.typed,
            kept: suspect.kept,
            answer: String::new(),
        };
        if cuts(&entry, &known).is_empty() {
            return None;
        }
        self.0.push(entry);
        self.decide(self.0.len() - 1, known)
    }

    /// 他單獨打出一段英文、送出去了：如果就是剛才被吃掉的那個字，切在哪裡就確定了。
    pub(super) fn typed_alone(
        &mut self,
        text: &str,
        now: u64,
        known: impl Fn(&str) -> bool,
    ) -> Option<Learned> {
        let latest = self.0.iter().rposition(|e| {
            now.saturating_sub(e.at) < ANSWER_WITHIN && e.answer.is_empty() && {
                let answered = Entry {
                    answer: text.into(),
                    ..e.clone()
                };
                !cuts(&answered, &known).is_empty()
            }
        })?;
        self.0[latest].answer = text.into();
        self.decide(latest, known)
    }

    /// 跟第 `latest` 筆是同一個英文字的，連它自己有沒有兩筆。
    fn decide(&mut self, latest: usize, known: impl Fn(&str) -> bool) -> Option<Learned> {
        let all: Vec<_> = self.0.iter().map(|e| cuts(e, &known)).collect();
        let mut ranked: Vec<(usize, i32, &String)> = all[latest]
            .keys()
            .map(|word| {
                let scores: Vec<i32> = all.iter().filter_map(|c| c.get(word).copied()).collect();
                let average = scores.iter().sum::<i32>() / scores.len() as i32;
                (scores.len(), average, word)
            })
            .collect();
        ranked.sort_by(|a, b| b.cmp(a));
        let &(times, score, word) = ranked.first()?;
        let mentions: Vec<&Entry> = self
            .0
            .iter()
            .zip(&all)
            .filter_map(|(e, cuts)| cuts.contains_key(word).then_some(e))
            .collect();
        let needed = if self.0[latest].says_it_is(word) {
            1
        } else if mentions.iter().any(|e| e.is_clearly_english()) {
            2
        } else {
            times_needed(word)?
        };
        if times < needed {
            return None;
        }
        let close = ranked
            .get(1)
            .is_some_and(|(t, s, _)| *t == times && score - s < TOO_CLOSE);
        // Guessing wrong after a tone key shows up again as a wrong word and gets corrected
        // the same way; after a space it would just turn into English, unnoticed.
        let can_guess = times > 2 && !self.0[latest].typed.ends_with(' ');
        if close && !can_guess {
            return None;
        }

        let word = word.clone();
        let latest = &self.0[latest];
        // Only when nothing was dropped after it: "form" stays when "formova" is learned.
        let kept = &latest.kept;
        let instead_of =
            (!kept.is_empty() && cut(&latest.typed, kept.len()).is_some()).then(|| kept.clone());
        let mut spellings = vec![
            latest.answer.clone(),
            latest.typed[..word.len()].to_string(),
        ];
        for entry in mentions {
            spellings.push(entry.answer.clone());
            spellings.push(entry.typed[..word.len()].to_string());
        }
        spellings.retain(|s| s.eq_ignore_ascii_case(&word));
        // Somebody who wrote FORMOVA once wants it that way when typing formova.
        let spelling = spellings
            .iter()
            .find(|s| s.chars().any(|c| c.is_ascii_uppercase()))
            .unwrap_or(&spellings[0])
            .clone();
        let mut same_word = all.iter().map(|c| c.contains_key(&word));
        self.0.retain(|_| !same_word.next().unwrap_or(false));
        Some(Learned {
            word: spelling,
            instead_of,
        })
    }
}

/// 這次的按鍵裡，英文字可能是哪一段（小寫）→ 有多可能。
fn cuts(entry: &Entry, known: &impl Fn(&str) -> bool) -> BTreeMap<String, i32> {
    let answered = !entry.answer.is_empty();
    let forgot_tones = !answered && is_all_chinese(&entry.typed[..entry.typed.len().max(1) - 1]);
    let best = (1..entry.typed.len())
        .filter_map(|n| Some(cut(&entry.typed, n)?.1))
        .max()
        .unwrap_or(0);
    (1..entry.typed.len())
        .filter_map(|n| {
            let (head, score) = cut(&entry.typed, n)?;
            let word = head.to_ascii_lowercase();
            if !is_learnable(&word) || known(&word) {
                return None;
            }
            if answered {
                return entry
                    .answer
                    .eq_ignore_ascii_case(&word)
                    .then_some((word, TYPED_ON_ITS_OWN));
            }
            let in_dictionary = is_known_english(&word);
            let plausible =
                score >= RARE && score >= best - NOT_THE_BEST && (in_dictionary || !forgot_tones);
            plausible.then(|| (word, score + if in_dictionary { IN_DICTIONARY } else { 0 }))
        })
        .collect()
}

/// 前 `n` 個鍵是英文、後面是一個字：英文那段，和後面那個字有多常見。
fn cut(typed: &str, n: usize) -> Option<(&str, i32)> {
    let (head, rest) = typed.split_at_checked(n)?;
    let tone = rest.chars().last()?;
    let keys = &rest[..rest.len() - tone.len_utf8()];
    let mark = TONES.iter().find(|(key, _)| *key == tone)?.1;
    if keys.is_empty() {
        return (tone == ' ').then_some((head, NOTHING_AFTER));
    }
    let (common, in_order) = whole_syllable(keys, mark)?;
    let mut score = i32::from(common);
    if keys.len() == 1 {
        score += SINGLE_KEY;
    }
    if !in_order {
        score += OUT_OF_ORDER;
    }
    Some((head, score))
}

/// 太短的字、本身就是一個注音的字（up＝因），學了反而會擋到中文。
fn is_learnable(word: &str) -> bool {
    let has = |f: fn(&char) -> bool| word.chars().any(|c| f(&c));
    let long_enough = match word.len() {
        0 | 1 => false,
        2 => has(char::is_ascii_digit) || is_known_english(word),
        _ => true,
    };
    long_enough
        && word.len() <= 32
        && has(char::is_ascii_alphabetic)
        && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !word.starts_with('-')
        && !word.ends_with('-')
        && whole_syllable(word, "").is_none()
}

/// 要被吃掉幾次才算數。越像打錯的注音（zu8、vuo）要越多次；`None`：光看次數不可靠，
/// 要他單獨打出來過、或打了大寫才算（q1、2ku7）。
fn times_needed(word: &str) -> Option<usize> {
    let letters_only = word.chars().all(|c| c.is_ascii_alphabetic());
    if is_known_english(word) || letters_only && word.len() > 3 {
        Some(2)
    } else if word.len() > 2 && !word.contains(['3', '4', '6', '7']) {
        Some(3)
    } else {
        None
    }
}

fn is_known_english(word: &str) -> bool {
    SHORT_WORDS.split(' ').any(|w| w == word) || word.len() > 3 && is_english_word(word)
}

/// 整段都是一個接一個的注音：只是忘了打聲調，不是英文。
fn is_all_chinese(keys: &str) -> bool {
    if !keys.is_ascii() {
        return false;
    }
    let mut reachable = vec![false; keys.len() + 1];
    reachable[0] = true;
    for from in 0..keys.len() {
        for to in from + 1..=keys.len().min(from + 3) {
            reachable[to] |= reachable[from]
                && TONES.iter().any(|(_, mark)| {
                    whole_syllable(&keys[from..to], mark)
                        .is_some_and(|(common, in_order)| in_order && i32::from(common) > RARE)
                });
        }
    }
    reachable[keys.len()]
}

#[cfg(test)]
mod tests {
    use super::super::mixed::{MixedAction, MixedComposer};
    use super::*;
    use std::collections::HashMap;

    /// The input method without Windows: what is being composed is a list of characters.
    #[derive(Default)]
    struct Ime {
        mixed: MixedComposer,
        watcher: Watcher,
        log: String,
        composing: Vec<char>,
        words: Vec<String>,
        now: u64,
    }

    impl Ime {
        fn knowing(words: &str) -> Ime {
            let mut ime = Ime {
                now: 1_000_000_000,
                ..Default::default()
            };
            ime.words = words.split_whitespace().map(str::to_string).collect();
            ime.use_words();
            ime
        }
        fn use_words(&mut self) {
            let table: HashMap<_, _> = self
                .words
                .iter()
                .map(|w| (w.to_lowercase(), w.clone()))
                .collect();
            self.mixed.set_words(table);
        }
        fn learn(&mut self, change: impl FnOnce(&mut Log, u64, &MixedComposer) -> Option<Learned>) {
            let mut log = Log::parse(&self.log, self.now);
            let learned = change(&mut log, self.now, &self.mixed);
            self.log = log.render();
            if let Some(Learned { word, instead_of }) = learned {
                self.words.retain(|w| Some(w) != instead_of.as_ref());
                self.words.push(word);
                self.use_words();
            }
        }
        /// `<` is Backspace, a newline is Enter, `|` commits everything.
        fn keys(&mut self, input: &str) -> &mut Ime {
            for key in input.chars() {
                self.now += 1;
                let backspace = key == '<' && self.mixed.is_empty();
                let len = self.composing.len();
                if let Some(gone) = self.watcher.before_key(len, len, backspace) {
                    self.learn(|log, now, mixed| {
                        log.deleted(gone, now, |w| mixed.is_library_word(w))
                    });
                }
                let action = match key {
                    '<' => self.mixed.on_backspace(),
                    '\n' | '|' => self.mixed.on_enter(),
                    ' ' => self.mixed.on_space(),
                    _ => self.mixed.on_char(key),
                };
                match action {
                    MixedAction::Convert(s) => {
                        self.composing.extend(s.kept.chars());
                        self.composing.push('字');
                        self.watcher.converted(&s, len);
                    }
                    MixedAction::CommitText(text) => {
                        self.composing.clear();
                        self.learn(|log, now, mixed| {
                            log.typed_alone(text.trim(), now, |w| mixed.is_library_word(w))
                        });
                    }
                    MixedAction::PassThrough if key == '<' => drop(self.composing.pop()),
                    MixedAction::PassThrough => self.composing.clear(),
                    MixedAction::Pending | MixedAction::Replace { .. } => {}
                }
            }
            self
        }
        fn words(&self) -> Vec<&str> {
            self.words.iter().map(String::as_str).collect()
        }
    }

    fn learned(input: &str) -> Vec<String> {
        let mut ime = Ime::knowing("");
        ime.keys(input);
        ime.words
    }

    #[test]
    fn same_mistake_twice() {
        assert_eq!(learned("kicadji3<"), [""; 0]);
        assert_eq!(learned("kicadji3<kicadji3<"), ["kicad"]);
        assert_eq!(learned("3dji3<3dji3<"), ["3d"]);
        assert_eq!(learned("formovacl3<formovacl3<"), ["formova"]);
        assert_eq!(learned("pdfu3<pdfu3<"), ["pdf"]);
        assert_eq!(learned("4kcl3<4kji3<"), ["4k"]);
        // and from then on it works
        let mut ime = Ime::knowing("");
        ime.keys("kicadji3<kicadji3<kicadji3");
        assert_eq!(ime.composing.iter().collect::<String>(), "kicad字");
    }

    #[test]
    fn what_could_be_a_typo_takes_more() {
        assert_eq!(learned("x50ji3<x50cl3<"), [""; 0]);
        assert_eq!(learned("x50ji3<x50cl3<x50ji3<"), ["x50"]);
        assert_eq!(learned("x50ji3<x50\nx50ji3<"), ["x50"]);
        assert_eq!(learned("B70ji3<b70ji3<"), ["B70"]);
        assert_eq!(learned("vyuji3<vyucl3<"), [""; 0]);
        for typo in ["2ku7", "q1"] {
            assert_eq!(learned(&format!("{typo}ji3<").repeat(5)), [""; 0]);
            assert_eq!(
                learned(&format!("{typo}ji3<{typo}\n{typo}ji3<")).len(),
                1,
                "{typo}"
            );
        }
    }

    #[test]
    fn different_chinese_after_it_settles_where_it_ends() {
        assert_eq!(learned("kicadji3<kicad2k7<"), ["kicad"]);
        assert_eq!(learned("formovaru <formovacl3<"), ["formova"]);
        // 停 or 贏: only something else after it tells
        assert_eq!(learned("wxyzwu/6<wxyzwu/6<"), [""; 0]);
        assert_eq!(learned("wxyzwu/6<wxyzji3<"), ["wxyz"]);
        assert_eq!(learned("wxyzwu/6<wxyzwji3<"), ["wxyzw"]);
    }

    #[test]
    fn typing_it_on_its_own_settles_where_it_ends() {
        for answer in ["wxyzw\n", "wxyzw\nu/6|"] {
            assert_eq!(learned(&format!("wxyzwu/6<{answer}wxyzwu/6<")), ["wxyzw"]);
            assert_eq!(learned(&format!("wxyzwu/6<wxyzwu/6<{answer}")), ["wxyzw"]);
        }
        assert_eq!(learned("wxyzwu/6<wxyz\nwxyzwu/6<"), ["wxyz"]);
        // other English is not an answer
        assert_eq!(learned("wxyzwu/6<wxyzwu/6<hello xy\n"), [""; 0]);
        // too late to be about that mistake
        let mut ime = Ime::knowing("");
        ime.keys("wxyzwu/6<wxyzwu/6<").now += ANSWER_WITHIN;
        assert!(ime.keys("wxyz\n").words().is_empty());
    }

    #[test]
    fn typing_it_on_its_own_is_enough_once() {
        assert_eq!(learned("wxyzwu/6<wxyz\n"), ["wxyz"]);
        assert_eq!(learned("CPUs84<CPU\n"), ["CPU"]);
        assert_eq!(learned("SPSSDcl3<SPSSD\n"), ["SPSSD"]);
        assert_eq!(learned("cpus84<cpu\n"), ["cpu"]);
        // not without the mistake, without deleting it, or when it was something else
        assert_eq!(learned("wxyz\n"), [""; 0]);
        assert_eq!(learned("wxyzwu/6|wxyz\n"), [""; 0]);
        assert_eq!(learned("wxyzwu/6<hello\n"), [""; 0]);
        // forgot the tones both times: 今天
        assert_eq!(learned("rupwu0 <rupwu0\n"), [""; 0]);
    }

    #[test]
    fn guesses_the_third_time() {
        assert_eq!(learned("wxyzwu/6<wxyzwu/6<wxyzwu/6<"), ["wxyzw"]);
    }

    #[test]
    fn space_after_english() {
        assert_eq!(learned("kicad <kicad <"), ["kicad"]);
        assert_eq!(learned("notion <"), [""; 0]);
        assert_eq!(learned("formovaru <formovaru <"), ["formova"]);
        // wxyz經 or wxyzru/: wait for something clearer
        assert_eq!(learned("wxyzru/ <wxyzru/ <wxyzru/ <"), [""; 0]);
        assert_eq!(learned("wxyzru/ <wxyzru/ <wxyz\n"), ["wxyz"]);
    }

    #[test]
    fn noticed_later() {
        // more Chinese typed before going back to it
        assert_eq!(learned("ji3kicadji3cl3<<kicadji3su3<<"), ["kicad"]);
        // deleting only what came after it says nothing
        assert_eq!(learned("kicadji3cl3<kicadji3cl3<"), [""; 0]);
        // already sent to the application
        assert_eq!(learned("kicadji3|<kicadji3|<"), [""; 0]);
        // the position is taken by another character by then
        assert_eq!(learned("kicadji3|cl3<kicadji3|cl3<"), [""; 0]);
    }

    #[test]
    fn ordinary_typing_mistakes_are_not_words() {
        for typed in [
            // forgot the tones: 今天, 他說, 家裡, 媽媽
            "rupwu0 ",
            "w8gji ",
            "ru8xu3",
            "a8a87",
            "rupwu0gjo4",
            // a stray key or two
            "xcl3",
            "sscl3",
            "asu3",
            "ncji3",
            // one key pressed twice
            "ccl3",
            "hjii ",
            "xuu3",
            // no English in it
            "cl3",
            "su3",
            "u ",
        ] {
            assert_eq!(learned(&format!("{typed}<").repeat(4)), [""; 0], "{typed}");
        }
        assert_eq!(learned("asdfcl3<qwezji3<zxcvsu3<"), [""; 0]);
    }

    #[test]
    fn would_get_in_the_way_of_chinese() {
        // 今, 家: these keys are a whole character
        assert_eq!(learned("rupji3<rup\nrupji3<rup\n"), [""; 0]);
        assert_eq!(learned("ru8ji3<ru8\nru8ji3<ru8\n"), [""; 0]);
    }

    #[test]
    fn known_words_are_left_alone() {
        let mut ime = Ime::knowing("KiCad");
        ime.keys("kicadji3<<<<<<<")
            .keys("kicadji3<<<<<<<")
            .keys("kicadji3<<<<<<<");
        assert_eq!(ime.words(), ["KiCad"]);
        assert!(ime.composing.is_empty());
    }

    #[test]
    fn spelling_with_capitals_wins() {
        assert_eq!(learned("FORMOVAcl3<formovacl3<"), ["FORMOVA"]);
        assert_eq!(learned("formovacl3<FORMOVAcl3<"), ["FORMOVA"]);
        assert_eq!(learned("formovacl3<Formova\nformovacl3<"), ["Formova"]);
        assert_eq!(learned("3Dji3<3Dji3<"), ["3D"]);
    }

    #[test]
    fn a_word_cut_wrong_is_corrected() {
        let mut ime = Ime::knowing("wxyzw");
        ime.keys("wxyzwu/6<<").keys("wxyzwu/6<<");
        assert_eq!(ime.words(), ["wxyz"]);
        let mut ime = Ime::knowing("wxyzw");
        ime.keys("wxyzwu/6<<wxyz\nwxyzwu/6<<");
        assert_eq!(ime.words(), ["wxyz"]);
        // deleting just the Chinese keeps the word
        let mut ime = Ime::knowing("wxyzw");
        ime.keys("wxyzwu/6<u/6<u/6|wxyzwu/6<u/6<");
        assert_eq!(ime.words(), ["wxyzw"]);
    }

    #[test]
    fn a_longer_word_than_the_known_one() {
        let mut ime = Ime::knowing("form");
        ime.keys("formovacl3<<<<<formovacl3<<<<<");
        assert_eq!(ime.words(), ["form", "formova"]);
    }

    #[test]
    fn forgets_after_a_while_and_after_learning() {
        let mut ime = Ime::knowing("");
        ime.keys("kicadji3<").now += FORGET_AFTER;
        assert!(ime.keys("kicadji3<").words().is_empty());
        ime.keys("kicadji3<");
        assert_eq!(ime.words(), ["kicad"]);
        assert_eq!(ime.log, "");
        // deleted from the list by the user: not back after a single mistake
        ime.words.clear();
        ime.use_words();
        assert!(ime.keys("kicadji3<").words().is_empty());
    }

    #[test]
    fn log_survives_the_file() {
        let mut ime = Ime::knowing("");
        ime.keys("kicad <");
        // answered, but not learned: from a version that wanted it twice
        ime.log += &format!("{}\twxyzwu/6\t\twxyz\n", ime.now);
        let log = Log::parse(&ime.log, ime.now);
        assert_eq!(log.0.len(), 2);
        assert_eq!(
            (log.0[0].typed.as_str(), log.0[1].answer.as_str()),
            ("kicad ", "wxyz")
        );
        assert_eq!(Log::parse(&log.render(), ime.now), log);
        // whatever is in there, never a crash
        for text in [
            "",
            "\n\n",
            "x",
            "1\t2",
            "5\t\t\t\n6\t字\t字\t字\n",
            "9\ta\tlonger\t",
        ] {
            let mut log = Log::parse(text, 10);
            let gone = Suspect {
                at: 0,
                typed: "kicadji3".into(),
                kept: String::new(),
            };
            assert_eq!(log.deleted(gone, 10, |_| false), None, "{text:?}");
        }
        let many = "1\tkicadji3\t\t\n".repeat(500);
        assert_eq!(Log::parse(&many, 2).render().lines().count(), MAX_ENTRIES);
    }
}
