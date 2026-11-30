// SPDX-License-Identifier: Apache-2.0

//! Where `mql!` lets an interpolation stand, decided when it compiles from the format string alone: it refuses an
//! interpolation inside a string literal, a bracketed name or a comment, and a format string that ends inside one, by
//! MQL's lexical rules (`syntax.md`) through the client's own scanner, and leaves to `StatementBuilder::build`, which
//! reads the whole text, every verdict that depends on what an interpolation stands for.

use mnemic_protocol::{Scanner, Token, TokenKind, is_edit_verb, value_start_pending};

/// How an interpolation is written while the format string is scanned: as a parameter, which a value becomes. A name
/// or a composed statement stands for other text, which may change what a `[` near it opens, so a verdict that hangs
/// on that text is not the format string's to give ([`opens_a_name_whatever_is_interpolated`]).
const PLACEHOLDER: &str = "@p0";

/// What a construct an interpolation stands inside is, as a compile error names it.
fn construct(kind: TokenKind) -> &'static str {
    match kind {
        TokenKind::String => "a string literal",
        TokenKind::Name => "a bracketed name",
        TokenKind::LineComment => "a line comment",
        TokenKind::BlockComment => "a block comment",
        _ => "a token",
    }
}

/// The format string's text with each interpolation written as [`PLACEHOLDER`], and the offsets they start at.
pub(crate) struct Probe {
    text: String,
    holes: Vec<usize>,
}

impl Probe {
    /// An empty format string.
    pub(crate) fn new() -> Self {
        Self { text: String::new(), holes: Vec::new() }
    }

    /// Appends text as written.
    pub(crate) fn text(&mut self, text: &str) {
        self.text.push_str(text);
    }

    /// Appends an interpolation.
    pub(crate) fn hole(&mut self) {
        self.holes.push(self.text.len());
        self.text.push_str(PLACEHOLDER);
    }

    fn overlaps_hole(&self, token: &Token) -> bool {
        self.holes.iter().any(|&h| h < token.end && token.start < h + PLACEHOLDER.len())
    }

    /// Refuses an interpolation where no parameter can stand, inside a string literal, a bracketed name or a comment,
    /// and a format string that ends inside one, where the format string alone decides it.
    pub(crate) fn check(&self) -> Result<(), String> {
        // Each token with the depth of parentheses and arrays open before it, as the scanner counts them.
        let mut scanner = Scanner::new(&self.text);
        let mut tokens = Vec::new();
        loop {
            let depth = scanner.depth();
            let Some(token) = scanner.next() else { break };
            tokens.push((token, depth));
        }
        let decided = |i: usize| {
            let token = &tokens[i].0;
            token.kind != TokenKind::Name || self.opens_a_name_whatever_is_interpolated(&tokens, i)
        };
        for &at in &self.holes {
            let Some(i) = tokens.iter().position(|(t, _)| t.end > at) else { continue };
            let token = &tokens[i].0;
            if (token.start == at && token.kind == TokenKind::Parameter) || !decided(i) {
                continue;
            }
            return Err(format!(
                "mql!: an interpolation inside {}, where no parameter can stand",
                construct(token.kind)
            ));
        }
        if let Some(i) = tokens.len().checked_sub(1).filter(|&i| !tokens[i].0.closed && decided(i)) {
            return Err(format!("mql!: the format string ends inside {}", construct(tokens[i].0.kind)));
        }
        Ok(())
    }

    /// Whether the `[` that opens the name `tokens[i]` opens a name whatever each interpolation stands for. What a `[`
    /// opens is decided by the two tokens before it, the construct it stands in and, after `:`, the start of the text
    /// after it (`syntax.md#square-brackets-names-and-arrays`), and a composed statement may end with a `:`,
    /// `DEFAULT`, an edit verb, a `(` or a comma, or leave an array open. So the format string decides it only when
    /// no interpolation is the token before the `[`, nor the one before that when the token before is an edit verb,
    /// none stands inside the construct holding the `[` before it when the token before is a comma, and none touches
    /// the start of the text after a `[` after `:`.
    fn opens_a_name_whatever_is_interpolated(&self, tokens: &[(Token, usize)], i: usize) -> bool {
        let name = &tokens[i].0;
        let mut before = tokens[..i]
            .iter()
            .map(|(t, _)| t)
            .rev()
            .filter(|t| !matches!(t.kind, TokenKind::LineComment | TokenKind::BlockComment));
        let Some(previous) = before.next() else {
            return true;
        };
        if self.overlaps_hole(previous) {
            return false;
        }
        let cue = &self.text[previous.start..previous.end];
        if previous.kind == TokenKind::Word && before.next().is_some_and(|t| self.overlaps_hole(t)) && is_edit_verb(cue)
        {
            return false;
        }
        if cue == "," {
            // An interpolation inside the construct the comma stands in may leave an array open there, whose comma
            // it then is.
            let depth = tokens[i].1;
            let opened = tokens[..i].iter().rposition(|(_, d)| *d < depth).map_or(0, |o| tokens[o].0.end);
            if self.holes.iter().any(|&h| h >= opened && h < name.start) {
                return false;
            }
        }
        if cue == ":" {
            // Rule 4 reads the start of the text after the `[`, which an interpolation inside it may still change.
            let first = self.holes.iter().copied().find(|&h| h > name.start && h < name.end);
            if first.is_some_and(|h| value_start_pending(&self.text[name.start + 1..h])) {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::Probe;

    /// The format string of these parts, `None` standing for an interpolation, as `mql!` checks it.
    fn check(parts: &[Option<&str>]) -> Result<(), String> {
        let mut probe = Probe::new();
        for part in parts {
            match part {
                Some(text) => probe.text(text),
                None => probe.hole(),
            }
        }
        probe.check()
    }

    #[test]
    fn an_interpolation_the_format_string_puts_inside_a_construct_does_not_compile() {
        for parts in [
            &[Some("WHERE [Name] = '"), None, Some("'")][..],
            &[Some("FROM "), None, Some(" WHERE [Na"), None, Some("me] = 1")][..],
            &[Some("UPDATE "), None, Some(" SET ([Na"), None, Some("me]: 1)")][..],
            &[Some("INSERT INTO "), None, Some(" ([Id]: 1, [Na"), None, Some("me]: 2)")][..],
            &[Some("SET (ALTER [Tags] (APPEND [1], [x"), None, Some("]))")][..],
            &[Some("SET ([Copy]: [\u{00A0}"), None, Some("])")][..],
            &[Some("SET ([Copy]: [Price"), None, Some("])")][..],
            &[Some("-- "), None][..],
            &[Some("-- a line feed, not a carriage return, ends it\u{2028}"), None][..],
            &[Some("/* "), None, Some(" */")][..],
            &[Some("/* a /* nested */ "), None, Some(" */")][..],
            &[Some("WHERE 'open")][..],
            &[Some("FROM "), None, Some(" WHERE [open")][..],
        ] {
            assert!(check(parts).is_err(), "{parts:?}");
        }
        // A carriage return ends a line comment as a line feed does, and a block comment ends where its nesting does.
        for parts in [
            &[Some("FROM [A].[B] -- a comment\rWHERE [N] = "), None][..],
            &[Some("/* a /* nested */ comment */ FROM [A].[B] WHERE [N] = "), None][..],
        ] {
            assert_eq!(check(parts), Ok(()), "{parts:?}");
        }
    }

    #[test]
    fn a_verdict_that_hangs_on_what_is_interpolated_is_left_to_the_builder() {
        // A composed statement may end with an edit verb after `(`, a `:`, `DEFAULT`, `(` before an edit verb, or an
        // array still open after a comma, after which a `[` opens an array; the builder reads the real text.
        for parts in [
            &[Some("UPDATE [A].[B] SET ("), None, Some(" ["), None, Some("])) WHERE [Id] = 1")][..],
            &[Some("SET ([Tags]"), None, Some(" ["), None, Some("])")][..],
            &[Some("SET ([Tags] "), None, Some(" APPEND ["), None, Some("])")][..],
            &[Some("SET ("), None, Some(", ["), None, Some("])")][..],
            &[Some("SET ([F]: [-"), None, Some("])")][..],
            &[Some("SET ([F]: [TR"), None, Some("])")][..],
            &[None, Some("[a "), None][..],
        ] {
            assert_eq!(check(parts), Ok(()), "{parts:?}");
        }
        // Where the format string decides, values stand in arrays and names hide nothing.
        for parts in [
            &[Some("UPDATE [O'Brien].[a]]b] SET ([Tags]: ["), None, Some(", "), None, Some("])")][..],
            &[Some("SET (ALTER [List] (APPEND ["), None, Some("], INSERT ["), None, Some("] AT 0))")][..],
            &[Some("FROM "), None, Some(" WHERE [Name] = "), None, Some(" -- done")][..],
        ] {
            assert_eq!(check(parts), Ok(()), "{parts:?}");
        }
    }
}
