// SPDX-License-Identifier: Apache-2.0

//! `#[derive(FromRow)]` and `#[derive(FromObject)]`: a struct with named fields that reads a row, or an object, by
//! its columns' names, refusing one of another shape, or an enum of a variant per subtype that reads a polymorphic
//! row, or object, as the variant its discriminator names. Read with the compiler's `proc_macro` alone.

use std::fmt::Write as _;

use proc_macro::{Delimiter, Spacing, TokenStream, TokenTree};

/// What a derive reads: from a row, or from an object.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Row,
    Object,
}

/// One field of the struct.
struct Field {
    ident: String,
    column: String,
    ty: Vec<TokenTree>,
    array: usize,
}

pub(crate) fn derive(input: TokenStream, target: Target) -> TokenStream {
    match expand(input, target) {
        Ok(output) => output,
        Err(message) => format!("::core::compile_error!({message:?});").parse().unwrap_or_default(),
    }
}

fn expand(input: TokenStream, target: Target) -> Result<TokenStream, String> {
    let trait_name = if target == Target::Row { "FromRow" } else { "FromObject" };
    let tokens: Vec<TokenTree> = input.into_iter().collect();
    let mut i = 0;
    let mut arguments = Vec::new();
    while let Some((attribute, next)) = attribute_at(&tokens, i) {
        arguments.extend(mnemic_arguments(&attribute)?);
        i = next;
    }
    i = skip_visibility(&tokens, i);
    let kind = match tokens.get(i) {
        Some(TokenTree::Ident(ident)) if ident.to_string() == "struct" || ident.to_string() == "enum" => {
            ident.to_string()
        }
        _ => return Err(takes(trait_name)),
    };
    let Some(TokenTree::Ident(name)) = tokens.get(i + 1) else {
        return Err(takes(trait_name));
    };
    let name = name.to_string();
    let body = match tokens.get(i + 2) {
        Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Brace => group.stream(),
        Some(TokenTree::Punct(p)) if p.as_char() == '<' => {
            return Err(format!("derive({trait_name}) takes no generic {kind}"));
        }
        _ => return Err(takes(trait_name)),
    };
    let output = if kind == "enum" {
        let mut discriminator = None;
        for (key, value) in arguments {
            match (key.as_str(), value) {
                ("discriminator", Some(field)) => discriminator = Some(field),
                (other, _) => return Err(format!("derive({trait_name}): the enum takes no #[mnemic({other})]")),
            }
        }
        let discriminator = discriminator.ok_or_else(|| {
            format!("derive({trait_name}): the enum names its discriminator with #[mnemic(discriminator = \"…\")]")
        })?;
        expand_enum(&name, body, &discriminator, target, trait_name)?
    } else {
        let mut rename_all = None;
        for (key, value) in arguments {
            match (key.as_str(), value) {
                ("rename_all", Some(rule)) => rename_all = Some(rule),
                (other, _) => return Err(format!("derive({trait_name}): the struct takes no #[mnemic({other})]")),
            }
        }
        expand_struct(&name, body, rename_all.as_deref(), target, trait_name)?
    };
    output.parse().map_err(|e| format!("derive({trait_name}): {e:?}"))
}

/// What a derive takes.
fn takes(trait_name: &str) -> String {
    format!("derive({trait_name}) takes a struct with named fields, or an enum of a variant per subtype")
}

/// A struct's implementation: every name matched before any value is read, then each field's value.
fn expand_struct(
    name: &str,
    body: TokenStream,
    rename_all: Option<&str>,
    target: Target,
    trait_name: &str,
) -> Result<String, String> {
    let fields = fields(body, rename_all, trait_name)?;
    one_column_each(fields.iter().map(|f| (f.ident.as_str(), f.column.as_str())))
        .map_err(|e| format!("derive({trait_name}): {e}"))?;
    let mut takes = String::new();
    let mut columns = String::new();
    for (index, field) in fields.iter().enumerate() {
        takes.push_str(&take(field, index)?);
        let _ = write!(columns, "{:?}, ", field.column);
    }
    let owner = format!("{name:?}");
    // Every name is matched before any value is read; a struct without fields reads no value.
    let bind = if fields.is_empty() { "" } else { "let fields = " };
    Ok(match target {
        Target::Row => format!(
            "#[automatically_derived] impl ::mnemic::__derive::FromRow for {name} {{ \
             fn from_row(row: &::mnemic::__derive::Row) -> ::mnemic::__derive::Result<Self> {{ \
             {bind}::mnemic::__derive::Fields::row(row, {owner}, &[{columns}])?; \
             ::core::result::Result::Ok(Self {{ {takes} }}) }} }}"
        ),
        Target::Object => format!(
            "#[automatically_derived] impl ::mnemic::__derive::FromObject for {name} {{ \
             fn from_object(object: &::mnemic::__derive::Object) -> ::mnemic::__derive::Result<Self> {{ \
             {bind}::mnemic::__derive::Fields::object(object, {owner}, &[{columns}])?; \
             ::core::result::Result::Ok(Self {{ {takes} }}) }} }} {}",
            from_value(name)
        ),
    })
}

/// An enum's implementation: the discriminator read before any other name, the variant whose subtype it names
/// chosen as MQL compares names, and the row or object read as that variant's struct; a discriminator that is
/// missing, is no `STRING` or names no variant's subtype is refused (`conventions.md#decoding-rows-into-models`).
fn expand_enum(
    name: &str,
    body: TokenStream,
    discriminator: &str,
    target: Target,
    trait_name: &str,
) -> Result<String, String> {
    let variants = variants(body, trait_name)?;
    if variants.is_empty() {
        return Err(takes(trait_name));
    }
    one_subtype_each(variants.iter().map(|(variant, subtype)| (variant.as_str(), subtype.as_str())))
        .map_err(|e| format!("derive({trait_name}): {e}"))?;
    let (source, source_type) = match target {
        Target::Row => ("row", "Row"),
        Target::Object => ("object", "Object"),
    };
    let owner = format!("{name:?}");
    let mut arms = String::new();
    for (variant, subtype) in &variants {
        let _ = write!(
            arms,
            "if ::mnemic::__derive::is_subtype(&subtype, {subtype:?}) {{ \
             return ::mnemic::__derive::{source}({source}).map(Self::{variant}); }} "
        );
    }
    let decode = format!(
        "fn from_{source}({source}: &::mnemic::__derive::{source_type}) -> ::mnemic::__derive::Result<Self> {{ \
         let subtype = ::mnemic::__derive::{source}_discriminator({source}, {discriminator:?}, {owner})?; {arms}\
         ::core::result::Result::Err(::mnemic::__derive::unknown_subtype({owner}, &subtype)) }}"
    );
    Ok(match target {
        Target::Row => format!("#[automatically_derived] impl ::mnemic::__derive::FromRow for {name} {{ {decode} }}"),
        Target::Object => format!(
            "#[automatically_derived] impl ::mnemic::__derive::FromObject for {name} {{ {decode} }} {}",
            from_value(name)
        ),
    })
}

/// The `FromValue` of an object type, which reads a column's `OBJECT` value through its `FromObject`.
fn from_value(name: &str) -> String {
    format!(
        "#[automatically_derived] impl ::mnemic::__derive::FromValue for {name} {{ \
         fn from_value(value: &::mnemic::__derive::Value) -> ::mnemic::__derive::Result<Self> {{ \
         ::mnemic::__derive::object_value(value, {name:?}) }} }}"
    )
}

/// Refuses an enum two of whose variants name one subtype, their names the same as MQL compares names, exactly or
/// not: a model names each subtype once, so a decoder never chooses which variant a row reads as
/// (`conventions.md#decoding-rows-into-models`).
fn one_subtype_each<'a>(variants: impl IntoIterator<Item = (&'a str, &'a str)>) -> Result<(), String> {
    let mut seen: Vec<(&str, &str)> = Vec::new();
    for (variant, subtype) in variants {
        if let Some((earlier, its)) = seen.iter().find(|(_, its)| mnemic_protocol::same_name(its, subtype)) {
            return Err(if *its == subtype {
                format!(
                    "the variants {earlier} and {variant} both name the subtype {subtype:?}; an enum names each \
                     subtype once"
                )
            } else {
                format!(
                    "the variants {earlier} and {variant} name the subtypes {its:?} and {subtype:?}, which are one \
                     name as MQL compares names; an enum names each subtype once"
                )
            });
        }
        seen.push((variant, subtype));
    }
    Ok(())
}

/// Refuses a struct two of whose fields read one column, their names the same as MQL compares names, exactly or
/// not: a model names each column once, so a decoder never chooses which field a column fills
/// (`conventions.md#decoding-rows-into-models`).
fn one_column_each<'a>(fields: impl IntoIterator<Item = (&'a str, &'a str)>) -> Result<(), String> {
    let mut seen: Vec<(&str, &str)> = Vec::new();
    for (ident, column) in fields {
        if let Some((earlier, its)) = seen.iter().find(|(_, its)| mnemic_protocol::same_name(its, column)) {
            return Err(if *its == column {
                format!(
                    "the fields {earlier} and {ident} both read the column {column:?}; a struct names each column once"
                )
            } else {
                format!(
                    "the fields {earlier} and {ident} read the columns {its:?} and {column:?}, which are one name as \
                     MQL compares names; a struct names each column once"
                )
            });
        }
        seen.push((ident, column));
    }
    Ok(())
}

/// The expression that fills one field, the one at `index` of the struct's fields.
fn take(field: &Field, index: usize) -> Result<String, String> {
    if field.array == 0 {
        return Ok(format!("{}: fields.take({index})?, ", field.ident));
    }
    let (optional, ty) = match strip(&field.ty, "Option") {
        Some(inner) => (true, inner),
        None => (false, field.ty.clone()),
    };
    let mut element = ty;
    for _ in 0..field.array {
        element = strip(&element, "Vec").ok_or_else(|| {
            format!(
                "the field {} is an array of {} dimensions, so its type is that many Vec<…>",
                field.ident, field.array
            )
        })?;
    }
    // No element is ever NULL, so an element type that could hold one describes elements no array has.
    if strip(&element, "Option").is_some() {
        return Err(format!(
            "the field {} is an array, whose elements are never NULL, so its element type is no Option; an array that \
             may be NULL is an Option<Vec<…>>",
            field.ident
        ));
    }
    let element = element.into_iter().collect::<TokenStream>().to_string();
    let mut decoded = element;
    for _ in 0..field.array {
        decoded = format!("::mnemic::__derive::Elements<{decoded}>");
    }
    let mut convert = "e.0".to_owned();
    for _ in 1..field.array {
        convert = format!("e.0.into_iter().map(|e| {convert}).collect::<::std::vec::Vec<_>>()");
    }
    let read = if optional {
        format!(
            "let read: ::core::option::Option<{decoded}> = ::mnemic::__derive::FromValue::from_value(v)?; \
             ::core::result::Result::Ok(read.map(|e| {convert}))"
        )
    } else {
        format!(
            "let e: {decoded} = ::mnemic::__derive::FromValue::from_value(v)?; ::core::result::Result::Ok({convert})"
        )
    };
    Ok(format!("{}: fields.take_with({index}, |v| {{ {read} }})?, ", field.ident))
}

/// The tokens inside `Name<…>` when `tokens` is that type, through any path before `Name`.
fn strip(tokens: &[TokenTree], name: &str) -> Option<Vec<TokenTree>> {
    let at = tokens.iter().position(|t| matches!(t, TokenTree::Punct(p) if p.as_char() == '<'))?;
    match tokens.get(at.checked_sub(1)?) {
        Some(TokenTree::Ident(ident)) if ident.to_string() == name => {}
        _ => return None,
    }
    match tokens.last() {
        Some(TokenTree::Punct(p)) if p.as_char() == '>' && tokens.len() > at + 1 => {}
        _ => return None,
    }
    Some(tokens[at + 1..tokens.len() - 1].to_vec())
}

/// The outer attribute starting at `i`, and where what follows it starts.
fn attribute_at(tokens: &[TokenTree], i: usize) -> Option<(TokenStream, usize)> {
    match (tokens.get(i), tokens.get(i + 1)) {
        (Some(TokenTree::Punct(p)), Some(TokenTree::Group(group)))
            if p.as_char() == '#' && group.delimiter() == Delimiter::Bracket =>
        {
            Some((group.stream(), i + 2))
        }
        _ => None,
    }
}

/// The `key` or `key = "value"` arguments of a `mnemic(…)` attribute; none for any other attribute.
fn mnemic_arguments(attribute: &TokenStream) -> Result<Vec<(String, Option<String>)>, String> {
    let tokens: Vec<TokenTree> = attribute.clone().into_iter().collect();
    let (Some(TokenTree::Ident(ident)), Some(TokenTree::Group(group))) = (tokens.first(), tokens.get(1)) else {
        return Ok(Vec::new());
    };
    if ident.to_string() != "mnemic" || group.delimiter() != Delimiter::Parenthesis {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let inner: Vec<TokenTree> = group.stream().into_iter().collect();
    for argument in inner.split(|t| matches!(t, TokenTree::Punct(p) if p.as_char() == ',')) {
        match argument {
            [] => {}
            [TokenTree::Ident(key)] => out.push((key.to_string(), None)),
            [TokenTree::Ident(key), TokenTree::Punct(eq), TokenTree::Literal(value)] if eq.as_char() == '=' => {
                let text = value.to_string();
                let value = crate::literal::string_value(&text).unwrap_or(text);
                out.push((key.to_string(), Some(value)));
            }
            _ => return Err("#[mnemic(…)] takes `key` or `key = \"value\"` arguments".into()),
        }
    }
    Ok(out)
}

fn skip_visibility(tokens: &[TokenTree], mut i: usize) -> usize {
    if matches!(tokens.get(i), Some(TokenTree::Ident(ident)) if ident.to_string() == "pub") {
        i += 1;
        if matches!(tokens.get(i), Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis) {
            i += 1;
        }
    }
    i
}

/// The struct's named fields, in order.
fn fields(body: TokenStream, rename_all: Option<&str>, trait_name: &str) -> Result<Vec<Field>, String> {
    let tokens: Vec<TokenTree> = body.into_iter().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let mut rename = None;
        let mut array = 0;
        while let Some((attribute, next)) = attribute_at(&tokens, i) {
            for (key, value) in mnemic_arguments(&attribute)? {
                match (key.as_str(), value) {
                    ("rename", Some(column)) => rename = Some(column),
                    ("array", None) => array = 1,
                    ("array", Some(levels)) => {
                        array = levels.parse().map_err(|_| "#[mnemic(array = N)] takes a number of dimensions")?;
                    }
                    (other, _) => return Err(format!("derive({trait_name}): a field takes no #[mnemic({other})]")),
                }
            }
            i = next;
        }
        i = skip_visibility(&tokens, i);
        let Some(TokenTree::Ident(ident)) = tokens.get(i) else {
            return Err(format!("derive({trait_name}) takes a struct with named fields"));
        };
        let ident = ident.to_string();
        match tokens.get(i + 1) {
            Some(TokenTree::Punct(p)) if p.as_char() == ':' => {}
            _ => return Err(format!("derive({trait_name}) takes a struct with named fields")),
        }
        i += 2;
        let mut ty = Vec::new();
        let mut depth = 0usize;
        let mut previous_joint_minus = false;
        while let Some(token) = tokens.get(i) {
            if let TokenTree::Punct(p) = token {
                match p.as_char() {
                    ',' if depth == 0 => break,
                    '<' => depth += 1,
                    '>' if !previous_joint_minus => depth = depth.saturating_sub(1),
                    _ => {}
                }
                previous_joint_minus = p.as_char() == '-' && p.spacing() == Spacing::Joint;
            } else {
                previous_joint_minus = false;
            }
            ty.push(token.clone());
            i += 1;
        }
        i += 1;
        let plain = ident.strip_prefix("r#").unwrap_or(&ident).to_owned();
        let column = match (rename, rename_all) {
            (Some(column), _) => column,
            (None, Some(rule)) => renamed(&plain, rule)?,
            (None, None) => plain,
        };
        out.push(Field { ident, column, ty, array });
    }
    Ok(out)
}

/// The enum's variants, in order, each with the subtype it names: a variant holds one struct, of its subtype's rows
/// or values, and names that subtype with `#[mnemic(subtype = "…")]`.
fn variants(body: TokenStream, trait_name: &str) -> Result<Vec<(String, String)>, String> {
    let tokens: Vec<TokenTree> = body.into_iter().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let mut subtype = None;
        while let Some((attribute, next)) = attribute_at(&tokens, i) {
            for (key, value) in mnemic_arguments(&attribute)? {
                match (key.as_str(), value) {
                    ("subtype", Some(name)) => subtype = Some(name),
                    (other, _) => return Err(format!("derive({trait_name}): a variant takes no #[mnemic({other})]")),
                }
            }
            i = next;
        }
        let Some(TokenTree::Ident(ident)) = tokens.get(i) else {
            return Err(takes(trait_name));
        };
        let ident = ident.to_string();
        match tokens.get(i + 1) {
            Some(TokenTree::Group(group))
                if group.delimiter() == Delimiter::Parenthesis
                    && one_type(group.stream().into_iter().map(|token| Mark::of(&token))) => {}
            _ => {
                return Err(format!(
                    "derive({trait_name}): the variant {ident} holds one struct, of its subtype's {}",
                    if trait_name == "FromRow" { "rows" } else { "values" }
                ));
            }
        }
        let subtype = subtype.ok_or_else(|| {
            format!("derive({trait_name}): the variant {ident} names its subtype with #[mnemic(subtype = \"…\")]")
        })?;
        match tokens.get(i + 2) {
            None => i += 2,
            Some(TokenTree::Punct(p)) if p.as_char() == ',' => i += 3,
            Some(_) => return Err(takes(trait_name)),
        }
        out.push((ident, subtype));
    }
    Ok(out)
}

/// A token as [`one_type`] reads it: a punctuation mark, with whether it joins the token after it, or any other
/// token, a group among them.
#[derive(Clone, Copy)]
enum Mark {
    Punct(char, bool),
    Other,
}

impl Mark {
    fn of(token: &TokenTree) -> Self {
        match token {
            TokenTree::Punct(p) => Self::Punct(p.as_char(), p.spacing() == Spacing::Joint),
            _ => Self::Other,
        }
    }
}

/// Whether a tuple variant's parentheses, read as `marks`, hold one type, a trailing comma allowed, as rustfmt
/// writes a type it breaks over lines: a comma outside the type's `<…>` begins a second, and the `>` of a `->`
/// closes no `<`.
fn one_type(marks: impl IntoIterator<Item = Mark>) -> bool {
    let mut depth = 0usize;
    let mut tokens = 0usize;
    let mut types = 1;
    let mut trailing = false;
    let mut previous_joint_minus = false;
    for mark in marks {
        tokens += 1;
        trailing = false;
        if let Mark::Punct(c, joint) = mark {
            match c {
                '<' => depth += 1,
                '>' if !previous_joint_minus => depth = depth.saturating_sub(1),
                ',' if depth == 0 => {
                    types += 1;
                    trailing = true;
                }
                _ => {}
            }
            previous_joint_minus = c == '-' && joint;
        } else {
            previous_joint_minus = false;
        }
    }
    tokens > 0 && (types == 1 || (types == 2 && trailing))
}

/// A field's name as a `rename_all` rule writes it.
fn renamed(field: &str, rule: &str) -> Result<String, String> {
    let words: Vec<&str> = field.split('_').filter(|w| !w.is_empty()).collect();
    let capitalized = |w: &str| {
        let mut chars = w.chars();
        chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default()
    };
    Ok(match rule {
        "PascalCase" => words.iter().map(|w| capitalized(w)).collect(),
        "camelCase" => {
            words.iter().enumerate().map(|(i, w)| if i == 0 { (*w).to_owned() } else { capitalized(w) }).collect()
        }
        "snake_case" => field.to_owned(),
        "lowercase" => field.replace('_', "").to_lowercase(),
        "UPPERCASE" => field.replace('_', "").to_uppercase(),
        "SCREAMING_SNAKE_CASE" => field.to_uppercase(),
        other => {
            return Err(format!(
                "#[mnemic(rename_all = {other:?})] is no rule: PascalCase, camelCase, snake_case, lowercase, \
                 UPPERCASE or SCREAMING_SNAKE_CASE"
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{Mark, one_column_each, one_subtype_each, one_type};

    #[test]
    fn a_struct_names_each_column_once_as_mql_compares_names() {
        assert_eq!(one_column_each([("sku", "Sku"), ("name", "Name")]), Ok(()));
        let twice = one_column_each([("code", "sku"), ("price", "Price"), ("sku", "sku")]).unwrap_err();
        assert!(twice.starts_with("the fields code and sku both read the column \"sku\""), "{twice}");
        // By the shared table: its simple mappings, which name U+00E5 and U+00C5 alike, and keep U+017F, the long s,
        // and U+00DF, whose uppercase is two letters, as they are.
        let folded = one_column_each([("owner", "\u{c5}sa"), ("buyer", "\u{e5}SA")]).unwrap_err();
        assert!(folded.contains("the columns \"\u{c5}sa\" and \"\u{e5}SA\", which are one name"), "{folded}");
        assert_eq!(one_column_each([("a", "Sku"), ("b", "\u{17f}KU")]), Ok(()), "the long s is kept");
        assert_eq!(one_column_each([("a", "Stra\u{df}e"), ("b", "STRASSE")]), Ok(()), "simple mappings only");
    }

    #[test]
    fn an_enum_names_each_subtype_once_as_mql_compares_names() {
        assert_eq!(one_subtype_each([("Card", "card"), ("Invoice", "invoice")]), Ok(()));
        let twice = one_subtype_each([("Card", "card"), ("Other", "card")]).unwrap_err();
        assert!(twice.starts_with("the variants Card and Other both name the subtype \"card\""), "{twice}");
        let folded = one_subtype_each([("Card", "card"), ("Other", "CARD")]).unwrap_err();
        assert!(folded.contains("the subtypes \"card\" and \"CARD\", which are one name"), "{folded}");
        assert_eq!(one_subtype_each([("A", "s"), ("B", "\u{17f}")]), Ok(()), "the long s is kept");
    }

    /// The marks of the text a variant's parentheses hold, as the compiler's lexer gives them: a punctuation mark
    /// joins the token after it when that is one too, with no space between them, and every other character stands
    /// for another token, which `one_type` reads alike.
    fn marks(text: &str) -> Vec<Mark> {
        let punct = |c: &char| "<>,-".contains(*c);
        let chars: Vec<char> = text.chars().collect();
        let mut out = Vec::new();
        for (i, c) in chars.iter().enumerate() {
            if punct(c) {
                out.push(Mark::Punct(*c, chars.get(i + 1).is_some_and(punct)));
            } else if !c.is_whitespace() {
                out.push(Mark::Other);
            }
        }
        out
    }

    #[test]
    fn a_variant_holds_one_type_a_trailing_comma_allowed() {
        for one in ["Card", "Card,", "Map<K, V>", "Map<K, V>,", "Holder<fn() -> u8, u8>", "Holder<fn() -> u8, u8>,"] {
            assert!(one_type(marks(one)), "{one}");
        }
        // No type, two, and a `-` apart from the `>` after it, which then closes the `<`, so the comma after it
        // begins a second type.
        for other in
            ["", "Card, Card", "Card, Card,", "Map<K, V>, V", "Holder<fn() -> u8, u8>, u8", "Holder<A - > B, C>"]
        {
            assert!(!one_type(marks(other)), "{other}");
        }
    }
}
