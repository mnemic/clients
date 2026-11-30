// SPDX-License-Identifier: Apache-2.0

//! Rust identifiers of MQL names: types and variants in `PascalCase`, fields in `snake_case`, constants in
//! `SCREAMING_SNAKE_CASE`, each unique within its scope, of the letters and digits of a name's NFKC form that Rust's
//! identifiers hold; and catalog text safe inside a comment and shown in a doc comment as a code span.

use std::collections::HashSet;

use unicode_normalization::UnicodeNormalization;

use crate::Error;

/// Rust's keywords, which a field takes as a raw identifier.
const KEYWORDS: [&str; 51] = [
    "as",
    "async",
    "await",
    "break",
    "const",
    "continue",
    "dyn",
    "else",
    "enum",
    "extern",
    "false",
    "fn",
    "for",
    "gen",
    "if",
    "impl",
    "in",
    "let",
    "loop",
    "match",
    "mod",
    "move",
    "mut",
    "pub",
    "ref",
    "return",
    "static",
    "struct",
    "trait",
    "true",
    "type",
    "unsafe",
    "use",
    "where",
    "while",
    "abstract",
    "become",
    "box",
    "do",
    "final",
    "macro",
    "override",
    "priv",
    "try",
    "typeof",
    "unsized",
    "virtual",
    "yield",
    "union",
    "macro_rules",
    "raw",
];

/// Keywords no raw identifier can be.
const UNRAWABLE: [&str; 5] = ["self", "Self", "super", "crate", "_"];

/// A name as the catalog writes it, `[Namespace].[Name]` or `[Name]`, each `]` of a name doubled, as its namespace
/// (empty at the top level) and its name: `[Sales [EU]]].[Orders]` is `Orders` in `Sales [EU]`, and `[x]].[y]` the
/// one name `x].[y`.
pub(crate) fn parse_name(name: &str) -> Result<(String, String), Error> {
    let refused = || Error::new(format!("{name:?} is no name in the form [Namespace].[Name] or [Name]"));
    let mut parts = mnemic::protocol::read_names(name).ok_or_else(refused)?;
    match parts.len() {
        1 => Ok((String::new(), parts.remove(0))),
        2 => {
            let own = parts.remove(1);
            Ok((parts.remove(0), own))
        }
        _ => Err(refused()),
    }
}

/// Whether a character is a letter or a digit of a word: alphanumeric, and of Unicode's `XID_Continue`, which Rust's
/// identifiers are made of (UAX #31).
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() && unicode_ident::is_xid_continue(c)
}

/// An identifier in Unicode's normalization form NFKC, without a character no identifier holds: the form rustc's
/// `uncommon_codepoints` lint, which only a crate root can allow, asks for, and one in which two names that differ only
/// in how their letters are encoded, which rustc's NFC normalization would make one identifier, meet in [`Table`] and
/// take numbers.
fn normalized(ident: &str) -> String {
    ident.nfkc().filter(|c| *c == '_' || unicode_ident::is_xid_continue(*c)).collect()
}

/// A name's words: the runs of the characters [`is_word_char`] keeps in its NFKC form, apostrophes dropped, each split
/// again where a lower-case letter or a digit meets an upper-case one, and before the last capital of a run of capitals
/// that a lower-case letter follows, so `It's refunded` is `Its refunded`, `PostalCode` is `Postal Code`, `HTTPServer`
/// is `HTTP Server`, `Area m²` is `Area m2` and `ｉｄ` is `id`.
fn words(name: &str) -> Vec<String> {
    let cleaned: String = name.nfkc().filter(|c| *c != '\'' && *c != '\u{2019}').collect();
    let mut out = Vec::new();
    for run in cleaned.split(|c: char| !is_word_char(c)).filter(|r| !r.is_empty()) {
        let chars: Vec<char> = run.chars().collect();
        let mut word = String::new();
        for (i, c) in chars.iter().enumerate() {
            let previous = i.checked_sub(1).map(|p| chars[p]);
            let next = chars.get(i + 1);
            let boundary = c.is_uppercase()
                && previous.is_some_and(|p| {
                    p.is_lowercase() || p.is_numeric() || (p.is_uppercase() && next.is_some_and(|n| n.is_lowercase()))
                });
            if boundary && !word.is_empty() {
                out.push(std::mem::take(&mut word));
            }
            word.push(*c);
        }
        if !word.is_empty() {
            out.push(word);
        }
    }
    out
}

/// The words of a name joined in `PascalCase`, each word's first letter upper case and the rest kept.
fn pascal(name: &str) -> String {
    let joined: String = words(name)
        .iter()
        .map(|w| {
            let mut chars = w.chars();
            chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default()
        })
        .collect();
    normalized(&joined)
}

/// A type or variant identifier: `fallback` when the name has no word, prefixed with `X` when it begins with a
/// character no identifier begins with, a digit among them.
pub(crate) fn type_ident(name: &str, fallback: &str) -> String {
    let ident = pascal(name);
    match ident.chars().next() {
        None => fallback.to_owned(),
        Some(c) if !unicode_ident::is_xid_start(c) => format!("X{ident}"),
        Some(_) => ident,
    }
}

/// The type of a bracketed MQL name: its namespace's words and its own, in `PascalCase`.
pub(crate) fn type_of(name: &str) -> Result<String, Error> {
    let (namespace, own) = parse_name(name)?;
    Ok(type_ident(&format!("{namespace} {own}"), "Unnamed"))
}

/// The `snake_case` words of a name, `field` when it has none, prefixed with `field_` when it begins with a character
/// no identifier begins with, as `2nd` becomes `field_2nd`.
fn snake(name: &str) -> String {
    let joined = normalized(&words(name).iter().map(|w| w.to_lowercase()).collect::<Vec<_>>().join("_"));
    match joined.chars().next() {
        None => "field".to_owned(),
        Some(c) if !unicode_ident::is_xid_start(c) => format!("field_{joined}"),
        Some(_) => joined,
    }
}

/// A field's identifier, a keyword written raw.
pub(crate) fn field_ident(name: &str) -> String {
    let snake = snake(name);
    if UNRAWABLE.contains(&snake.as_str()) {
        format!("{snake}_")
    } else if KEYWORDS.contains(&snake.as_str()) {
        format!("r#{snake}")
    } else {
        snake
    }
}

/// A constant's identifier.
pub(crate) fn const_ident(name: &str) -> String {
    let upper = normalized(&snake(name).to_uppercase());
    if upper == "SELF" { "SELF_".to_owned() } else { upper }
}

/// Hands out identifiers, appending the lowest free number to one already taken, compared exactly.
#[derive(Clone, Debug, Default)]
pub(crate) struct Table {
    taken: HashSet<String>,
}

impl Table {
    pub(crate) fn with(reserved: &[&str]) -> Self {
        Self { taken: reserved.iter().map(|r| (*r).to_owned()).collect() }
    }

    pub(crate) fn take(&mut self, name: &str) -> String {
        let (raw, plain) = match name.strip_prefix("r#") {
            Some(plain) => ("r#", plain),
            None => ("", name),
        };
        let mut candidate = plain.to_owned();
        let mut n = 2;
        while self.taken.contains(&candidate) {
            candidate = if plain.ends_with(|c: char| c.is_ascii_digit()) {
                format!("{plain}_{n}")
            } else {
                format!("{plain}{n}")
            };
            n += 1;
        }
        self.taken.insert(candidate.clone());
        if candidate == plain { format!("{raw}{candidate}") } else { candidate }
    }
}

/// Text safe inside a `//` comment, every name of the catalog a generated comment names included: as written when it
/// holds no character a comment cannot, and as a Rust string literal otherwise, whose escapes hold none. A comment
/// cannot hold a control character, among them every line break but two, nor U+2028 and U+2029, the others, which
/// would end it, nor a character of Unicode's `Bidi_Control`, which turns the text's direction and which rustc refuses
/// in a comment.
pub(crate) fn comment_text(text: &str) -> String {
    let refused = |c: char| {
        c.is_control()
            || matches!(c, '\u{2028}' | '\u{2029}' | '\u{61c}' | '\u{200e}' | '\u{200f}')
            || ('\u{202a}'..='\u{202e}').contains(&c)
            || ('\u{2066}'..='\u{2069}').contains(&c)
    };
    if text.chars().any(refused) { format!("{text:?}") } else { text.to_owned() }
}

/// Catalog text as a doc comment shows it: a Markdown code span of its [`comment_text`], so rustdoc reads none of a
/// name or a label as a link, an HTML tag or emphasis, as it would `[Shop].[Products]` or `<b>`. The span is fenced by
/// one backtick more than the longest run the text holds, and a text that begins or ends with a backtick or a space is
/// padded with a space on each side, which Markdown strips again.
pub(crate) fn doc_code(text: &str) -> String {
    let safe = comment_text(text);
    let longest = safe.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    if safe.starts_with(['`', ' ']) || safe.ends_with(['`', ' ']) {
        format!("{fence} {safe} {fence}")
    } else {
        format!("{fence}{safe}{fence}")
    }
}

#[cfg(test)]
mod tests {
    use super::{Table, comment_text, const_ident, doc_code, field_ident, parse_name, type_ident, type_of};

    #[test]
    fn names_become_rust_identifiers() {
        assert_eq!(type_of("[Odd Names].[Line items]").unwrap(), "OddNamesLineItems");
        assert_eq!(type_of("[Big]").unwrap(), "Big");
        assert!(type_of("Big").is_err());
        // A name's brackets are read as the catalog writes them, each ] doubled, and never split inside a name.
        let parsed = |name: &str| parse_name(name).unwrap();
        assert_eq!(parsed("[Sales [EU]]].[Orders]"), ("Sales [EU]".to_owned(), "Orders".to_owned()));
        assert_eq!(parsed("[x]].[y]"), (String::new(), "x].[y".to_owned()));
        assert_eq!(type_of("[Sales [EU]]].[Orders]").unwrap(), "SalesEUOrders");
        assert!(type_of("[a].[b].[c]").is_err() && type_of("[a]b").is_err());
        assert_eq!(type_ident("2024 plan", "Unnamed"), "X2024Plan");
        assert_eq!(type_ident("It's refunded", "Unnamed"), "ItsRefunded");
        assert_eq!(type_ident("!!", "Unnamed"), "Unnamed");
        assert_eq!(field_ident("PostalCode"), "postal_code");
        assert_eq!(field_ident("HTTPServer"), "http_server");
        assert_eq!(field_ident("unit price"), "unit_price");
        assert_eq!(field_ident("2nd"), "field_2nd");
        assert_eq!(field_ident("_type"), "r#type");
        assert_eq!(field_ident("self"), "self_");
        assert_eq!(field_ident("-"), "field");
        assert_eq!(const_ident("unit price"), "UNIT_PRICE");
        assert_eq!(const_ident("2nd"), "FIELD_2ND");
        assert_eq!(const_ident("self"), "SELF_");
    }

    #[test]
    fn a_name_already_taken_gets_the_lowest_free_number() {
        let mut table = Table::with(&["meta"]);
        let taken = [table.take("meta"), table.take("id"), table.take("id"), table.take("x2"), table.take("x2")];
        assert_eq!(taken, ["meta2", "id", "id2", "x2", "x2_2"]);
        assert_eq!((table.take("r#type"), table.take("r#type")), ("r#type".to_owned(), "type2".to_owned()));
    }

    #[test]
    fn text_with_a_control_character_is_written_as_a_literal_in_a_comment() {
        assert_eq!(comment_text("It's refunded"), "It's refunded");
        assert_eq!(comment_text("two\nlines"), r#""two\nlines""#);
        // A line break of any kind and a character that turns the text's direction, which rustc refuses in a
        // comment, are written as escapes; other text, a joiner inside an emoji included, stays as it is.
        for c in [
            '\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}', '\u{61c}', '\u{200e}', '\u{200f}',
            '\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}',
        ] {
            let text = format!("a{c}b");
            let written = comment_text(&text);
            assert!(written.starts_with('"') && !written.contains(c), "{text:?}: {written}");
        }
        let plain = "\u{1f469}\u{200d}\u{1f4bb} caf\u{e9}";
        assert_eq!(comment_text(plain), plain);
    }

    #[test]
    fn catalog_text_in_a_doc_comment_is_a_code_span() {
        assert_eq!(doc_code("[Shop].[Products]"), "`[Shop].[Products]`");
        assert_eq!(doc_code("<b>"), "`<b>`");
        assert_eq!(doc_code("a`b"), "``a`b``");
        assert_eq!(doc_code("`x``"), "``` `x`` ```");
        assert_eq!(doc_code(" lead"), "`  lead `");
        assert_eq!(doc_code("two\nlines"), r#"`"two\nlines"`"#);
    }
}
