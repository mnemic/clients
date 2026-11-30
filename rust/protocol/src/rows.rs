// SPDX-License-Identifier: Apache-2.0

//! Row documents (`rows.md`): a null bitmap, an offset table, a fixed-width and a variable-width region, laid out by
//! the result schema, with nested objects, arrays, polymorphic envelopes and pinned references.

use std::collections::HashMap;
use std::sync::Arc;

use crate::error::ProtocolError;
use crate::params::decode_components;
use crate::schema::{Field, ResultSchema, Subtype, Type};
use crate::text::fold_case;
use crate::values::{DateOnly, DateTime, Decimal, Key, Names, Object, PinnedReference, TimeOnly, Uuid, Value};

type Decoded<T> = Result<T, String>;

/// One row of a result: its columns in order, read by index or by name, and, for a row of a polymorphic
/// collection, the subtype's own fields its envelope carries as its extension.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    names: Arc<Names>,
    values: Vec<Value>,
    extension: Option<Object>,
}

impl Row {
    /// The number of columns.
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether the row has no columns.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The column names, in order.
    #[must_use]
    pub fn names(&self) -> &[String] {
        self.names.list()
    }

    /// The values, in column order.
    #[must_use]
    pub fn values(&self) -> &[Value] {
        &self.values
    }

    /// The values, in column order, and the extension.
    #[must_use]
    pub fn into_parts(self) -> (Vec<Value>, Option<Object>) {
        (self.values, self.extension)
    }

    /// The position of the column `name`, compared exactly.
    #[must_use]
    pub fn position(&self, name: &str) -> Option<usize> {
        self.names.position(name)
    }

    /// The value of the column `name`, compared exactly.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.position(name).map(|i| &self.values[i])
    }

    /// Each column's name and value, in order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, &Value)> {
        self.names.list().iter().map(String::as_str).zip(self.values.iter())
    }

    /// The subtype's own fields of a polymorphic collection's row; `None` for a row of any other result.
    #[must_use]
    pub fn extension(&self) -> Option<&Object> {
        self.extension.as_ref()
    }

    /// The row's columns as an object.
    #[must_use]
    pub fn to_object(&self) -> Object {
        Object::from_parts(Arc::clone(&self.names), self.values.clone())
    }
}

/// How one value is decoded from exactly its bytes.
#[derive(Debug)]
enum Decoder {
    /// A fixed-width value of its type's width.
    Scalar(Type),
    /// A fixed-width key and an 8-byte revision.
    PinnedScalar(Type),
    /// A `STRING` field: `[4 n][n bytes]` that fill the field.
    StringField,
    /// Text that fills its frame, an array element's.
    Text,
    /// Raw bytes.
    Bytes,
    /// Exactly `4 × n` bytes of finite components.
    Vector(usize),
    /// A `STRING` or `BYTES` key and its revision: `[4 n][key][8 revision]`.
    PinnedSpan(Type),
    /// A nested document.
    Object(Box<Layout>),
    /// A polymorphic envelope.
    Envelope(Box<Envelope>),
    /// An array payload.
    Array(Box<ArrayDecoder>),
}

#[derive(Debug)]
enum ArrayDecoder {
    /// Fixed-width elements packed after the count.
    Packed(Type, usize),
    /// Fixed-width pins packed after the count.
    PackedPins(Type, usize),
    /// `STRING` or `BYTES` pins, each `[4 n][key][8 revision]`.
    SpanPins(Type),
    /// Elements each in a `[4 n]` frame.
    Framed(Decoder),
}

#[derive(Debug)]
struct FixedSlot {
    index: usize,
    offset: usize,
    width: usize,
    decoder: Decoder,
}

#[derive(Debug)]
struct VariableSlot {
    index: usize,
    decoder: Decoder,
}

/// The layout of one level's documents.
#[derive(Debug)]
struct Layout {
    names: Arc<Names>,
    count: usize,
    fixed: Vec<FixedSlot>,
    variable: Vec<VariableSlot>,
    fixed_base: usize,
    header: usize,
}

fn le_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le_i32(b: &[u8], at: usize) -> i32 {
    i32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le_i64(b: &[u8], at: usize) -> i64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&b[at..at + 8]);
    i64::from_le_bytes(bytes)
}

fn is_null(doc: &[u8], index: usize) -> bool {
    doc[index >> 3] >> (index & 7) & 1 == 1
}

fn fixed_width(f: &Field) -> Option<usize> {
    f.mql_type.width().map(|w| if f.is_pinned() { w + 8 } else { w })
}

impl Layout {
    fn new(fields: &[Field]) -> Self {
        let names = Names::new(fields.iter().map(|f| f.name.clone()).collect());
        let mut layout =
            Self { names, count: fields.len(), fixed: Vec::new(), variable: Vec::new(), fixed_base: 0, header: 0 };
        let mut fixed_size = 0;
        for (index, f) in fields.iter().enumerate() {
            if let Some(width) = fixed_width(f) {
                let decoder =
                    if f.is_pinned() { Decoder::PinnedScalar(f.mql_type) } else { Decoder::Scalar(f.mql_type) };
                layout.fixed.push(FixedSlot { index, offset: fixed_size, width, decoder });
                fixed_size += width;
            } else {
                layout.variable.push(VariableSlot { index, decoder: span_decoder(f) });
            }
        }
        layout.fixed_base = fields.len().div_ceil(8) + 4 * layout.variable.len();
        layout.header = layout.fixed_base + fixed_size;
        layout
    }

    /// Each variable field's start and, last, the document's end, once the offset table checks out.
    fn spans(&self, doc: &[u8]) -> Decoded<Vec<usize>> {
        let n = self.variable.len();
        if n == 0 {
            if doc.len() != self.header {
                return Err("a document without variable-width fields is longer than its fixed-width region".into());
            }
            return Ok(Vec::new());
        }
        let table = self.fixed_base - 4 * n;
        let mut spans = Vec::with_capacity(n + 1);
        let mut previous = self.header;
        for i in 0..n {
            let offset =
                usize::try_from(le_i32(doc, table + 4 * i)).map_err(|_| "an offset entry is negative".to_owned())?;
            if i == 0 && offset != self.header {
                return Err("the first offset is not the end of the fixed-width region".into());
            }
            if offset < previous || offset > doc.len() {
                return Err("an offset entry is out of order or past the end of its document".into());
            }
            spans.push(offset);
            previous = offset;
        }
        spans.push(doc.len());
        Ok(spans)
    }

    /// The values of a document that is exactly `doc`.
    fn decode(&self, doc: &[u8]) -> Decoded<Vec<Value>> {
        if doc.len() < self.header {
            return Err("a document is shorter than its bitmap, offset table and fixed-width region".into());
        }
        let spans = self.spans(doc)?;
        let mut values = vec![Value::Null; self.count];
        for (i, slot) in self.variable.iter().enumerate() {
            let field = &doc[spans[i]..spans[i + 1]];
            if is_null(doc, slot.index) {
                if !field.is_empty() {
                    return Err(format!("a NULL variable-width field holds {} bytes", field.len()));
                }
                continue;
            }
            values[slot.index] = slot.decoder.decode(field)?;
        }
        for slot in &self.fixed {
            let start = self.fixed_base + slot.offset;
            let field = &doc[start..start + slot.width];
            if is_null(doc, slot.index) {
                if field.iter().any(|b| *b != 0) {
                    return Err("a NULL fixed-width field's slot holds a byte other than zero".into());
                }
                continue;
            }
            values[slot.index] = slot.decoder.decode(field)?;
        }
        Ok(values)
    }

    /// Each field's own bytes, `None` for a NULL one, of a document [`Layout::decode`] accepted.
    fn raw<'d>(&self, doc: &'d [u8]) -> Vec<Option<&'d [u8]>> {
        let spans = self.spans(doc).unwrap_or_default();
        let mut out = vec![None; self.count];
        for (i, slot) in self.variable.iter().enumerate() {
            if !is_null(doc, slot.index) {
                out[slot.index] = Some(&doc[spans[i]..spans[i + 1]]);
            }
        }
        for slot in &self.fixed {
            if !is_null(doc, slot.index) {
                let start = self.fixed_base + slot.offset;
                out[slot.index] = Some(&doc[start..start + slot.width]);
            }
        }
        out
    }
}

fn decode_scalar(t: Type, b: &[u8]) -> Decoded<Value> {
    Ok(match t {
        Type::Bool => match b[0] {
            0 => Value::Bool(false),
            1 => Value::Bool(true),
            v => return Err(format!("a BOOL is {v}, not 0 or 1")),
        },
        Type::Int8 => Value::Int8(i8::from_le_bytes([b[0]])),
        Type::Int16 => Value::Int16(i16::from_le_bytes([b[0], b[1]])),
        Type::Int32 => Value::Int32(le_i32(b, 0)),
        Type::Int64 => Value::Int64(le_i64(b, 0)),
        Type::Float32 => Value::Float32(f32::from_bits(le_u32(b, 0))),
        Type::Float64 => Value::Float64(f64::from_bits(u64::from_le_bytes(le_i64(b, 0).to_le_bytes()))),
        Type::Decimal => {
            let mut bytes = [0u8; 16];
            bytes.copy_from_slice(&b[..16]);
            Value::Decimal(Decimal::from_bytes(&bytes).map_err(|e| e.message().to_owned())?)
        }
        Type::Guid => {
            let mut bytes = [0u8; 16];
            bytes.copy_from_slice(&b[..16]);
            Value::Guid(Uuid::from_bytes(bytes))
        }
        Type::DateTime => {
            let offset = i16::from_le_bytes([b[8], b[9]]);
            Value::DateTime(DateTime::new(le_i64(b, 0), offset).map_err(|e| e.message().to_owned())?)
        }
        Type::DateOnly => Value::DateOnly(DateOnly::from_day_number(le_i32(b, 0)).map_err(|e| e.message().to_owned())?),
        Type::TimeOnly => Value::TimeOnly(TimeOnly::from_ticks(le_i64(b, 0)).map_err(|e| e.message().to_owned())?),
        Type::String | Type::Bytes | Type::Object | Type::Array | Type::Vector => {
            return Err(format!("a {t} is no fixed-width value"));
        }
    })
}

fn key_of(value: Value) -> Decoded<Key> {
    Ok(match value {
        Value::Int8(v) => Key::Int8(v),
        Value::Int16(v) => Key::Int16(v),
        Value::Int32(v) => Key::Int32(v),
        Value::Int64(v) => Key::Int64(v),
        Value::Guid(v) => Key::Guid(v),
        Value::String(v) => Key::String(v),
        Value::Bytes(v) => Key::Bytes(v),
        other => return Err(format!("a pin's key {other:?} is of no key type")),
    })
}

fn pin(key: Key, revision: &[u8]) -> Decoded<Value> {
    let revision = le_i64(revision, 0);
    PinnedReference::new(key, revision)
        .map(Value::Pinned)
        .map_err(|_| format!("a pin has the negative revision {revision}"))
}

fn text(b: &[u8]) -> Decoded<String> {
    std::str::from_utf8(b).map(str::to_owned).map_err(|_| "a STRING is not strict UTF-8".to_owned())
}

fn span_key(t: Type, b: &[u8]) -> Decoded<Key> {
    if t == Type::String { Ok(Key::String(text(b)?)) } else { Ok(Key::Bytes(b.to_vec())) }
}

fn length_at(b: &[u8], at: usize) -> Decoded<usize> {
    usize::try_from(le_i32(b, at)).map_err(|_| "a length is negative".to_owned())
}

fn span_decoder(f: &Field) -> Decoder {
    match f.mql_type {
        Type::String | Type::Bytes if f.is_pinned() => Decoder::PinnedSpan(f.mql_type),
        Type::String => Decoder::StringField,
        Type::Bytes => Decoder::Bytes,
        Type::Vector => Decoder::Vector(f.dimensions.unwrap_or(0)),
        Type::Object if f.is_polymorphic() => Decoder::Envelope(Box::new(Envelope::new(
            &f.fields,
            f.discriminator.as_deref().unwrap_or_default(),
            &f.subtypes,
        ))),
        Type::Object => Decoder::Object(Box::new(Layout::new(&f.fields))),
        Type::Array => Decoder::Array(Box::new(array_decoder(f))),
        t if f.is_pinned() => Decoder::PinnedScalar(t),
        t => Decoder::Scalar(t),
    }
}

/// What an array element's `[4 n]` frame holds.
fn element_content(element: &Field) -> Decoder {
    match element.mql_type {
        Type::String => Decoder::Text,
        _ => span_decoder(element),
    }
}

fn array_decoder(f: &Field) -> ArrayDecoder {
    let Some(element) = f.element.as_deref() else {
        return ArrayDecoder::Framed(Decoder::Bytes);
    };
    match (f.is_pinned(), element.mql_type.width()) {
        (true, Some(width)) => ArrayDecoder::PackedPins(element.mql_type, width),
        (true, None) => ArrayDecoder::SpanPins(element.mql_type),
        (false, Some(width)) => ArrayDecoder::Packed(element.mql_type, width),
        (false, None) => ArrayDecoder::Framed(element_content(element)),
    }
}

fn array_count(b: &[u8]) -> Decoded<usize> {
    if b.len() < 4 {
        return Err("an array payload is shorter than its 4-byte count".into());
    }
    usize::try_from(le_i32(b, 0)).map_err(|_| format!("an array has the negative count {}", le_i32(b, 0)))
}

impl ArrayDecoder {
    fn decode(&self, b: &[u8]) -> Decoded<Value> {
        let n = array_count(b)?;
        let body = &b[4..];
        let items = match self {
            Self::Packed(t, width) | Self::PackedPins(t, width) => {
                let pinned = matches!(self, Self::PackedPins(..));
                let step = if pinned { width + 8 } else { *width };
                if !body.len().is_multiple_of(step) || body.len() / step != n {
                    return Err("a fixed-width array's length is not 4 + count × width".into());
                }
                body.chunks_exact(step)
                    .map(|chunk| {
                        let value = decode_scalar(*t, &chunk[..*width])?;
                        if pinned { pin(key_of(value)?, &chunk[*width..]) } else { Ok(value) }
                    })
                    .collect::<Decoded<Vec<_>>>()?
            }
            Self::SpanPins(t) => {
                if n > body.len() / 12 {
                    return Err("a pinned array's count exceeds what its payload holds".into());
                }
                let mut out = Vec::with_capacity(n);
                let mut at = 0;
                for _ in 0..n {
                    if body.len() - at < 12 {
                        return Err("a pin runs past its array".into());
                    }
                    let length = length_at(body, at)?;
                    if length > body.len() - at - 12 {
                        return Err("a pin's key length runs past its array".into());
                    }
                    let key = span_key(*t, &body[at + 4..at + 4 + length])?;
                    out.push(pin(key, &body[at + 4 + length..at + 12 + length])?);
                    at += 12 + length;
                }
                if at != body.len() {
                    return Err("bytes follow the last pin of an array".into());
                }
                out
            }
            Self::Framed(content) => {
                if n > body.len() / 4 {
                    return Err("an array's count exceeds what its payload holds".into());
                }
                let mut out = Vec::with_capacity(n);
                let mut at = 0;
                for _ in 0..n {
                    if body.len() - at < 4 {
                        return Err("an array element's frame runs past its array".into());
                    }
                    let length = length_at(body, at)?;
                    if length > body.len() - at - 4 {
                        return Err("an array element's length runs past its array".into());
                    }
                    out.push(content.decode(&body[at + 4..at + 4 + length])?);
                    at += 4 + length;
                }
                if at != body.len() {
                    return Err("bytes follow the last element of an array".into());
                }
                out
            }
        };
        Ok(Value::Array(items))
    }
}

impl Decoder {
    fn decode(&self, b: &[u8]) -> Decoded<Value> {
        match self {
            Self::Scalar(t) => {
                if Some(b.len()) != t.width() {
                    return Err(format!("a {t} value is not {} bytes long", t.width().unwrap_or(0)));
                }
                decode_scalar(*t, b)
            }
            Self::PinnedScalar(t) => {
                let width = t.width().unwrap_or(0);
                if b.len() != width + 8 {
                    return Err(format!("a pinned {t} is not {} bytes long", width + 8));
                }
                pin(key_of(decode_scalar(*t, &b[..width])?)?, &b[width..])
            }
            Self::StringField => {
                if b.len() < 4 {
                    return Err("a STRING field is shorter than its 4-byte length".into());
                }
                let n = le_i32(b, 0);
                if usize::try_from(n).ok() != Some(b.len() - 4) {
                    return Err(format!("a STRING's length {n} disagrees with its field's length"));
                }
                Ok(Value::String(text(&b[4..])?))
            }
            Self::Text => Ok(Value::String(text(b)?)),
            Self::Bytes => Ok(Value::Bytes(b.to_vec())),
            Self::Vector(dimensions) => {
                if b.len() != 4 * dimensions {
                    return Err(format!("a VECTOR({dimensions}) is not {} bytes long", 4 * dimensions));
                }
                Ok(Value::Vector(decode_components(b)?))
            }
            Self::PinnedSpan(t) => {
                if b.len() < 12 {
                    return Err("a pinned key is shorter than its length and revision".into());
                }
                let n = length_at(b, 0)?;
                if n != b.len() - 12 {
                    return Err("a pinned key's length disagrees with its field's length".into());
                }
                pin(span_key(*t, &b[4..4 + n])?, &b[4 + n..])
            }
            Self::Object(layout) => Ok(Value::Object(Object::from_parts(Arc::clone(&layout.names), layout.decode(b)?))),
            Self::Envelope(envelope) => envelope.decode_value(b),
            Self::Array(array) => array.decode(b),
        }
    }
}

/// Reads polymorphic values: `[4 baseLength][base document][extension document]`.
#[derive(Debug)]
struct Envelope {
    base: Layout,
    discriminator: usize,
    /// By the folded discriminator value.
    subtypes: HashMap<String, SubtypeLayout>,
}

/// A subtype's extension layout and the names of the base fields and its own together.
#[derive(Debug)]
struct SubtypeLayout {
    extension: Layout,
    merged: Arc<Names>,
}

/// An envelope's decoded parts.
struct EnvelopeParts<'e> {
    base: Vec<Value>,
    extension: Vec<Value>,
    subtype: &'e SubtypeLayout,
    base_length: usize,
}

impl Envelope {
    fn new(fields: &[Field], discriminator: &str, subtypes: &[Subtype]) -> Self {
        let base = Layout::new(fields);
        let folded = fold_case(discriminator);
        let index = fields.iter().position(|f| fold_case(&f.name) == folded).unwrap_or(0);
        let mut map = HashMap::with_capacity(subtypes.len());
        for subtype in subtypes {
            let names = fields.iter().chain(&subtype.fields).map(|f| f.name.clone()).collect();
            map.insert(
                fold_case(&subtype.value),
                SubtypeLayout { extension: Layout::new(&subtype.fields), merged: Names::new(names) },
            );
        }
        Self { base, discriminator: index, subtypes: map }
    }

    /// Checks an envelope and decodes its base and extension documents; the discriminator is the base's own unless
    /// one is given.
    fn read(&self, b: &[u8], discriminator: Option<&str>) -> Decoded<EnvelopeParts<'_>> {
        if b.len() < 4 {
            return Err("a polymorphic envelope is shorter than 4 bytes".into());
        }
        let base_length = usize::try_from(le_i32(b, 0)).ok().filter(|n| *n >= 1 && *n <= b.len() - 4);
        let Some(base_length) = base_length else {
            return Err(format!("an envelope's base length {} does not fit it", le_i32(b, 0)));
        };
        let base_end = 4 + base_length;
        let base = self.base.decode(&b[4..base_end])?;
        let text = match discriminator {
            Some(text) => text.to_owned(),
            None => match &base[self.discriminator] {
                Value::String(text) => text.clone(),
                _ => return Err("a polymorphic value's discriminator is NULL".into()),
            },
        };
        let Some(subtype) = self.subtypes.get(&fold_case(&text)) else {
            return Err(format!("the discriminator {text:?} names no subtype"));
        };
        if base_end == b.len() && subtype.extension.count > 0 {
            return Err(format!("the envelope of a {text:?} has no extension document for its subtype's fields"));
        }
        let extension = subtype.extension.decode(&b[base_end..])?;
        Ok(EnvelopeParts { base, extension, subtype, base_length })
    }

    fn decode_value(&self, b: &[u8]) -> Decoded<Value> {
        let EnvelopeParts { mut base, extension, subtype, .. } = self.read(b, None)?;
        base.extend(extension);
        Ok(Value::Object(Object::from_parts(Arc::clone(&subtype.merged), base)))
    }
}

/// How a polymorphic collection's rows are checked against their envelopes.
#[derive(Debug)]
struct PolymorphicRows {
    envelope: usize,
    discriminator: usize,
    base: Vec<usize>,
    envelopes: Envelope,
}

/// Decodes the row documents of one result by its schema, refusing every row the rows page calls malformed.
#[derive(Debug)]
pub struct RowDecoder {
    schema: Arc<ResultSchema>,
    layout: Layout,
    polymorphic: Option<PolymorphicRows>,
}

impl RowDecoder {
    /// Compiles a schema's layout once for all its rows.
    #[must_use]
    pub fn new(schema: Arc<ResultSchema>) -> Self {
        let layout = Layout::new(&schema.fields);
        let polymorphic = schema.polymorphic.as_ref().map(|mapping| {
            let folded = fold_case(&mapping.discriminator);
            let envelope = schema.fields.iter().position(Field::is_envelope).unwrap_or(0);
            let discriminator = schema.fields.iter().position(|f| fold_case(&f.name) == folded).unwrap_or(0);
            let base: Vec<usize> =
                (0..schema.fields.len()).filter(|i| !schema.fields[*i].is_engine_managed()).collect();
            let base_fields: Vec<Field> = base.iter().map(|i| schema.fields[*i].clone()).collect();
            let envelopes = Envelope::new(&base_fields, &mapping.discriminator, &mapping.subtypes);
            PolymorphicRows { envelope, discriminator, base, envelopes }
        });
        Self { schema, layout, polymorphic }
    }

    /// The schema the decoder lays rows out by.
    #[must_use]
    pub fn schema(&self) -> &Arc<ResultSchema> {
        &self.schema
    }

    /// Reads one row document, the body of a `Row` frame after its request identifier.
    pub fn decode(&self, doc: &[u8]) -> Result<Row, ProtocolError> {
        self.decode_row(doc).map_err(|message| ProtocolError::body(format!("a row: {message}")))
    }

    fn decode_row(&self, doc: &[u8]) -> Decoded<Row> {
        let values = self.layout.decode(doc)?;
        let mut extension = None;
        if let Some(poly) = &self.polymorphic {
            let Value::Bytes(stored) = &values[poly.envelope] else {
                return Err("a polymorphic collection's row has a NULL Envelope".into());
            };
            let Value::String(discriminator) = &values[poly.discriminator] else {
                return Err("a polymorphic collection's row has a NULL discriminator".into());
            };
            let EnvelopeParts { extension: ext, subtype, base_length, .. } =
                poly.envelopes.read(stored, Some(discriminator))?;
            let columns = self.layout.raw(doc);
            let stored_base = poly.envelopes.base.raw(&stored[4..4 + base_length]);
            for (i, index) in poly.base.iter().enumerate() {
                if columns[*index] != stored_base[i] {
                    return Err(format!(
                        "a polymorphic row's envelope disagrees with its own column {:?}",
                        self.schema.fields[*index].name
                    ));
                }
            }
            extension = Some(Object::from_parts(Arc::clone(&subtype.extension.names), ext));
        }
        Ok(Row { names: Arc::clone(&self.layout.names), values, extension })
    }
}
