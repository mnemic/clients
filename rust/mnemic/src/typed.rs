// SPDX-License-Identifier: Apache-2.0

//! Rows and objects as Rust types of the application's own: [`FromRow`] and [`FromObject`], which
//! `#[derive(FromRow)]` and `#[derive(FromObject)]` implement, on a struct or on an enum of a struct per subtype, and
//! generated models carry, refuse a row of another shape (`conventions.md#decoding-rows-into-models`): each column
//! takes the field of exactly its name, or else the field of its name as MQL compares names, and a row is refused at
//! the first of a discriminator that is missing, is no `STRING` or names no subtype, a column whose field an earlier
//! column took or that no field takes, a field no column fills, and then, field by field, a value of another type,
//! NULL in a field that cannot hold it or an enum value no member names. Columns are found by name, so their order is
//! not checked. [`Meta`] is a stored row's engine-managed metadata, and [`Collection`] a generated collection's
//! descriptor.

use mnemic_protocol::{DateTime, Object};

use crate::decode::Row;
use crate::error::{Error, Result};

/// A Rust type a whole row reads as.
///
/// A field marked `#[mnemic(array)]`, or `array = N`, reads an `ARRAY` into a `Vec` of its elements, one per
/// dimension. No element is ever NULL, so the field is an `Option` when the array may be NULL, an empty array reading
/// as an empty `Vec` and NULL as `None`, and its elements never are:
///
/// ```
/// #[derive(mnemic::FromRow)]
/// struct Tagged {
///     #[mnemic(rename = "Tags", array)]
///     tags: Option<Vec<String>>,
/// }
/// ```
///
/// An element type that is an `Option` does not compile:
///
/// ```compile_fail
/// #[derive(mnemic::FromRow)]
/// struct Tagged {
///     #[mnemic(rename = "Tags", array)]
///     tags: Option<Vec<Option<String>>>,
/// }
/// ```
///
/// A struct names each column once, so two fields whose columns are one name as MQL compares names do not compile,
/// whether the names are the same or differ only in case:
///
/// ```compile_fail
/// #[derive(mnemic::FromRow)]
/// struct Twice {
///     #[mnemic(rename = "sku")]
///     code: String,
///     sku: String,
/// }
/// ```
///
/// ```compile_fail
/// #[derive(mnemic::FromRow)]
/// struct Twice {
///     #[mnemic(rename = "Åsa")]
///     owner: String,
///     #[mnemic(rename = "åSA")]
///     buyer: String,
/// }
/// ```
///
/// An enum reads a polymorphic collection's rows, a variant per subtype holding the struct of that subtype's rows,
/// which takes every column they have, the discriminator, `Meta` and `Envelope` among them.
/// `#[mnemic(discriminator = "…")]` names the discriminator, and `#[mnemic(subtype = "…")]` each variant's subtype,
/// which a row's discriminator names as MQL compares names:
///
/// ```
/// use mnemic::{Decimal, Meta, Uuid};
///
/// #[derive(mnemic::FromRow)]
/// #[mnemic(rename_all = "PascalCase")]
/// struct Card {
///     #[mnemic(rename = "_type")]
///     subtype: String,
///     id: Uuid,
///     amount: Decimal,
///     last4: String,
///     meta: Meta,
///     envelope: Vec<u8>,
/// }
///
/// #[derive(mnemic::FromRow)]
/// #[mnemic(discriminator = "_type")]
/// enum Payment {
///     #[mnemic(subtype = "card")]
///     Card(Card),
/// }
/// ```
///
/// An enum names its discriminator and each variant's subtype, and names each subtype once, so an enum without its
/// discriminator, a variant without its subtype and two variants of one subtype as MQL compares names do not compile,
/// and neither does a variant that holds no type or more than one:
///
/// ```compile_fail
/// # #[derive(mnemic::FromRow)]
/// # struct Card {}
/// #[derive(mnemic::FromRow)]
/// enum Payment {
///     #[mnemic(subtype = "card")]
///     Card(Card),
/// }
/// ```
///
/// ```compile_fail
/// # #[derive(mnemic::FromRow)]
/// # struct Card {}
/// #[derive(mnemic::FromRow)]
/// #[mnemic(discriminator = "_type")]
/// enum Payment {
///     Card(Card),
/// }
/// ```
///
/// ```compile_fail
/// # #[derive(mnemic::FromRow)]
/// # struct Card {}
/// #[derive(mnemic::FromRow)]
/// #[mnemic(discriminator = "_type")]
/// enum Payment {
///     #[mnemic(subtype = "card")]
///     Card(Card),
///     #[mnemic(subtype = "CARD")]
///     Other(Card),
/// }
/// ```
///
/// ```compile_fail
/// # #[derive(mnemic::FromRow)]
/// # struct Card {}
/// #[derive(mnemic::FromRow)]
/// #[mnemic(discriminator = "_type")]
/// enum Payment {
///     #[mnemic(subtype = "card")]
///     Card,
/// }
/// ```
///
/// ```compile_fail
/// # #[derive(mnemic::FromRow)]
/// # struct Card {}
/// #[derive(mnemic::FromRow)]
/// #[mnemic(discriminator = "_type")]
/// enum Payment {
///     #[mnemic(subtype = "card")]
///     Card(Card, Card),
/// }
/// ```
pub trait FromRow: Sized {
    /// The row as this type, or the refusal of a row of another shape.
    fn from_row(row: &Row) -> Result<Self>;
}

/// A Rust type an `OBJECT` value reads as, which then also reads as a column's value through [`FromValue`](crate::FromValue).
pub trait FromObject: Sized {
    /// The object as this type, or the refusal of an object of another shape.
    fn from_object(object: &Object) -> Result<Self>;
}

/// The engine-managed metadata of a stored row's version, the `OBJECT` column `Meta` a query without `SELECT` and
/// `SELECT *` give (`rows.md#meta`).
#[derive(Clone, Debug, PartialEq, Eq, crate::FromObject)]
pub struct Meta {
    /// When a temporal collection's version took effect; `None` on a collection that is not temporal.
    #[mnemic(rename = "ValidFrom")]
    pub valid_from: Option<DateTime>,
    /// When a temporal collection's version ended; `None` for its current version.
    #[mnemic(rename = "ValidTo")]
    pub valid_to: Option<DateTime>,
    /// The version's revision.
    #[mnemic(rename = "Revision")]
    pub revision: i64,
    /// The version's attribution, `None` when it has none.
    #[mnemic(rename = "CreatedBy")]
    pub created_by: Option<Vec<u8>>,
    /// Whether the document is sealed.
    #[mnemic(rename = "Sealed")]
    pub sealed: bool,
    /// When the version was written, in UTC.
    #[mnemic(rename = "CreatedAt")]
    pub created_at: DateTime,
    /// The schema level the version was written at.
    #[mnemic(rename = "SchemaVersion")]
    pub schema_version: i32,
}

/// A collection a generated model describes: its name and fields as MQL writes them, and its primary key and
/// discriminator by their plain names.
pub trait Collection {
    /// The collection's fields, as MQL writes each of them, by associated constants.
    type Fields;
    /// The collection's name, `[Namespace].[Collection]`.
    const NAME: &'static str;
    /// The primary key's plain name.
    const PRIMARY_KEY: &'static str;
    /// The discriminator's plain name, for a polymorphic collection.
    const DISCRIMINATOR: Option<&'static str>;
    /// Whether the collection is temporal.
    const TEMPORAL: bool;
}

impl Row {
    /// The row as `T`, refusing a row of another shape.
    pub fn decode<T: FromRow>(&self) -> Result<T> {
        T::from_row(self)
    }
}

impl crate::outcome::Outcome {
    /// Every row of the answer as `T`, refusing a row of another shape.
    pub fn decode<T: FromRow>(&self) -> Result<Vec<T>> {
        self.rows().iter().map(T::from_row).collect()
    }
}

/// What `#[derive(FromRow)]`, `#[derive(FromObject)]` and generated models expand to. It is no API of its own and
/// changes with the derives.
#[doc(hidden)]
pub mod __derive {

    pub use super::{FromObject, FromRow};
    pub use crate::decode::{Elements, FromValue, Row};
    pub use crate::error::{Error, Result};
    pub use mnemic_protocol::{Object, Value};

    use super::refusal;

    /// A row's or an object's values matched to a model's fields by their names, all of them before any value is
    /// read (`conventions.md#decoding-rows-into-models`): each column, in the order it arrives, takes the field of
    /// exactly its name, or else the field of its name as MQL compares names, and the first column whose field an
    /// earlier column took or that no field takes is refused, then the first field no column fills, in the model's
    /// order. The values are then read field by field, in the model's order, by [`take`](Self::take) and
    /// [`take_with`](Self::take_with).
    pub struct Fields<'a> {
        owner: &'static str,
        names: &'static [&'static str],
        values: Vec<&'a Value>,
    }

    impl<'a> Fields<'a> {
        /// A row's columns, and a polymorphic collection's row's subtype fields after them, matched to `fields`,
        /// the columns the model's fields read, in its order.
        pub fn row(row: &'a Row, owner: &'static str, fields: &'static [&'static str]) -> Result<Self> {
            let extension = row.extension().into_iter().flat_map(Object::iter);
            Self::matched(row.iter().chain(extension), owner, fields, "row", "column")
        }

        /// An object's fields, matched to `fields`, the fields the model reads, in its order.
        pub fn object(object: &'a Object, owner: &'static str, fields: &'static [&'static str]) -> Result<Self> {
            Self::matched(object.iter(), owner, fields, "object", "field")
        }

        fn matched(
            columns: impl Iterator<Item = (&'a str, &'a Value)>,
            owner: &'static str,
            fields: &'static [&'static str],
            container: &str,
            what: &str,
        ) -> Result<Self> {
            let mut found: Vec<Option<(&'a str, &'a Value)>> = vec![None; fields.len()];
            for (name, value) in columns {
                let Some(at) = named(fields, name) else {
                    return Err(Error::refused(format!(
                        "the {container} has the {what} {name:?}, which no field of {owner} takes"
                    )));
                };
                // The first column of a field's name keeps it: a decoder never chooses between two of one name.
                if let Some((earlier, _)) = found[at] {
                    return Err(Error::refused(format!(
                        "the {container}'s {what} {name:?} names the field {:?} of {owner}, which its {what} \
                         {earlier:?} before it fills",
                        fields[at]
                    )));
                }
                found[at] = Some((name, value));
            }
            let mut values = Vec::with_capacity(fields.len());
            for (field, column) in fields.iter().zip(found) {
                match column {
                    Some((_, value)) => values.push(value),
                    None => {
                        return Err(Error::refused(format!(
                            "the {container} has no {what} {field:?}, which {owner} reads"
                        )));
                    }
                }
            }
            Ok(Self { owner, names: fields, values })
        }

        /// The value of the field at `index`, read as `T`.
        pub fn take<T: FromValue>(&self, index: usize) -> Result<T> {
            self.take_with(index, T::from_value)
        }

        /// The value of the field at `index`, read by `read`.
        pub fn take_with<T>(&self, index: usize, read: impl FnOnce(&Value) -> Result<T>) -> Result<T> {
            read(self.values[index])
                .map_err(|e| Error::refused(format!("{}.{}: {}", self.owner, self.names[index], refusal(&e))))
        }
    }

    /// The position of the name `name` among `names`: of exactly it, or else the first of it as MQL compares names.
    fn named<S: AsRef<str>>(names: &[S], name: &str) -> Option<usize> {
        names
            .iter()
            .position(|n| n.as_ref() == name)
            .or_else(|| names.iter().position(|n| mnemic_protocol::same_name(n.as_ref(), name)))
    }

    /// The text of a discriminator among `names` and their `values`.
    fn discriminator_of(names: &[String], values: &[Value], discriminator: &str, owner: &str) -> Result<String> {
        match named(names, discriminator).map(|at| &values[at]) {
            Some(Value::String(text)) => Ok(text.clone()),
            _ => Err(Error::refused(format!("{owner} has no STRING discriminator {discriminator:?}"))),
        }
    }

    /// A column's value read as an object type.
    pub fn object_value<T: FromObject>(value: &Value, owner: &'static str) -> Result<T> {
        match value {
            Value::Object(object) => T::from_object(object),
            Value::Null => Err(Error::refused(format!("NULL does not read as {owner}; read it as an Option<{owner}>"))),
            other => {
                let got = other.mql_type().map_or("NULL", |t| t.name());
                Err(Error::refused(format!("{got} does not read as {owner}")))
            }
        }
    }

    /// An object read as `T`, for a polymorphic value's variant.
    pub fn object<T: FromObject>(object: &Object) -> Result<T> {
        T::from_object(object)
    }

    /// A row read as `T`, for a polymorphic row's variant.
    pub fn row<T: FromRow>(row: &Row) -> Result<T> {
        T::from_row(row)
    }

    /// The text of a row's discriminator column: the column of exactly its name, or else the first of its name as
    /// MQL compares names.
    pub fn row_discriminator(row: &Row, discriminator: &str, owner: &'static str) -> Result<String> {
        discriminator_of(row.names(), row.values(), discriminator, owner)
    }

    /// The text of an object's discriminator field: the field of exactly its name, or else the first of its name as
    /// MQL compares names.
    pub fn object_discriminator(object: &Object, discriminator: &str, owner: &'static str) -> Result<String> {
        discriminator_of(object.names(), object.values(), discriminator, owner)
    }

    /// Whether a discriminator names a subtype, compared as MQL compares names.
    #[must_use]
    pub fn is_subtype(discriminator: &str, subtype: &str) -> bool {
        mnemic_protocol::same_name(discriminator, subtype)
    }

    /// The refusal of a discriminator that names no subtype.
    #[must_use]
    pub fn unknown_subtype(owner: &'static str, discriminator: &str) -> Error {
        Error::refused(format!("{owner} has no subtype {discriminator:?}"))
    }

    /// The refusal of a value no member of an enum names.
    #[must_use]
    pub fn unknown_enum_value(enumeration: &'static str, value: &Value) -> Error {
        Error::refused(format!("{value:?} is no member of the enum {enumeration}"))
    }
}

/// A refusal's message, without its prefix, for the context of a field that refused.
pub(crate) fn refusal(error: &Error) -> String {
    match error {
        Error::Refused(r) => r.message().to_owned(),
        other => other.to_string(),
    }
}
