// SPDX-License-Identifier: GPL-3.0-or-later

//! 使用者的英文字庫：純文字、一行一個字，放在使用者資料夾的 `english_words.txt`。
//! 自動學到的字（實驗性）格式一樣，另外放在 `english_learned.txt`，不跟自己加的混在一起。
//! 只有字串處理，不碰檔案（讀寫在 `Config`），設定視窗和輸入法共用同一套規則。

use std::collections::{HashMap, HashSet};

pub const FILENAME: &str = "english_words.txt";
pub const LEARNED_FILENAME: &str = "english_learned.txt";

/// 混打時打得出來的字元才有用：英數字，加上本身是注音鍵的 - . , / ;
pub fn is_usable(word: &str) -> bool {
    !word.is_empty()
        && word.len() <= 64
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.,/;".contains(&b))
}

/// 去頭尾空白、空行，大小寫不同算同一個字（留先出現的）。順序不變；不能用的行也留著，
/// 免得使用者打的東西無聲消失。
pub fn normalize(text: &str) -> String {
    let mut seen = HashSet::new();
    let mut out = String::new();
    for word in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if !word.is_empty() && seen.insert(word.to_lowercase()) {
            out.push_str(word);
            out.push('\n');
        }
    }
    out
}

/// 匯入＝合併：原有的字都留著，只加新的。
pub fn merge(current: &str, incoming: &str) -> String {
    normalize(&format!(
        "{current}\n{}",
        incoming.trim_start_matches('\u{feff}')
    ))
}

/// 小寫 → 使用者存的寫法。
pub fn lookup_table(text: &str) -> HashMap<String, String> {
    normalize(text)
        .lines()
        .filter(|w| is_usable(w))
        .map(|w| (w.to_ascii_lowercase(), w.to_string()))
        .collect()
}

/// 外面拿來的檔案：UTF-8（有沒有 BOM 都可以），或記事本／PowerShell 存的 UTF-16。
pub fn decode(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| unit([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xff, 0xfe, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_keeps_order_and_first_spelling() {
        assert_eq!(normalize("\u{feff} FORMOVA \r\n\r\nLM3886\nformova\n"), "FORMOVA\nLM3886\n");
        assert_eq!(normalize(""), "");
    }

    #[test]
    fn merge_never_drops_existing_words() {
        assert_eq!(merge("FORMOVA\nPi", "\u{feff}pi\nMegavac"), "FORMOVA\nPi\nMegavac\n");
        assert_eq!(merge("FORMOVA\n", ""), "FORMOVA\n");
    }

    #[test]
    fn unusable_lines_stay_in_the_file_but_not_in_the_table() {
        let text = "Claude Code\n露娜\nwi-fi\nC++\n";
        assert_eq!(normalize(text), text);
        let table = lookup_table(text);
        assert_eq!(table.len(), 1);
        assert_eq!(table["wi-fi"], "wi-fi");
    }

    #[test]
    fn decode_common_encodings() {
        for bytes in [
            b"Pi\nQwen".to_vec(),
            b"\xef\xbb\xbfPi\nQwen".to_vec(),
            [vec![0xff, 0xfe], "Pi\nQwen".encode_utf16().flat_map(u16::to_le_bytes).collect()].concat(),
            [vec![0xfe, 0xff], "Pi\nQwen".encode_utf16().flat_map(u16::to_be_bytes).collect()].concat(),
        ] {
            assert_eq!(decode(&bytes), "Pi\nQwen");
        }
    }
}
