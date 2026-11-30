// SPDX-License-Identifier: Apache-2.0

//! A string literal's value as the compiler reads it from its source text, for `mql!`'s format string and the derives'
//! `rename` and `rename_all`, so a name holding `\r`, `\u{85}` or any other escape is the name the literal spells.

/// The value of a string literal's source text: a plain literal with its escapes read, `\n`, `\r`, `\t`, `\\`, `\0`,
/// `\'`, `\"`, `\x…`, `\u{…}` and a line continuation, which skips the spaces, tabs and line breaks after it, or a raw
/// one, `r"…"` with any number of `#`. `None` for text that is no string literal.
pub(crate) fn string_value(literal: &str) -> Option<String> {
    if let Some(raw) = literal.strip_prefix('r') {
        let hashes = raw.len() - raw.trim_start_matches('#').len();
        let closing = format!("\"{}", "#".repeat(hashes));
        return raw[hashes..].strip_prefix('"').and_then(|b| b.strip_suffix(&closing)).map(str::to_owned);
    }
    let body = literal.strip_prefix('"').and_then(|b| b.strip_suffix('"'))?;
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '\\' => out.push('\\'),
            '0' => out.push('\0'),
            '\'' => out.push('\''),
            '"' => out.push('"'),
            'x' => {
                let hex: String = chars.by_ref().take(2).collect();
                out.push(char::from(u8::from_str_radix(&hex, 16).ok().filter(u8::is_ascii)?));
            }
            'u' => {
                if chars.next() != Some('{') {
                    return None;
                }
                let hex: String = chars.by_ref().take_while(|c| *c != '}').filter(|c| *c != '_').collect();
                out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
            }
            '\n' => {
                // The compiler skips spaces, tabs and line breaks after a line continuation, and keeps any other
                // white space, such as U+00A0, with a warning.
                while chars.peek().is_some_and(|c| matches!(c, ' ' | '\t' | '\n' | '\r')) {
                    chars.next();
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::string_value;

    #[test]
    fn a_literal_is_the_text_it_spells() {
        for (literal, value) in [
            (r#""plain""#, "plain"),
            (r#""a\nb\rc\td\\e\0f\'g\"h""#, "a\nb\rc\td\\e\0f'g\"h"),
            (r#""\x41\u{85}\u{20_28}""#, "A\u{85}\u{2028}"),
            ("\"I\\\n      64\"", "I64"),
            // A line continuation skips what the compiler skips, spaces, tabs and line breaks, and no other white space.
            ("\"a\\\n \t\n\r b\"", "ab"),
            ("\"a\\\n \u{a0}b\"", "a\u{a0}b"),
            ("\"a\\\n\u{3000}\u{85}b\"", "a\u{3000}\u{85}b"),
            (r#"r"a\nb""#, "a\\nb"),
            (r###"r##"a"#b"##"###, "a\"#b"),
        ] {
            assert_eq!(string_value(literal).as_deref(), Some(value), "{literal}");
        }
        for not_a_string in ["2", "'c'", "b\"x\"", "\"open", "\"\\q\""] {
            assert_eq!(string_value(not_a_string), None, "{not_a_string}");
        }
    }
}
