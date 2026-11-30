// SPDX-License-Identifier: Apache-2.0

//! The two text rules the protocol pages define: blank text (`framing.md#white-space`) and names compared without
//! regard to case (`result-schema.md#names`).

use crate::name_case::SIMPLE_UPPERCASE;

/// Whether text is blank: empty, or only characters of the Unicode `White_Space` property.
#[must_use]
pub fn is_blank(text: &str) -> bool {
    text.chars().all(is_white_space)
}

/// Whether a character has the Unicode `White_Space` property, exactly: U+0009 to U+000D, U+0020, U+0085, U+00A0,
/// U+1680, U+2000 to U+200A, U+2028, U+2029, U+202F, U+205F and U+3000.
#[must_use]
pub fn is_white_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{0085}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
    )
}

/// The simple uppercase mapping of a code point in Unicode 16.0 (`UnicodeData.txt`), or the code point itself when it
/// has none; U+0131 and U+017F are always kept. The mappings are the repository's shared table, embedded, never the
/// platform's own case functions, so names compare the same whatever Unicode version the standard library carries.
#[must_use]
pub fn simple_uppercase(c: char) -> char {
    let code = u32::from(c);
    match SIMPLE_UPPERCASE.binary_search_by_key(&code, |(from, _)| *from) {
        Ok(at) => char::from_u32(SIMPLE_UPPERCASE[at].1).unwrap_or(c),
        Err(_) => c,
    }
}

/// A name with each code point replaced by its simple uppercase mapping: two names are the same without regard to
/// case exactly when their folds are equal.
#[must_use]
pub fn fold_case(name: &str) -> String {
    name.chars().map(simple_uppercase).collect()
}

/// Whether two names are the same without regard to case, by the result schema's rule.
#[must_use]
pub fn same_name(a: &str, b: &str) -> bool {
    a.chars().map(simple_uppercase).eq(b.chars().map(simple_uppercase))
}

#[cfg(test)]
mod tests {
    use super::{SIMPLE_UPPERCASE, fold_case, same_name, simple_uppercase};

    /// The embedded table is the repository's shared `unicode/name-case-16.0.0.txt`, mapping for mapping.
    #[test]
    fn the_embedded_table_is_the_shared_file() {
        let mut dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let path = loop {
            let candidate = dir.join("unicode").join("name-case-16.0.0.txt");
            if candidate.is_file() {
                break candidate;
            }
            assert!(dir.pop(), "unicode/name-case-16.0.0.txt is missing above the crate");
        };
        let text = std::fs::read_to_string(&path).unwrap();
        let file: Vec<(u32, u32)> = text
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                let (from, to) = line.split_once(';').unwrap();
                (u32::from_str_radix(from, 16).unwrap(), u32::from_str_radix(to, 16).unwrap())
            })
            .collect();
        assert_eq!(file.len(), 1475);
        assert_eq!(file, SIMPLE_UPPERCASE.to_vec(), "regenerate protocol/src/name_case.rs from the file");
    }

    #[test]
    fn names_compare_by_unicode_16() {
        assert!(same_name("ǆ", "Ǆ") && same_name("ǅ", "Ǆ") && same_name("ς", "Σ") && same_name("σ", "Σ"));
        for (a, b) in [("ı", "I"), ("ı", "i"), ("ſ", "S"), ("\u{212A}", "k"), ("ß", "SS"), ("İ", "i")] {
            assert!(!same_name(a, b), "{a} and {b}");
        }
        // Mappings Unicode 16.0 added: U+019B to U+A7DC and the Garay small letters.
        assert_eq!(simple_uppercase('\u{019B}'), '\u{A7DC}');
        assert_eq!(simple_uppercase('\u{10D70}'), '\u{10D50}');
        // A mapping Unicode 17.0 added is not one of 16.0's.
        assert_eq!(simple_uppercase('\u{A7CF}'), '\u{A7CF}');
        assert_eq!(simple_uppercase('\u{1F80}'), '\u{1F88}');
        assert_eq!(fold_case("ǆemal"), "ǄEMAL");
    }
}
