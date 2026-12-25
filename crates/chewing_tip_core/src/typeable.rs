// SPDX-License-Identifier: GPL-3.0-or-later

//! The last check before text goes into the user's program.

/// Without the characters nobody can see: a line break would run a command in a terminal,
/// and the direction marks make text read differently from what it is. Words, symbols and
/// shortcuts all come from files that something else may have written to.
pub fn typeable(text: &str) -> String {
    text.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::typeable;

    #[test]
    fn nothing_that_acts_like_a_key() {
        assert_eq!(typeable("calc\r\n\u{1b}[A\u{202e}x\t"), "calc[Ax");
        let family = "，「露娜」 a\u{3000}\u{1F468}\u{200D}\u{1F469}";
        assert_eq!(typeable(family), family);
    }
}
