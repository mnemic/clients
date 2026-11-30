// SPDX-License-Identifier: Apache-2.0

//! MQL text as its lexer reads it, for a client that writes names into statements or scans a template without
//! parsing it (`syntax.md`): a bracketed name is `[`, the name with each `]` doubled, and `]`; and a [`Scanner`] tells
//! strings, comments, names, element markers, array literals and parameters apart, deciding what each `[` opens by
//! the five rules of "Square brackets: names and arrays". The kit's `names.json` holds both.

use std::fmt;

use crate::text::is_blank;

/// Why a name cannot be written in brackets, or why text is not one bracketed name, by the rules `names.json`
/// names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NameRule {
    /// The empty name, which is no name: `[]` is an element marker or an empty array.
    Empty,
    /// A name of white space alone, the Unicode `White_Space` property's (`framing.md#white-space`).
    WhiteSpace,
    /// A name holding NUL, which no statement text holds.
    Nul,
    /// Text that ends before a `]` that no other `]` follows.
    Unclosed,
    /// Text that goes on after the `]` that closes its name.
    Trailing,
}

impl NameRule {
    /// The rule as the kit names it: `empty`, `white-space`, `nul`, `unclosed` or `trailing`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::WhiteSpace => "white-space",
            Self::Nul => "nul",
            Self::Unclosed => "unclosed",
            Self::Trailing => "trailing",
        }
    }
}

impl fmt::Display for NameRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "the name is empty, and [] is an element marker or an empty array",
            Self::WhiteSpace => "the name is white space alone, which MQL reads as no name",
            Self::Nul => "the name holds NUL, which no statement text holds",
            Self::Unclosed => "the text ends before the ] that closes the name",
            Self::Trailing => "text follows the ] that closes the name",
        })
    }
}

/// Whether MQL can hold `name` in brackets: it is not empty, not white space alone and holds no NUL. A Rust string is
/// always well-formed, so the rule against a lone surrogate holds of every one.
fn check_name(name: &str) -> Result<(), NameRule> {
    if name.is_empty() {
        Err(NameRule::Empty)
    } else if is_blank(name) {
        Err(NameRule::WhiteSpace)
    } else if name.contains('\0') {
        Err(NameRule::Nul)
    } else {
        Ok(())
    }
}

/// The name as MQL text: `[`, the name with each `]` doubled, and `]`, so `O'Brien` is `[O'Brien]`, `a]b` is
/// `[a]]b]` and `]` is `[]]]`. Every name MQL reads as a name is written so; an empty one, one of white space alone
/// and one holding NUL are refused, by the rule each breaks.
pub fn write_name(name: &str) -> Result<String, NameRule> {
    check_name(name)?;
    let mut out = String::with_capacity(name.len() + 2);
    out.push('[');
    for (i, part) in name.split(']').enumerate() {
        if i > 0 {
            out.push_str("]]");
        }
        out.push_str(part);
    }
    out.push(']');
    Ok(out)
}

/// Where the name whose body starts at `from`, just after its `[`, ends: the offset of the `]` that closes it, the
/// first `]` no other `]` follows, two in a row standing for one `]` of the name; `None` when the text ends first.
fn name_close(text: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while let Some(at) = text[i..].iter().position(|b| *b == b']') {
        let close = i + at;
        if text.get(close + 1) == Some(&b']') {
            i = close + 2;
        } else {
            return Some(close);
        }
    }
    None
}

/// The name the bracketed text that starts at `at` spells, and the offset just past its closing `]`, refusing a name
/// that is not closed, empty, white space alone or holds NUL.
fn read_name_at(text: &str, at: usize) -> Result<(String, usize), NameRule> {
    let bytes = text.as_bytes();
    if bytes.get(at) != Some(&b'[') {
        return Err(NameRule::Unclosed);
    }
    let body_end = name_close(bytes, at + 1);
    let nul = text[at + 1..body_end.unwrap_or(text.len())].contains('\0');
    let Some(close) = body_end else {
        return Err(if nul { NameRule::Nul } else { NameRule::Unclosed });
    };
    let name = text[at + 1..close].replace("]]", "]");
    check_name(&name)?;
    Ok((name, close + 1))
}

/// The name that `text`, exactly one bracketed name, spells: `[a]]b]` is `a]b`. Text that does not close its name,
/// goes on after it, or names an empty name, white space alone or NUL is refused, by the rule it breaks.
pub fn read_name(text: &str) -> Result<String, NameRule> {
    let (name, end) = read_name_at(text, 0)?;
    if end == text.len() { Ok(name) } else { Err(NameRule::Trailing) }
}

/// The names of `text`, bracketed names joined by `.` such as the catalog key `[Ns].[Name]` of a collection, in
/// order; `None` where any part is no bracketed name or anything else follows one. A `].[` inside a name never splits
/// it: `[x]].[y]` is the one name `x].[y`.
#[must_use]
pub fn read_names(text: &str) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let mut at = 0;
    loop {
        let (name, end) = read_name_at(text, at).ok()?;
        names.push(name);
        if end == text.len() {
            return Some(names);
        }
        if text.as_bytes()[end] != b'.' {
            return None;
        }
        at = end + 1;
    }
}

/// What a token of MQL text is (`Scanner`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// A keyword or an identifier: an ASCII letter or `_`, then ASCII letters, digits and `_`.
    Word,
    /// ASCII digits, with a fraction where a `.` and a digit follow them.
    Number,
    /// A string literal, each doubled `'` one `'` of it.
    String,
    /// A bracketed name.
    Name,
    /// The element marker `[]` of a field path.
    ElementMarker,
    /// The `[` that opens an array literal.
    ArrayOpen,
    /// The `]` that closes an array literal.
    ArrayClose,
    /// A parameter, `@` and ASCII letters, digits and `_`.
    Parameter,
    /// Any other character, or `<=`, `>=`, `!=`, `<>` or `||`; a `]` where no array is open among them.
    Symbol,
    /// A line comment, up to its line break.
    LineComment,
    /// A block comment, which nests.
    BlockComment,
}

/// One token or comment of MQL text: its kind, its byte offsets, and whether it closed before the text ended, which
/// only a string, a name or a block comment fails to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Token {
    /// What it is.
    pub kind: TokenKind,
    /// The byte offset it starts at.
    pub start: usize,
    /// The byte offset just past it.
    pub end: usize,
    /// Whether it closed: false for a string literal, a bracketed name or a block comment the text ends inside.
    pub closed: bool,
}

/// What a token tells the bracket rules about a `[` after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cue {
    Other,
    LeftParen,
    RightParen,
    Comma,
    Colon,
    DefaultOrVector,
    EditVerb,
    ArrayOpen,
    ArrayClose,
}

/// Reads MQL text into its tokens and comments by the lexer's rules for where each one ends, past the white space
/// MQL skips between tokens (U+0020 and U+0009 to U+000D, no other). At a `[` outside a string, a comment and a name
/// the first of the syntax page's rules that holds decides what it opens, from the two tokens before it, comments
/// and white space being none, and the innermost open construct, a `(` or an array:
///
/// 1. the innermost construct is an array and the token before is its `[` or one of its commas: an array;
/// 2. the token before is `DEFAULT` or `VECTOR`: an array;
/// 3. the token before is `APPEND`, `INSERT` or `REPLACE` and the one before it `(` or a comma: an array;
/// 4. the token before is `:`: an array where the text after the `[` begins as a value does, otherwise a name;
/// 5. anywhere else, `[]` that no other `]` follows is an element marker, and every other `[` opens a name.
///
/// A `]` closes the innermost construct where that is an array and a `)` where that is a `(`. The scanner never
/// refuses: a string, name or block comment the text ends inside runs to its end and is not closed, and a character
/// the lexer refuses is a symbol of its own, so the caller decides what text it accepts.
#[derive(Clone, Debug)]
pub struct Scanner<'a> {
    text: &'a str,
    at: usize,
    before: Cue,
    before_that: Cue,
    open: Vec<bool>,
}

/// Whether a byte is white space MQL skips between tokens.
fn is_mql_space(b: u8) -> bool {
    b == b' ' || (b'\t'..=b'\r').contains(&b)
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The words a value may begin with, which make a `[` after a `:` an array.
const VALUE_WORDS: [&str; 8] = ["TRUE", "FALSE", "NULL", "DEFAULT", "NOW", "PIN", "VECTOR", "SUBTYPE"];

/// Whether the text from `from`, just after a `[`, begins as a value does, past the white space MQL skips: a `]`,
/// `[`, `(`, `'` or `@`, an ASCII digit, a `-` before a digit or another `-`, `/*`, or one of [`VALUE_WORDS`] in any
/// case with no ASCII letter, digit or `_` after it.
fn begins_like_value(text: &[u8], from: usize) -> bool {
    let mut i = from;
    while i < text.len() && is_mql_space(text[i]) {
        i += 1;
    }
    let Some(&first) = text.get(i) else {
        return false;
    };
    let second = text.get(i + 1).copied();
    match first {
        b']' | b'[' | b'(' | b'\'' | b'@' => true,
        b'-' => second.is_some_and(|c| c.is_ascii_digit() || c == b'-'),
        b'/' => second == Some(b'*'),
        c if c.is_ascii_digit() => true,
        c if c.is_ascii_alphabetic() => {
            let end = text[i..].iter().position(|b| !is_word_byte(*b)).map_or(text.len(), |n| i + n);
            let word = &text[i..end];
            VALUE_WORDS.iter().any(|w| w.as_bytes().eq_ignore_ascii_case(word))
        }
        _ => false,
    }
}

/// Whether `word`, in any case, is one of the edit verbs `APPEND`, `INSERT` and `REPLACE`, after which, when they
/// follow a `(` or a comma, a `[` opens an array: the values of an array edit (rule 3).
#[must_use]
pub fn is_edit_verb(word: &str) -> bool {
    ["APPEND", "INSERT", "REPLACE"].iter().any(|v| word.eq_ignore_ascii_case(v))
}

/// Whether the text after a `[` after `:` that begins with `start` and goes on with text not known yet may begin as a
/// value does or not by what that text holds (rule 4): `start`, past the white space MQL skips, is empty, a `-` or a
/// `/`, whose next character decides, or a value word or the start of one, in any case, which the characters after it
/// decide. Any other start has decided already.
#[must_use]
pub fn value_start_pending(start: &str) -> bool {
    let start = start.trim_start_matches(|c: char| u8::try_from(c).is_ok_and(is_mql_space));
    match start {
        "" | "-" | "/" => true,
        word => {
            word.bytes().all(|b| b.is_ascii_alphabetic())
                && VALUE_WORDS.iter().any(|w| w.len() >= word.len() && w[..word.len()].eq_ignore_ascii_case(word))
        }
    }
}

/// The word statement text begins with, as written (`conventions.md#a-statements-first-word`): its first token past
/// the white space MQL skips, U+0020 and U+0009 to U+000D alone, and past comments, a `--` comment ending at a line
/// feed or a carriage return and block comments nesting; `None` when that token is no word or there is none. Any other
/// character, any other white space such as U+0085, U+00A0, U+2028 or U+3000 included, is a token of its own, so text
/// that begins with one begins with no word. A word begins with an ASCII letter or `_` and runs on through ASCII
/// letters, digits and `_`, so `SUBSCRIBE1` and `SUBSCRIBED` are words of their own, never `SUBSCRIBE`.
#[must_use]
pub fn leading_word(text: &str) -> Option<&str> {
    for token in Scanner::new(text) {
        match token.kind {
            TokenKind::LineComment | TokenKind::BlockComment => {}
            TokenKind::Word => return Some(&text[token.start..token.end]),
            _ => return None,
        }
    }
    None
}

impl<'a> Scanner<'a> {
    /// A scanner at the start of statement text.
    #[must_use]
    pub fn new(text: &'a str) -> Self {
        Self { text, at: 0, before: Cue::Other, before_that: Cue::Other, open: Vec::new() }
    }

    /// How many parentheses and arrays the tokens read so far left open.
    #[must_use]
    pub fn depth(&self) -> usize {
        self.open.len()
    }

    fn array_innermost(&self) -> bool {
        self.open.last() == Some(&true)
    }

    /// What the `[` at `at` opens.
    fn classify(&self, at: usize) -> TokenKind {
        let text = self.text.as_bytes();
        if self.array_innermost() && matches!(self.before, Cue::ArrayOpen | Cue::Comma) {
            return TokenKind::ArrayOpen;
        }
        if self.before == Cue::DefaultOrVector
            || (self.before == Cue::EditVerb && matches!(self.before_that, Cue::LeftParen | Cue::Comma))
        {
            return TokenKind::ArrayOpen;
        }
        if self.before == Cue::Colon {
            return if begins_like_value(text, at + 1) { TokenKind::ArrayOpen } else { TokenKind::Name };
        }
        if text.get(at + 1) == Some(&b']') && text.get(at + 2) != Some(&b']') {
            TokenKind::ElementMarker
        } else {
            TokenKind::Name
        }
    }

    fn observe(&mut self, cue: Cue) {
        match cue {
            Cue::LeftParen => self.open.push(false),
            Cue::ArrayOpen => self.open.push(true),
            Cue::RightParen if self.open.last() == Some(&false) => {
                self.open.pop();
            }
            Cue::ArrayClose => {
                self.open.pop();
            }
            _ => {}
        }
        self.before_that = self.before;
        self.before = cue;
    }
}

fn word_cue(word: &str) -> Cue {
    if word.eq_ignore_ascii_case("DEFAULT") || word.eq_ignore_ascii_case("VECTOR") {
        Cue::DefaultOrVector
    } else if is_edit_verb(word) {
        Cue::EditVerb
    } else {
        Cue::Other
    }
}

/// The end of the string literal whose `'` is at `at`, and whether it closed.
fn string_end(text: &[u8], at: usize) -> (usize, bool) {
    let mut i = at + 1;
    while let Some(n) = text[i..].iter().position(|b| *b == b'\'') {
        i += n + 1;
        if text.get(i) == Some(&b'\'') {
            i += 1;
        } else {
            return (i, true);
        }
    }
    (text.len(), false)
}

/// The end of the block comment whose `/*` is at `at`, and whether it closed.
fn block_comment_end(text: &[u8], at: usize) -> (usize, bool) {
    let mut depth = 0usize;
    let mut i = at;
    while i < text.len() {
        if text[i..].starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else if text[i..].starts_with(b"*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return (i, true);
            }
        } else {
            i += 1;
        }
    }
    (text.len(), false)
}

impl Iterator for Scanner<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        let text = self.text.as_bytes();
        let mut i = self.at;
        while i < text.len() && is_mql_space(text[i]) {
            i += 1;
        }
        if i >= text.len() {
            self.at = i;
            return None;
        }
        let start = i;
        let c = text[i];
        let next = text.get(i + 1).copied();
        let mut closed = true;
        let mut cue = Cue::Other;
        let kind = match c {
            b'-' if next == Some(b'-') => {
                i = text[i..].iter().position(|b| *b == b'\n' || *b == b'\r').map_or(text.len(), |n| i + n);
                TokenKind::LineComment
            }
            b'/' if next == Some(b'*') => {
                (i, closed) = block_comment_end(text, i);
                TokenKind::BlockComment
            }
            b'\'' => {
                (i, closed) = string_end(text, i);
                TokenKind::String
            }
            b'[' => match self.classify(i) {
                TokenKind::ArrayOpen => {
                    i += 1;
                    cue = Cue::ArrayOpen;
                    TokenKind::ArrayOpen
                }
                TokenKind::ElementMarker => {
                    i += 2;
                    TokenKind::ElementMarker
                }
                _ => {
                    let close = name_close(text, i + 1);
                    closed = close.is_some();
                    i = close.map_or(text.len(), |close| close + 1);
                    TokenKind::Name
                }
            },
            b']' if self.array_innermost() => {
                i += 1;
                cue = Cue::ArrayClose;
                TokenKind::ArrayClose
            }
            b'@' if next.is_some_and(is_word_byte) => {
                i = text[i + 1..].iter().position(|b| !is_word_byte(*b)).map_or(text.len(), |n| i + 1 + n);
                TokenKind::Parameter
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                i = text[i..].iter().position(|b| !is_word_byte(*b)).map_or(text.len(), |n| i + n);
                cue = word_cue(&self.text[start..i]);
                TokenKind::Word
            }
            c if c.is_ascii_digit() => {
                i = text[i..].iter().position(|b| !b.is_ascii_digit()).map_or(text.len(), |n| i + n);
                if text.get(i) == Some(&b'.') && text.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    i = text[i + 1..].iter().position(|b| !b.is_ascii_digit()).map_or(text.len(), |n| i + 1 + n);
                }
                TokenKind::Number
            }
            _ => {
                let two =
                    matches!((c, next), (b'<' | b'>' | b'!', Some(b'=')) | (b'<', Some(b'>')) | (b'|', Some(b'|')));
                if two {
                    i += 2;
                } else {
                    i += self.text[i..].chars().next().map_or(1, char::len_utf8);
                    cue = match c {
                        b'(' => Cue::LeftParen,
                        b')' => Cue::RightParen,
                        b',' => Cue::Comma,
                        b':' => Cue::Colon,
                        _ => Cue::Other,
                    };
                }
                TokenKind::Symbol
            }
        };
        if !matches!(kind, TokenKind::LineComment | TokenKind::BlockComment) {
            self.observe(cue);
        }
        self.at = i;
        Some(Token { kind, start, end: i, closed })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        NameRule, Scanner, TokenKind, is_edit_verb, leading_word, read_name, read_names, value_start_pending,
        write_name,
    };

    fn kinds(text: &str) -> Vec<(TokenKind, &str)> {
        Scanner::new(text).map(|t| (t.kind, &text[t.start..t.end])).collect()
    }

    #[test]
    fn a_name_is_written_with_each_closing_bracket_doubled_and_read_back() {
        for name in ["Price", "O'Brien", "a]b", "]", "]]", "[", "[x]", "x].[y", "  lead", "\u{200B}", "é]"] {
            let written = write_name(name).unwrap();
            assert_eq!(read_name(&written).unwrap(), name, "{written}");
        }
        assert_eq!(write_name("\u{00A0}\u{2029}"), Err(NameRule::WhiteSpace));
        assert_eq!(read_name("[]"), Err(NameRule::Empty));
        assert_eq!(read_name("[a\0b"), Err(NameRule::Nul));
        assert_eq!(read_name(""), Err(NameRule::Unclosed));
    }

    #[test]
    fn qualified_names_split_only_where_a_name_closes() {
        assert_eq!(read_names("[Sales [EU]]].[Orders]").unwrap(), ["Sales [EU]", "Orders"]);
        assert_eq!(read_names("[x]].[y]").unwrap(), ["x].[y"]);
        assert_eq!(read_names("[a].[b].[c]").unwrap(), ["a", "b", "c"]);
        for bad in ["[a].", "[a]b", "a.[b]", "[a].[]", "[a]].[b"] {
            assert_eq!(read_names(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_scanner_reads_strings_comments_and_parameters_as_the_lexer_does() {
        let text = "WHERE [a]] '@x' -- @y\n /* /* @z */ */ @p_1 >= 1.5e";
        assert_eq!(
            kinds(text),
            [(TokenKind::Word, "WHERE"), (TokenKind::Name, "[a]] '@x' -- @y\n /* /* @z */ */ @p_1 >= 1.5e"),]
        );
        let text = "WHERE [a] = '@x''s' -- @y\n /* /* @z */ */ @p_1 >= 1.5e";
        let tokens = kinds(text);
        assert_eq!(tokens[3], (TokenKind::String, "'@x''s'"));
        assert_eq!(tokens[4], (TokenKind::LineComment, "-- @y"));
        assert_eq!(tokens[5], (TokenKind::BlockComment, "/* /* @z */ */"));
        assert_eq!(tokens[6], (TokenKind::Parameter, "@p_1"));
        assert_eq!(tokens[7], (TokenKind::Symbol, ">="));
        assert_eq!(tokens[8], (TokenKind::Number, "1.5"));
        let open = Scanner::new("'it").next().unwrap();
        assert!(!open.closed);
        // A line comment ends at a carriage return as at a line feed.
        let tokens = kinds("-- a\rFROM -- b\nx");
        assert_eq!(tokens[..2], [(TokenKind::LineComment, "-- a"), (TokenKind::Word, "FROM")]);
        assert_eq!(tokens[2..], [(TokenKind::LineComment, "-- b"), (TokenKind::Word, "x")]);
    }

    #[test]
    fn a_statement_begins_with_its_first_word_past_comments_and_white_space() {
        for (text, word) in [
            ("FROM [A].[B]", Some("FROM")),
            ("subscribe TO [A].[B]", Some("subscribe")),
            (" \t\r\n\u{b}\u{c}SUBSCRIBE TO [A].[B]", Some("SUBSCRIBE")),
            ("-- a\rBEGIN -- b\nCOMMIT", Some("BEGIN")),
            ("/* a /* nested */ comment */ Update [A].[B]", Some("Update")),
            ("/* /* */ SUBSCRIBE */ FROM [A].[B]", Some("FROM")),
            ("SUBSCRIBE1 TO [A].[B]", Some("SUBSCRIBE1")),
            ("SUBSCRIBED TO [A].[B]", Some("SUBSCRIBED")),
            ("_x1 y", Some("_x1")),
            ("-- SUBSCRIBE\n", None),
            ("/* never closed SUBSCRIBE", None),
            ("[SUBSCRIBE] TO", None),
            ("'SUBSCRIBE'", None),
            ("@SUBSCRIBE", None),
            ("(FROM [A].[B])", None),
            ("1 FROM", None),
            ("\u{200b}FROM", None),
            // Only MQL's six white space characters come before a word: any other white space is a token of its own.
            ("\u{85}SUBSCRIBE TO [A].[B]", None),
            ("\u{a0}SUBSCRIBE TO [A].[B]", None),
            (" \u{2028}FROM [A].[B]", None),
            ("/* a comment */\u{3000}FROM [A].[B]", None),
            ("\u{1c}FROM", None),
            ("\u{feff}FROM", None),
            // A line comment ends only at a line feed or a carriage return.
            ("-- a comment\u{2028}FROM [A].[B]", None),
            ("-- a comment\u{85}FROM [A].[B]", None),
            ("", None),
        ] {
            assert_eq!(leading_word(text), word, "{text:?}");
        }
    }

    #[test]
    fn a_start_that_has_not_decided_whether_it_begins_as_a_value_is_pending() {
        for pending in ["", " \t\r\n", "-", "/", "t", "TR", "true", "Nul", "subtyp", "VECTOR", " pin"] {
            assert!(value_start_pending(pending), "{pending:?}");
        }
        for decided in ["1", "'", "@", "(", "- ", "-1", "/*", "Price", "TRUEX", "tru_", "\u{a0}", "x1"] {
            assert!(!value_start_pending(decided), "{decided:?}");
        }
        assert!(is_edit_verb("append") && is_edit_verb("INSERT") && is_edit_verb("Replace") && !is_edit_verb("ALTER"));
    }

    #[test]
    fn a_bracket_after_a_colon_opens_what_the_text_after_it_begins() {
        for (value, kind) in [
            ("[ 1]", TokenKind::ArrayOpen),
            ("[\t\r\n-2]", TokenKind::ArrayOpen),
            ("[--c\n]", TokenKind::ArrayOpen),
            ("[-x]", TokenKind::Name),
            ("[true]", TokenKind::ArrayOpen),
            ("[Trueish]", TokenKind::Name),
            ("[pin(1, 2)]", TokenKind::ArrayOpen),
            ("[_x]", TokenKind::Name),
            ("[\u{00A0}'b']", TokenKind::Name),
            ("[", TokenKind::Name),
        ] {
            let text = format!("[F]: {value}");
            let third = Scanner::new(&text).nth(2).unwrap();
            assert_eq!(third.kind, kind, "{text}");
        }
    }
}
