//! Text as it is compared, shortened and counted.

use unicode_normalization::UnicodeNormalization;

/// White space, including the four ASCII separators (U+001C to U+001F).
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

pub fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

pub fn trim_start(text: &str) -> &str {
    text.trim_start_matches(is_space)
}

/// Collapse whitespace runs; `limit` 0 means no truncation.
pub fn one_line(text: &str, limit: usize) -> String {
    let mut line = String::new();
    let mut count = 0;
    // Where the text ends if it has to make room for the `…`.
    let mut cut = 0;
    for word in text.split(is_space).filter(|word| !word.is_empty()) {
        let space = if line.is_empty() { "" } else { " " };
        if limit == 0 {
            line.push_str(space);
            line.push_str(word);
            continue;
        }
        for c in space.chars().chain(word.chars()) {
            if count == limit {
                line.truncate(cut);
                line.push('…');
                return line;
            }
            line.push(c);
            count += 1;
            if count < limit {
                cut = line.len();
            }
        }
    }
    line
}

pub fn char_len(text: &str) -> usize {
    text.chars().count()
}

/// The first `count` characters.
pub fn take_chars(text: &str, count: usize) -> &str {
    match text.char_indices().nth(count) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

/// Key for name comparison: NFKC, full case folding, single spaces.
pub fn norm(text: &str) -> String {
    if text.is_ascii() {
        return one_line(&text.to_ascii_lowercase(), 0);
    }
    match text.chars().map(fold_alone).collect::<Option<String>>() {
        Some(folded) => one_line(&folded, 0),
        None => fold(text),
    }
}

/// What `fold` makes of a character that neither combines with others nor
/// becomes several. That is most Japanese text, and much faster than `fold`.
fn fold_alone(c: char) -> Option<char> {
    match c {
        '\0'..='\x7f' => Some(c.to_ascii_lowercase()),
        '\u{3000}' => Some(' '),
        // The wide forms of ASCII.
        '！'..='～' => {
            let narrow = u8::try_from(u32::from(c) - 0xfee0).ok()?;
            Some(narrow.to_ascii_lowercase().into())
        }
        // Dashes, quotation marks, arrows, lines, shapes and symbols.
        '–' | '—' | '‘'..='”' | '←'..='⇿' | '─'..='➿'
        // Punctuation, kana and ideographs.
        | '、'..='】' | '〜' | 'ぁ'..='ゖ' | 'ァ'..='ー' | '一'..='\u{9fff}'
        | '\u{1f300}'..='\u{1f6ff}' => Some(c),
        _ => None,
    }
}

fn fold(text: &str) -> String {
    // Lower, upper, lower folds case fully: ß, ẞ and SS all meet. It would
    // also merge the dotless ı with i, and lowercasing makes the sigma that
    // ends a word a different one.
    let folded = text
        .nfkc()
        .collect::<String>()
        .split('ı')
        .map(|part| part.to_lowercase().to_uppercase().to_lowercase())
        .collect::<Vec<_>>()
        .join("ı")
        .replace('ς', "σ");
    one_line(&folded, 0)
}

pub fn dedupe<I: IntoIterator<Item = String>>(values: I) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        let value = trim(&value).to_string();
        if !value.is_empty() && !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

/// With a comma between groups of three digits.
pub fn thousands(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// FNV-1a, 32 bits, as eight hex digits. It is part of the names of saved
/// transcripts, so the fallback script computes the same.
pub fn fnv1a(text: &str) -> String {
    let mut value: u32 = 0x811C_9DC5;
    for byte in text.bytes() {
        value = (value ^ u32::from(byte)).wrapping_mul(0x0100_0193);
    }
    format!("{value:08x}")
}

/// Percent-encode everything but unreserved characters and `/`.
pub fn url_quote(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~/".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub fn url_unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let decoded = (bytes[index] == b'%')
            .then(|| text.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match decoded {
            Some(byte) => {
                out.push(byte);
                index += 3;
            }
            None => {
                out.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_collapses_and_truncates_by_character() {
        assert_eq!(one_line("  a\n\tb  c ", 0), "a b c");
        assert_eq!(one_line("日本語のテキスト", 4), "日本語…");
        assert_eq!(one_line("abcd", 4), "abcd");
        assert_eq!(one_line("ab  cd", 4), "ab …");
        assert_eq!(one_line("ab c ", 4), "ab c");
        assert_eq!(one_line("ab", 1), "…");
        assert_eq!(one_line(" a ", 1), "a");
    }

    #[test]
    fn thousands_groups_digits() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1234), "1,234");
        assert_eq!(thousands(1234567), "1,234,567");
    }

    #[test]
    fn fnv1a_matches_reference_vectors() {
        assert_eq!(fnv1a(""), "811c9dc5");
        assert_eq!(fnv1a("a"), "e40c292c");
        assert_eq!(fnv1a("foobar"), "bf9cf968");
    }

    #[test]
    fn norm_folds_case_and_width() {
        assert_ne!(norm("Isı"), norm("Isi"));
        assert!(norm("ΟΔΟΣ1").contains(&norm("οδος")));
        assert_eq!(norm("Straße  PLAN"), norm("STRASSE plan"));
        assert_eq!(norm("STRAẞE"), norm("strasse"));
        assert_eq!(norm("ｐａｒｓｅｒ"), "parser");
        assert_eq!(norm(" A\u{1c}b\tC\n"), "a b c");
    }

    #[test]
    fn folding_characters_alone_gives_the_same() {
        let mut alone = 0;
        for c in '\0'..=char::MAX {
            let Some(folded) = fold_alone(c) else {
                continue;
            };
            alone += 1;
            for (before, after) in [("", ""), ("x", "y"), ("か", "は")] {
                let expected = one_line(&format!("{before}{folded}{after}"), 0);
                assert_eq!(fold(&format!("{before}{c}{after}")), expected, "{c:?}");
            }
        }
        assert!(alone > 21_000);
        // What combines, or becomes several characters, is left to `fold`.
        for text in [
            "か\u{3099}",
            "e\u{301}",
            "ｶﾞ",
            "㍿",
            "…",
            "ß",
            "Ⅳ",
            "ς",
            "\u{1100}\u{1161}",
        ] {
            assert!(text.chars().any(|c| fold_alone(c).is_none()), "{text}");
        }
    }

    #[test]
    fn url_round_trip() {
        assert_eq!(url_quote("/a b/é.db"), "/a%20b/%C3%A9.db");
        assert_eq!(url_unquote("/a%20b/%C3%A9.db"), "/a b/é.db");
    }
}
