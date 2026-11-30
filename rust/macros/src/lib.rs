// SPDX-License-Identifier: Apache-2.0

//! The macros of the Mnemic client, re-exported by `mnemic`: the `mql!` statement macro, and the
//! `#[derive(FromRow)]` and `#[derive(FromObject)]` that read rows and objects as structs, and polymorphic ones as
//! enums of a struct per subtype. It depends on nothing but
//! the compiler's `proc_macro` crate and `mnemic-protocol`, which depends on nothing, whose scanner reads MQL text for
//! `mql!` as it does for the client's builder.

#![forbid(unsafe_code)]

mod derive;
mod literal;
mod placement;

use std::fmt::Write;

use proc_macro::{Delimiter, Spacing, TokenStream, TokenTree};

/// Writes a statement whose interpolations become parameters, never text.
///
/// ```ignore
/// let stmt = mnemic::mql!("FROM [Shop].[Orders] WHERE [Total] > {minimum} AND [Status] = {}", status);
/// ```
///
/// The format string is MQL. Each `{name}` interpolates the variable `name`, or the argument `name = expr`; each
/// `{}` the next positional argument; `{{` and `}}` are a literal brace. A value interpolates as a parameter `@p1`,
/// `@p2` and on, skipping names the text already uses; a `mnemic::Name` interpolates as its bracketed text, and a
/// statement `mql!` or a builder composed as its text with its values still parameters. The format string is read by
/// MQL's lexical rules, so a value may stand inside an array literal (`[Tags]: [{first}, {second}]`) and a name such
/// as `[O'Brien]` or `[a]]b]` hides nothing after it. An interpolation the format string puts inside a string literal,
/// a bracketed name or a comment, and a format string that ends inside one, are compile errors. Where what a `[` opens
/// hangs on what an interpolation stands for, since a composed statement may end with an edit verb, a `:`, `DEFAULT`
/// or an array it leaves open, the builder reads the whole text and decides; a value it then finds inside a construct,
/// a value touching a name, and a value that cannot be bound are refused when the statement is sent.
#[proc_macro]
pub fn mql(input: TokenStream) -> TokenStream {
    match expand(input) {
        Ok(output) => output,
        Err(message) => format!("::core::compile_error!({message:?})").parse().unwrap_or_default(),
    }
}

/// Reads a row as the struct, through `mnemic::FromRow`: each field from the column of its name, found as MQL compares
/// names, so the columns' order does not matter, and a polymorphic collection's subtype fields among them.
///
/// ```ignore
/// #[derive(mnemic::FromRow)]
/// #[mnemic(rename_all = "PascalCase")]
/// struct Product {
///     sku: String,
///     price: mnemic::Decimal,
///     #[mnemic(rename = "Stock")]
///     in_stock: Option<i32>,
///     #[mnemic(array)]
///     tags: Vec<String>,
/// }
/// ```
///
/// A field reads the column of its own name, or of `#[mnemic(rename = "…")]`, or of its name by the struct's
/// `#[mnemic(rename_all = "…")]` rule (`PascalCase`, `camelCase`, `snake_case`, `lowercase`, `UPPERCASE`,
/// `SCREAMING_SNAKE_CASE`); a column takes the field of exactly its name, or else the field of its name as MQL
/// compares names, and two fields whose columns are one name as MQL compares them do not compile. A row of another
/// shape is refused at the first of these: a column whose field an earlier column took or that no field takes, in the
/// row's order; a field no column fills, in the struct's order; and then, field by field, a value of another type or
/// NULL in a field that is no `Option`. An `ARRAY` field is a `Vec` per dimension marked
/// `#[mnemic(array)]`, or `#[mnemic(array = N)]` for N dimensions, inside an `Option` when it may be NULL; its
/// elements are never NULL, so an element type that is an `Option` does not compile, and a NULL element is refused.
///
/// On an enum, it reads a polymorphic collection's rows, each variant holding the struct of one subtype's rows:
///
/// ```ignore
/// #[derive(mnemic::FromRow)]
/// #[mnemic(discriminator = "_type")]
/// enum Payment {
///     #[mnemic(subtype = "card")]
///     Card(Card),
///     #[mnemic(subtype = "invoice")]
///     Invoice(Invoice),
/// }
/// ```
///
/// The row's discriminator, the column of exactly the name `discriminator` gives or else the first of that name as MQL
/// compares names, is read before any other name, and the row is read as the struct of the variant whose `subtype`
/// it names by the same comparison; a row whose discriminator is missing, is no `STRING` or names no variant's subtype
/// is refused. An enum without its discriminator, a variant without its subtype or holding other than one type, and
/// two variants whose subtypes are one name as MQL compares names do not compile.
#[proc_macro_derive(FromRow, attributes(mnemic))]
pub fn derive_from_row(input: TokenStream) -> TokenStream {
    derive::derive(input, derive::Target::Row)
}

/// Reads an `OBJECT` value as the struct, through `mnemic::FromObject` and `mnemic::FromValue`, by the rules of
/// `#[derive(FromRow)]` over the object's fields; on an enum, a polymorphic field's values as the variant their
/// discriminator names, by the rules of `#[derive(FromRow)]` on an enum.
#[proc_macro_derive(FromObject, attributes(mnemic))]
pub fn derive_from_object(input: TokenStream) -> TokenStream {
    derive::derive(input, derive::Target::Object)
}

/// One part of the format string.
enum Piece {
    Text(String),
    Positional,
    Named(String),
}

fn expand(input: TokenStream) -> Result<TokenStream, String> {
    let mut tokens = input.into_iter();
    let literal = match tokens.next() {
        Some(TokenTree::Literal(literal)) => literal.to_string(),
        Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::None => group.stream().to_string(),
        _ => return Err("mql! takes a string literal of MQL first".into()),
    };
    let format = literal::string_value(&literal).ok_or("mql! takes a string literal of MQL first")?;
    let mut positional = Vec::new();
    let mut named: Vec<(String, String)> = Vec::new();
    for argument in split_arguments(tokens.collect())? {
        match argument {
            Argument::Positional(expr) => {
                if !named.is_empty() {
                    return Err("mql!: a positional argument follows a named one".into());
                }
                positional.push(expr);
            }
            Argument::Named(name, expr) => named.push((name, expr)),
        }
    }
    let pieces = parse_format(&format)?;
    check_placement(&pieces)?;
    let mut code = String::from("{ let mut __mnemic_statement = ::mnemic::StatementBuilder::new(); ");
    let mut next = 0;
    let mut used_named = vec![false; named.len()];
    for piece in &pieces {
        let expr = match piece {
            Piece::Text(text) => {
                let _ = write!(code, "__mnemic_statement.text({text:?}); ");
                continue;
            }
            Piece::Positional => {
                let Some(expr) = positional.get(next) else {
                    return Err(format!(
                        "mql!: the format string has more {{}} than the {} positional arguments",
                        positional.len()
                    ));
                };
                next += 1;
                expr.clone()
            }
            Piece::Named(name) => match named.iter().position(|(n, _)| n == name) {
                Some(at) => {
                    used_named[at] = true;
                    named[at].1.clone()
                }
                None => name.clone(),
            },
        };
        let _ = write!(code, "__mnemic_statement.interpolate(&({expr})); ");
    }
    if next < positional.len() {
        return Err(format!("mql!: {} positional arguments are never interpolated", positional.len() - next));
    }
    if let Some(at) = used_named.iter().position(|used| !used) {
        return Err(format!("mql!: the argument {} is never interpolated", named[at].0));
    }
    code.push_str("__mnemic_statement.finish() }");
    code.parse().map_err(|e| format!("mql!: {e}"))
}

enum Argument {
    Positional(String),
    Named(String, String),
}

/// Splits the tokens after the format string at its top-level commas.
fn split_arguments(tokens: Vec<TokenTree>) -> Result<Vec<Argument>, String> {
    let mut iter = tokens.into_iter();
    match iter.next() {
        None => return Ok(Vec::new()),
        Some(TokenTree::Punct(p)) if p.as_char() == ',' => {}
        Some(_) => return Err("mql!: the format string is followed by something other than a comma".into()),
    }
    let mut groups: Vec<Vec<TokenTree>> = Vec::new();
    let mut current = Vec::new();
    for token in iter {
        if let TokenTree::Punct(p) = &token
            && p.as_char() == ','
        {
            groups.push(std::mem::take(&mut current));
            continue;
        }
        current.push(token);
    }
    if !current.is_empty() {
        groups.push(current);
    }
    groups
        .into_iter()
        .map(|group| {
            if group.is_empty() {
                return Err("mql!: an argument is empty".to_owned());
            }
            if let [TokenTree::Ident(name), TokenTree::Punct(eq), rest @ ..] = group.as_slice()
                && eq.as_char() == '='
                && eq.spacing() == Spacing::Alone
                && !rest.is_empty()
            {
                let expr: TokenStream = rest.iter().cloned().collect();
                return Ok(Argument::Named(name.to_string(), expr.to_string()));
            }
            let expr: TokenStream = group.into_iter().collect();
            Ok(Argument::Positional(expr.to_string()))
        })
        .collect()
}

/// The format string's text and placeholders.
fn parse_format(format: &str) -> Result<Vec<Piece>, String> {
    let mut pieces = Vec::new();
    let mut text = String::new();
    let mut chars = format.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                text.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                text.push('}');
            }
            '{' => {
                let name: String = chars.by_ref().take_while(|c| *c != '}').collect();
                let name = name.trim().to_owned();
                if !name.is_empty() && !is_identifier(&name) {
                    return Err(format!(
                        "mql!: {{{name}}} is no placeholder; write {{}} or {{name}}, and {{{{ for a brace"
                    ));
                }
                if !text.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut text)));
                }
                pieces.push(if name.is_empty() { Piece::Positional } else { Piece::Named(name) });
            }
            '}' => return Err("mql!: a lone } in the format string; write }} for a brace".into()),
            other => text.push(other),
        }
    }
    if !text.is_empty() {
        pieces.push(Piece::Text(text));
    }
    Ok(pieces)
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c == '_' || c.is_alphabetic()) && chars.all(|c| c == '_' || c.is_alphanumeric())
}

/// Refuses an interpolation where the format string puts it inside a string literal, a bracketed name or a comment,
/// and a format string that ends inside one ([`placement`]).
fn check_placement(pieces: &[Piece]) -> Result<(), String> {
    let mut probe = placement::Probe::new();
    for piece in pieces {
        match piece {
            Piece::Text(text) => probe.text(text),
            Piece::Positional | Piece::Named(_) => probe.hole(),
        }
    }
    probe.check()
}
