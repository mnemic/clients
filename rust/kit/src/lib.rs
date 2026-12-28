// SPDX-License-Identifier: Apache-2.0

//! Test support for the Rust client: the pinned conformance kit read from `spec/Protocol/Conformance/` when the tests
//! run, its canonical values and how decoded values compare with them, schemas and rows in the kit's form, and the
//! session scenarios with their offline replay against the protocol core (`conformance.md`). Only tests use it.

#![allow(missing_docs, clippy::missing_panics_doc, clippy::must_use_candidate)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mnemic_protocol::{
    AnnotationValue, Cancel, CommitOutcome, Connect, Connection, Decimal, DeclaredRead, Event, ExecuteMql, Failure,
    Features, Field, FieldFlags, Key, Options, Page, Param, Parameter, RequestOptions, ResultKind, ResultSchema, Row,
    ServerReport, SessionEnded, SessionParameter, Type, Value,
};
pub use serde_json::Value as Json;
use serde_json::json;

/// The pinned manual's conformance kit, `spec/Protocol/Conformance/`, found above this crate. A checkout without the
/// submodule fails the kit tests rather than skipping them.
pub fn dir() -> PathBuf {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        let candidate = dir.join("spec").join("Protocol").join("Conformance");
        if candidate.join("frames.json").is_file() {
            return candidate;
        }
        assert!(
            dir.pop(),
            "the conformance kit spec/Protocol/Conformance/ is missing: run git submodule update --init spec"
        );
    }
}

/// One kit file, parsed.
pub fn read(name: &str) -> Json {
    parse(&dir().join(name))
}

fn scenarios() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scenarios")
}

/// One file of the repository's `scenarios/`, which every client plays, parsed.
pub fn scenario_file(name: &str) -> Json {
    parse(&scenarios().join(name))
}

/// Every file of the repository's `scenarios/` but `server.json`, parsed: a `scenarios` array each.
pub fn scenario_files() -> Vec<Json> {
    let folder = scenarios();
    let mut paths: Vec<_> = std::fs::read_dir(&folder)
        .unwrap_or_else(|e| panic!("reading {}: {e}", folder.display()))
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| path.extension().is_some_and(|e| e == "json") && !path.ends_with("server.json"))
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "{} holds no scenarios", folder.display());
    paths.iter().map(|path| parse(path)).collect()
}

fn parse(path: &Path) -> Json {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parsing {}: {e}", path.display()))
}

pub fn from_hex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "odd hex {text:?}");
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex")).collect()
}

pub fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

pub fn str_of(v: &Json) -> &str {
    v.as_str().unwrap_or_else(|| panic!("{v} is no string"))
}

/// An integer written as a number or as a string of digits.
pub fn int_of(v: &Json) -> i64 {
    match v {
        Json::Number(n) => n.as_i64().unwrap_or_else(|| panic!("{n} is no i64")),
        Json::String(s) => s.parse().unwrap_or_else(|e| panic!("{s:?} is no integer: {e}")),
        other => panic!("{other} is no integer"),
    }
}

pub fn f64_of(v: &Json) -> f64 {
    str_of(v).parse().unwrap_or_else(|e| panic!("{v} is no FLOAT64: {e}"))
}

pub fn f32_of(v: &Json) -> f32 {
    str_of(v).parse().unwrap_or_else(|e| panic!("{v} is no FLOAT32: {e}"))
}

/// The parameter a canonical value of an MQL type binds as.
pub fn param_of(type_name: &str, v: &Json) -> Param {
    if v.is_null() {
        return Param::Null;
    }
    match type_name {
        "NULL" => Param::Null,
        "INT8" => Param::Int8(i8::try_from(int_of(v)).expect("INT8")),
        "INT16" => Param::Int16(i16::try_from(int_of(v)).expect("INT16")),
        "INT32" => Param::Int32(i32::try_from(int_of(v)).expect("INT32")),
        "INT64" => Param::Int64(int_of(v)),
        "FLOAT32" => Param::Float64(f64::from(f32_of(v))),
        "FLOAT64" => Param::Float64(f64_of(v)),
        "DECIMAL" => Param::Decimal(str_of(v).parse().expect("DECIMAL")),
        "BOOL" => Param::Bool(v.as_bool().expect("BOOL")),
        "GUID" => Param::Guid(str_of(v).parse().expect("GUID")),
        "DATETIME" => Param::DateTime(str_of(v).parse().expect("DATETIME")),
        "DATEONLY" => Param::DateOnly(str_of(v).parse().expect("DATEONLY")),
        "TIMEONLY" => Param::TimeOnly(str_of(v).parse().expect("TIMEONLY")),
        "STRING" => Param::String(str_of(v).to_owned()),
        "BYTES" => Param::Bytes(from_hex(str_of(v))),
        "VECTOR" => Param::Vector(v.as_array().expect("VECTOR").iter().map(f32_of).collect()),
        other => panic!("no canonical value of type {other}"),
    }
}

/// The value a decoded parameter holds, to compare it with a canonical one.
pub fn param_value(p: &Param) -> Value {
    match p {
        Param::Null => Value::Null,
        Param::String(v) => Value::String(v.clone()),
        Param::Int32(v) => Value::Int32(*v),
        Param::Int64(v) => Value::Int64(*v),
        Param::Float64(v) => Value::Float64(*v),
        Param::Bool(v) => Value::Bool(*v),
        Param::Guid(v) => Value::Guid(*v),
        Param::DateTime(v) => Value::DateTime(*v),
        Param::Bytes(v) => Value::Bytes(v.clone()),
        Param::DateOnly(v) => Value::DateOnly(*v),
        Param::TimeOnly(v) => Value::TimeOnly(*v),
        Param::Decimal(v) => Value::Decimal(*v),
        Param::Int8(v) => Value::Int8(*v),
        Param::Int16(v) => Value::Int16(*v),
        Param::Vector(v) => Value::Vector(v.clone()),
    }
}

/// Whether a decoded value is the canonical value of its type (`conformance.md#canonical-values`): floats by their
/// bits, any NaN matching any NaN; a `DECIMAL` by sign, unscaled integer and scale; a `DATETIME` by instant and offset.
pub fn same_value(t: Type, got: &Value, want: &Json) -> Result<(), String> {
    let differ = || Err(format!("got {got:?}, want {want}"));
    if want.is_null() || got.is_null() {
        return if want.is_null() && got.is_null() { Ok(()) } else { differ() };
    }
    let same = match (t, got) {
        (Type::Int8, Value::Int8(v)) => want.is_number() && i64::from(*v) == int_of(want),
        (Type::Int16, Value::Int16(v)) => want.is_number() && i64::from(*v) == int_of(want),
        (Type::Int32, Value::Int32(v)) => want.is_number() && i64::from(*v) == int_of(want),
        (Type::Int64, Value::Int64(v)) => want.is_string() && *v == int_of(want),
        (Type::Float32, Value::Float32(v)) => {
            let w = f32_of(want);
            v.to_bits() == w.to_bits() || (v.is_nan() && w.is_nan())
        }
        (Type::Float64, Value::Float64(v)) => {
            let w = f64_of(want);
            v.to_bits() == w.to_bits() || (v.is_nan() && w.is_nan())
        }
        (Type::Decimal, Value::Decimal(v)) => {
            let w: Decimal = str_of(want).parse().expect("DECIMAL");
            *v == w && v.to_string() == str_of(want)
        }
        (Type::Bool, Value::Bool(v)) => Some(*v) == want.as_bool(),
        (Type::Guid, Value::Guid(v)) => v.to_string() == str_of(want),
        (Type::DateTime, Value::DateTime(v)) => {
            let w: mnemic_protocol::DateTime = str_of(want).parse().expect("DATETIME");
            *v == w && v.to_string() == str_of(want)
        }
        (Type::DateOnly, Value::DateOnly(v)) => v.to_string() == str_of(want),
        (Type::TimeOnly, Value::TimeOnly(v)) => v.to_string() == str_of(want),
        (Type::String, Value::String(v)) => Some(v.as_str()) == want.as_str(),
        (Type::Bytes, Value::Bytes(v)) => to_hex(v) == str_of(want),
        (Type::Vector, Value::Vector(v)) => {
            let w: Vec<f32> = want.as_array().map(|a| a.iter().map(f32_of).collect()).unwrap_or_default();
            v.len() == w.len() && v.iter().zip(&w).all(|(a, b)| a.to_bits() == b.to_bits())
        }
        _ => false,
    };
    if same { Ok(()) } else { differ() }
}

/// Compares a decoded value with its canonical form, field by field and element by element.
pub fn compare_value(path: &str, field: &Field, got: &Value, want: &Json) -> Result<(), String> {
    if want.is_null() || got.is_null() {
        return if want.is_null() && got.is_null() { Ok(()) } else { Err(format!("{path}: got {got:?}, want {want}")) };
    }
    if field.is_pinned() && field.mql_type != Type::Array {
        let Value::Pinned(pin) = got else {
            return Err(format!("{path}: got {got:?}, want the pin {want}"));
        };
        same_value(field.mql_type, &pin.key().to_value(), &want["Id"]).map_err(|e| format!("{path}.Id: {e}"))?;
        if pin.revision() != int_of(&want["Revision"]) {
            return Err(format!("{path}: revision {}, want {}", pin.revision(), want["Revision"]));
        }
        return Ok(());
    }
    match field.mql_type {
        Type::Object => {
            let (Value::Object(object), Some(w)) = (got, want.as_object()) else {
                return Err(format!("{path}: got {got:?}, want an object {want}"));
            };
            if object.len() != w.len() {
                return Err(format!("{path}: {} fields {:?}, want {} {want}", object.len(), object.names(), w.len()));
            }
            for ((name, value), expected_name) in object.iter().zip(w.keys()) {
                if name != expected_name {
                    return Err(format!("{path}: the field {name} stands where the kit has {expected_name}"));
                }
                compare_value(&format!("{path}.{name}"), &field_named(field, name), value, &w[name])?;
            }
            Ok(())
        }
        Type::Array => {
            let (Value::Array(items), Some(w)) = (got, want.as_array()) else {
                return Err(format!("{path}: got {got:?}, want {want}"));
            };
            if items.len() != w.len() {
                return Err(format!("{path}: {} elements, want {}", items.len(), w.len()));
            }
            let mut element = field.element.as_deref().cloned().expect("an ARRAY has an element field");
            if field.is_pinned() {
                element.flags = FieldFlags::PINNED;
            }
            for (i, (item, want)) in items.iter().zip(w).enumerate() {
                // No element is ever NULL (`rows.md#arrays`), in a decoded row or in the kit's.
                if item.is_null() || want.is_null() {
                    return Err(format!("{path}[{i}]: got {item:?}, want {want}, and no element is ever NULL"));
                }
                compare_value(&format!("{path}[{i}]"), &element, item, want)?;
            }
            Ok(())
        }
        t => same_value(t, got, want).map_err(|e| format!("{path}: {e}")),
    }
}

/// The field `name` of an object: a nested field, or a polymorphic object's subtype field.
pub fn field_named(owner: &Field, name: &str) -> Field {
    owner
        .fields
        .iter()
        .chain(owner.subtypes.iter().flat_map(|s| s.fields.iter()))
        .find(|f| f.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("the object {} has no field {name}", owner.name))
}

/// Compares a decoded row with its canonical form, column by column, and its extension with the expected one when
/// one is given.
pub fn compare_row(schema: &ResultSchema, row: &Row, want: &Json, extension: Option<&Json>) -> Result<(), String> {
    let w = want.as_object().ok_or("a row is an object")?;
    if row.len() != w.len() {
        return Err(format!("{} columns {:?}, want {}", row.len(), row.names(), w.len()));
    }
    for (i, field) in schema.fields.iter().enumerate() {
        let expected = w.get(&field.name).ok_or_else(|| format!("the column {} is not expected", field.name))?;
        compare_value(&field.name, field, &row.values()[i], expected)?;
    }
    let Some(extension) = extension else {
        return Ok(());
    };
    match (row.extension(), extension) {
        (None, Json::Null) => Ok(()),
        (Some(ext), Json::Object(w)) => {
            if ext.len() != w.len() {
                return Err(format!("the extension {ext:?}, want {extension}"));
            }
            let subtypes = &schema.polymorphic.as_ref().ok_or("an extension without a mapping")?.subtypes;
            for (name, value) in ext.iter() {
                let field = subtypes
                    .iter()
                    .flat_map(|s| s.fields.iter())
                    .find(|f| f.name == name)
                    .ok_or_else(|| format!("the extension field {name} is in no subtype"))?;
                let expected = w.get(name).ok_or_else(|| format!("the extension field {name} is not expected"))?;
                compare_value(&format!("extension.{name}"), field, value, expected)?;
            }
            Ok(())
        }
        (got, _) => Err(format!("the extension {got:?}, want {extension}")),
    }
}

/// A field in the form `expected.schema` writes it: its name, type and nullability, and only what applies to it.
pub fn field_json(f: &Field) -> Json {
    let mut out = serde_json::Map::new();
    out.insert("name".into(), json!(f.name));
    out.insert("type".into(), json!(f.mql_type.name()));
    out.insert("nullable".into(), json!(f.is_nullable()));
    if f.is_primary_key() {
        out.insert("primaryKey".into(), json!(true));
    }
    if let Some(d) = f.dimensions {
        out.insert("dimensions".into(), json!(d));
    }
    if f.mql_type == Type::Object {
        out.insert("fields".into(), Json::Array(f.fields.iter().map(field_json).collect()));
    }
    if let Some(element) = &f.element {
        out.insert("element".into(), field_json(element));
    }
    if f.is_pinned() {
        out.insert("pinned".into(), json!(true));
    }
    if let Some(reference) = &f.reference {
        match &reference.pending_target {
            Some(name) => out.insert("targetName".into(), json!(name)),
            None => out.insert("targetId".into(), json!(reference.target_id)),
        };
    }
    if let Some(id) = f.enum_id {
        out.insert("enumId".into(), json!(id.to_string()));
    }
    if let Some(id) = f.type_id {
        out.insert("typeId".into(), json!(id.to_string()));
    }
    if let Some(computed) = &f.computed {
        out.insert("computed".into(), json!(if computed.stored { "stored" } else { "virtual" }));
    }
    if let Some(discriminator) = &f.discriminator {
        out.insert("discriminator".into(), json!(discriminator));
        out.insert("subtypes".into(), subtypes_json(&f.subtypes));
    }
    Json::Object(out)
}

fn subtypes_json(subtypes: &[mnemic_protocol::Subtype]) -> Json {
    Json::Array(
        subtypes
            .iter()
            .map(|s| json!({"value": s.value, "fields": Json::Array(s.fields.iter().map(field_json).collect())}))
            .collect(),
    )
}

/// A decoded schema in `expected.schema`'s form.
pub fn schema_json(s: &ResultSchema) -> Json {
    let mut out = serde_json::Map::new();
    out.insert("version".into(), json!(s.version));
    out.insert("fields".into(), Json::Array(s.fields.iter().map(field_json).collect()));
    if let Some(mapping) = &s.polymorphic {
        out.insert("discriminator".into(), json!(mapping.discriminator));
        out.insert("subtypes".into(), subtypes_json(&mapping.subtypes));
    }
    if let Some(sources) = &s.read_sources {
        out.insert("readSources".into(), read_sources_json(sources));
    }
    Json::Object(out)
}

fn instant(ticks: i64) -> Json {
    json!(mnemic_protocol::DateTime::from_utc_ticks(ticks).expect("an instant in range").to_string())
}

/// A schema's read sources in `expected.schema.readSources`'s form.
pub fn read_sources_json(sources: &mnemic_protocol::ReadSources) -> Json {
    use mnemic_protocol::ReadMode;
    let path = |p: &[u16]| if p.is_empty() { Json::Null } else { json!(p) };
    let reads: Vec<Json> = sources
        .reads
        .iter()
        .map(|read| {
            let mode = match read.mode {
                ReadMode::Current => "Current",
                ReadMode::AsOf => "AsOf",
                ReadMode::Range => "Range",
                ReadMode::LastPer => "LastPer",
                ReadMode::PerRow => "PerRow",
                ReadMode::Unknown => "Unknown",
            };
            let mut out = json!({"mode": mode, "collectionId": read.collection_id, "validFrom": path(&read.valid_from), "validTo": path(&read.valid_to)});
            if let Some(at) = read.at {
                out["at"] = instant(at);
            }
            if let Some((from, to)) = read.range {
                out["from"] = instant(from);
                out["to"] = instant(to);
            }
            out
        })
        .collect();
    let entries: Vec<Json> = sources
        .entries
        .iter()
        .map(|e| json!({"path": e.path, "kind": if e.computed { "Computed" } else { "Row" }, "reads": e.reads}))
        .collect();
    json!({"reads": reads, "entries": entries})
}

/// A key in the kit's form: its type and its value in canonical form.
pub fn key_json(key: &Key) -> Json {
    let value = match key {
        Key::Int8(v) => json!(v),
        Key::Int16(v) => json!(v),
        Key::Int32(v) => json!(v),
        Key::Int64(v) => json!(v.to_string()),
        Key::Guid(v) => json!(v.to_string()),
        Key::String(v) => json!(v),
        Key::Bytes(v) => json!(to_hex(v)),
    };
    json!({"type": key.mql_type().name(), "value": value})
}

/// The request options a frame's or a case's fields describe.
pub fn options_of(fields: &Json) -> RequestOptions {
    let page = fields.get("pageOffset").filter(|v| !v.is_null()).map(|offset| Page {
        offset: i32::try_from(int_of(offset)).expect("offset"),
        limit: i32::try_from(int_of(&fields["pageLimit"])).expect("limit"),
    });
    RequestOptions {
        include_total_count: fields["includeTotalCount"] == json!(true),
        read_sources: fields["readSources"] == json!(true),
        page,
        report_commit_outcome: fields.get("flags").is_some_and(|flags| int_of(flags) & 0x08 != 0),
        transaction_id: fields.get("txId").filter(|v| !v.is_null()).map(|v| str_of(v).parse().expect("txId")),
        read: fields.get("maxStalenessMs").map(|staleness| DeclaredRead {
            max_staleness_ms: u32::try_from(int_of(staleness)).expect("maxStalenessMs"),
            min_position: Some(int_of(&fields["minPosition"])).filter(|p| *p != -1),
        }),
    }
}

/// The features the client asks for by the names an entry or a scenario `requires` them by.
const FEATURES: [(&str, Features); 6] = [
    ("StatementDrained", Features::STATEMENT_DRAINED),
    ("SessionEnded", Features::SESSION_ENDED),
    ("LostTransactionRefusal", Features::LOST_TRANSACTION_REFUSAL),
    ("StatementAnnotations", Features::STATEMENT_ANNOTATIONS),
    ("ServerGroup", Features::SERVER_GROUP),
    ("ServedHere", Features::SERVED_HERE),
];

/// Whether the client asks for every feature an entry or a scenario requires; a name it does not know is one it does not
/// ask for, whose entry a client passes over (`conformance.md`).
pub fn asked_for(entry: &Json) -> bool {
    entry["requires"].as_array().is_none_or(|names| {
        names.iter().all(|name| {
            FEATURES.iter().any(|(known, feature)| {
                *known == str_of(name) && Features::READ.with(Features::SERVED_HERE).contains(*feature)
            })
        })
    })
}

/// What a `Connect`'s fields ask for and give, its session parameters in another order, since the client orders them.
pub fn connect_of(fields: &Json) -> Connect {
    let features = fields.get("features").map_or(0, |f| u32::try_from(int_of(f)).expect("features"));
    let given = fields.get("parameters").and_then(Json::as_array).into_iter().flatten().rev();
    let parameters = given
        .map(|p| SessionParameter {
            name: str_of(&p["name"]).to_owned(),
            value: str_of(&p["value"]).to_owned(),
            optional: int_of(&p["flags"]) == 1,
        })
        .collect();
    Connect {
        features: Features::from_bits(features),
        parameters,
        ..Connect::new(str_of(&fields["dbName"]), str_of(&fields["user"]), str_of(&fields["password"]))
    }
}

/// A report as `frames.json` lists its fields.
pub fn report_json(report: &ServerReport) -> Json {
    let index = |at: Option<usize>| at.unwrap_or(255);
    let servers: Vec<Json> = report
        .servers
        .iter()
        .map(|s| json!({"id": s.id, "host": s.host, "port": s.port, "fingerprint": s.fingerprint.map(|f| to_hex(&f))}))
        .collect();
    json!({
        "groupId": report.group.to_string(), "instance": to_hex(&report.instance), "number": report.number.to_string(),
        "epoch": report.epoch.to_string(), "revision": to_hex(&report.revision), "flags": report.flags.bits(),
        "stalenessMs": report.staleness_ms.unwrap_or(u32::MAX), "reason": report.reason, "self": index(report.own),
        "writable": index(report.writable), "servers": servers,
    })
}

/// A `StatementAnnotations`' values as `frames.json` lists them: each its name, its type and its value.
pub fn annotations_json(annotations: &[(String, AnnotationValue)]) -> Vec<Json> {
    let typed = |value: &AnnotationValue| match value {
        AnnotationValue::Text(text) => ("STRING", json!(text)),
        AnnotationValue::Int(int) => ("INT64", json!(int.to_string())),
        AnnotationValue::Bool(flag) => ("BOOL", json!(flag)),
    };
    let entry = |(name, value): &(String, AnnotationValue)| {
        let (kind, value) = typed(value);
        json!({"name": name, "type": kind, "value": value})
    };
    annotations.iter().map(entry).collect()
}

/// The parameters a list of `name`, `type` and `value` entries binds.
pub fn parameters_of(list: &Json) -> Vec<Parameter> {
    list.as_array()
        .map(|items| {
            items
                .iter()
                .map(|p| Parameter::new(str_of(&p["name"]), param_of(str_of(&p["type"]), &p["value"])))
                .collect()
        })
        .unwrap_or_default()
}

/// The `ExecuteMql` a frame's fields describe, its parameters bound from their canonical values.
pub fn execute_of(fields: &Json) -> ExecuteMql {
    let request = ExecuteMql {
        mql: str_of(&fields["mql"]).to_owned(),
        parameters: parameters_of(&fields["parameters"]),
        options: options_of(fields),
    };
    if let Some(flags) = fields.get("flags") {
        assert_eq!(i64::from(request.options.flags()), int_of(flags), "the options and the flags disagree");
    }
    request
}

/// One step of a session scenario.
#[derive(Clone, Debug)]
pub enum StepKind {
    /// A frame the client writes; `raw` marks bytes no conforming client writes.
    Send { frame: Json, raw: bool },
    /// Bytes the server writes.
    Receive(Json),
    /// An outcome the client has reached.
    Expect(Json),
    /// `client` or `server` ends its side.
    Close(String),
}

#[derive(Clone, Debug)]
pub struct Step {
    pub connection: u32,
    pub kind: StepKind,
}

#[derive(Clone, Debug)]
pub struct Scenario {
    pub name: String,
    pub kind: String,
    pub gate: Option<String>,
    /// Whether the client asks for every feature the scenario requires.
    pub asked_for: bool,
    pub varies: Vec<String>,
    pub steps: Vec<Step>,
}

impl Scenario {
    pub fn has_raw_step(&self) -> bool {
        self.steps.iter().any(|s| matches!(s.kind, StepKind::Send { raw: true, .. }))
    }
}

/// The bytes a step's frame writes: the whole frame, or the bytes that are not one.
pub fn wire(frame: &Json) -> Vec<u8> {
    frame.get("frame").and_then(Json::as_str).map_or_else(|| from_hex(str_of(&frame["bytes"])), from_hex)
}

/// `sessions.json`: its setup and its scenarios.
pub fn sessions() -> (Json, Vec<Scenario>) {
    let kit = read("sessions.json");
    let scenarios = kit["scenarios"].as_array().expect("scenarios").iter().map(scenario_of).collect();
    (kit["setup"].clone(), scenarios)
}

fn scenario_of(s: &Json) -> Scenario {
    let steps = s["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .map(|step| {
            let connection = step.get("connection").map_or(1, |c| u32::try_from(int_of(c)).expect("connection"));
            let kind = if let Some(send) = step.get("send") {
                StepKind::Send { frame: send.clone(), raw: step.get("raw") == Some(&json!(true)) }
            } else if let Some(receive) = step.get("receive") {
                StepKind::Receive(receive.clone())
            } else if let Some(expect) = step.get("expect") {
                StepKind::Expect(expect.clone())
            } else {
                StepKind::Close(str_of(&step["close"]).to_owned())
            };
            Step { connection, kind }
        })
        .collect();
    Scenario {
        name: str_of(&s["name"]).to_owned(),
        kind: str_of(&s["kind"]).to_owned(),
        gate: s.get("gate").and_then(Json::as_str).map(str::to_owned),
        asked_for: asked_for(s),
        varies: s["varies"].as_array().map(|v| v.iter().map(|p| str_of(p).to_owned()).collect()).unwrap_or_default(),
        steps,
    }
}

/// An outcome a connection reached; for rows, the decoded rows and their schema, which compare type by type.
#[derive(Clone, Debug)]
pub struct Reached {
    pub connection: u32,
    pub json: Json,
    pub rows: Option<(Arc<ResultSchema>, Vec<Row>)>,
}

/// Turns one connection's events into the kit's outcomes (`conformance.md#outcomes`), collecting each answer's rows
/// until its end.
#[derive(Default)]
pub struct Recorder {
    rows: HashMap<u32, (Arc<ResultSchema>, Vec<Row>)>,
    /// The values of a `StatementAnnotations`, until the answer it came before.
    annotations: HashMap<u32, Json>,
    /// Whether the core sent a `Connect` on its own in place of a refused one, which the next send step is.
    repeated: bool,
}

impl Recorder {
    /// The outcome an event amounts to, with the values that came before it when it is an answer's.
    pub fn outcome(&mut self, connection: u32, event: Event) -> Option<Reached> {
        let mut reached = self.reached(connection, event)?;
        if reached.json.get("sessionState").is_some()
            && let Some(annotations) = u32::try_from(reached.json["answer"].as_u64().unwrap_or(0))
                .ok()
                .and_then(|id| self.annotations.remove(&id))
        {
            reached.json["annotations"] = annotations;
        }
        Some(reached)
    }

    #[allow(clippy::too_many_lines)]
    fn reached(&mut self, connection: u32, event: Event) -> Option<Reached> {
        let reached = |json: Json| Some(Reached { connection, json, rows: None });
        match event {
            Event::ConnectOk(ok) => {
                let mut out = json!({
                    "answer": ok.request_id, "result": "connected", "schemaLevel": ok.schema_level,
                    "serverVersion": ok.server_version,
                });
                if let Some(report) = &ok.report {
                    out["serverGroup"] = report_json(report);
                }
                reached(out)
            }
            Event::ServerGroup(report) => {
                let mut out = report_json(&report);
                out["pushed"] = json!("ServerGroup");
                reached(out)
            }
            Event::ResetOk(ok) => {
                reached(json!({"answer": ok.request_id, "result": "reset", "schemaLevel": ok.schema_level}))
            }
            Event::Schema { request_id, schema } => {
                self.rows.insert(request_id, (schema, Vec::new()));
                None
            }
            Event::Row { request_id, row, .. } => {
                if let Some((_, rows)) = self.rows.get_mut(&request_id) {
                    rows.push(row);
                }
                None
            }
            Event::ConnectRepeated { .. } => {
                self.repeated = true;
                None
            }
            Event::Annotations(annotated) => {
                let by_name = annotations_json(&annotated.annotations)
                    .into_iter()
                    .map(|a| (str_of(&a["name"]).to_owned(), json!({"type": a["type"], "value": a["value"]})))
                    .collect();
                self.annotations.insert(annotated.request_id, Json::Object(by_name));
                None
            }
            Event::ResultEnd { end, cancelled } => {
                let answer = self.rows.remove(&end.request_id);
                if cancelled {
                    return reached(json!({
                        "answer": end.request_id, "result": "cancelled", "sessionState": end.session_state.bits(),
                    }));
                }
                let mut out =
                    json!({"answer": end.request_id, "result": "rows", "sessionState": end.session_state.bits()});
                if end.total_count != -1 {
                    out["totalCount"] = json!(end.total_count.to_string());
                }
                Some(Reached { connection, json: out, rows: answer })
            }
            Event::MqlOk(ok) => {
                let kind = match ok.result_kind {
                    ResultKind::Affected => 1,
                    ResultKind::Done => 2,
                };
                let mut out = json!({
                    "answer": ok.request_id, "result": "ok", "sessionState": ok.session_state.bits(),
                    "resultKind": kind, "affectedCount": ok.affected_count.to_string(),
                });
                if let Some(tx) = ok.transaction_id {
                    out["txId"] = json!(tx.to_string());
                }
                if let Some(sub) = ok.subscription {
                    out["subscriptionId"] = json!(sub.id);
                    out["subscriptionKind"] = json!(sub.kind.as_byte());
                }
                reached(out)
            }
            Event::Error { frame, cancelled } => {
                if cancelled {
                    return reached(json!({
                        "answer": frame.request_id, "result": "cancelled", "sessionState": frame.session_state.bits(),
                    }));
                }
                reached(json!({
                    "answer": frame.request_id, "result": "error", "sessionState": frame.session_state.bits(),
                    "errorClass": frame.class.as_byte(), "code": frame.code,
                }))
            }
            Event::RequestFailed { request_id, failure, written } => {
                self.rows.remove(&request_id);
                match failure {
                    Failure::Terminated(error) | Failure::Ended(SessionEnded { error, .. }) => reached(json!({
                        "answer": request_id, "result": "error", "errorClass": error.class().as_byte(),
                        "code": error.code(),
                    })),
                    _ if written => reached(json!({"answer": request_id, "result": "unknown"})),
                    _ => reached(json!({"answer": request_id, "result": "not-sent"})),
                }
            }
            Event::Pong(pong) => reached(json!({"pong": to_hex(&pong.echo)})),
            Event::Change(n) => {
                let (source_collection, source_key) = match &n.source {
                    Some((collection, key)) => (json!(collection), key_json(key)),
                    None => (Json::Null, Json::Null),
                };
                reached(json!({
                    "pushed": "ChangeNotification", "subscriptionId": n.subscription_id, "collection": n.collection,
                    "key": key_json(&n.key), "changeType": n.change_type.as_str(),
                    "timestamp": n.timestamp.to_string(), "sourceCollection": source_collection,
                    "sourceKey": source_key,
                }))
            }
            Event::Plugin(n) => reached(json!({
                "pushed": "PluginNotification", "subscriptionId": n.subscription_id,
                "pluginId": n.plugin_id.to_string(), "channel": n.channel, "payload": to_hex(&n.payload),
            })),
            Event::SubscriptionEnded(e) => reached(json!({
                "pushed": "SubscriptionEnded", "subscriptionId": e.subscription_id,
                "errorClass": e.error.class().as_byte(), "code": e.error.code(),
            })),
            Event::SchemaChanged(c) => reached(json!({"pushed": "SchemaChanged", "schemaLevel": c.schema_level})),
            Event::SessionTerminated(t) => reached(json!({
                "terminated": true, "errorClass": t.error.class().as_byte(), "code": t.error.code(),
            })),
            Event::SessionEnded(e) => reached(json!({
                "terminated": true, "errorClass": e.error.class().as_byte(), "code": e.error.code(), "reason": e.reason,
            })),
            Event::Faulted(fault) => reached(json!({"fault": fault.category().as_str()})),
            Event::StreamEnded => reached(json!({"closed": true})),
            Event::Closed(_) => reached(json!({"closes": true})),
            Event::RouteDropped { .. } => None,
        }
    }
}

/// Whether a reached outcome is an expected one: the same JSON, rows compared type by type by their schema.
fn matches(reached: &Reached, connection: u32, expected: &Json) -> bool {
    if reached.connection != connection {
        return false;
    }
    let Some((schema, rows)) = &reached.rows else {
        return reached.json == *expected;
    };
    let mut header = expected.clone();
    let Some(want_rows) = header.as_object_mut().and_then(|o| o.remove("rows")) else {
        return false;
    };
    let want_rows = want_rows.as_array().cloned().unwrap_or_default();
    reached.json == header
        && rows.len() == want_rows.len()
        && rows.iter().zip(&want_rows).all(|(row, want)| compare_row(schema, row, want, None).is_ok())
}

fn compare(after: &str, reached: &mut Vec<Reached>, expected: &mut Vec<(u32, Json)>) -> Result<(), String> {
    let mut unmatched = Vec::new();
    for (connection, want) in expected.drain(..) {
        if let Some(at) = reached.iter().position(|r| matches(r, connection, &want)) {
            reached.remove(at);
        } else {
            unmatched.push(format!("connection {connection}: {want}"));
        }
    }
    if !unmatched.is_empty() || !reached.is_empty() {
        let extra: Vec<String> = reached.iter().map(|r| format!("connection {}: {}", r.connection, r.json)).collect();
        return Err(format!("the outcomes after {after}:\n  missing {unmatched:?}\n  extra   {extra:?}"));
    }
    Ok(())
}

/// Runs on a core the command a send step's fields describe, reporting whether it wrote a frame.
fn issue(core: &mut Connection, frame: &Json) -> Result<bool, String> {
    let fields = &frame["fields"];
    let opcode = int_of(&frame["opcode"]);
    let result = match opcode {
        0x60 | 0x63 => core.connect(&connect_of(fields)).map(|_| true),
        0x61 => core.reset().map(|_| true),
        0xA0 => core.execute(&execute_of(fields)).map(|_| true),
        0x62 => {
            core.cancel(u32::try_from(int_of(&fields["targetRequestId"])).expect("target")).map(|c| c == Cancel::Sent)
        }
        0x70 => core.ping(&from_hex(str_of(&fields["payload"]))).map(|()| true),
        other => return Err(format!("no command writes a frame of opcode {other}")),
    };
    result.map_err(|e| format!("the command of opcode {opcode} failed: {e}"))
}

/// Replays a scenario without a raw step against the protocol core, one core per connection: each send step issued
/// as the command its fields describe and its frame compared byte for byte, each receive handed to the core, each
/// close ended, and after each step the outcomes the core reports compared with the expect steps that follow it, in
/// any order. It returns the send steps the client never issues, which only a `CancelRequest` for no request
/// awaiting its answer may be.
pub fn replay_offline(scenario: &Scenario) -> Result<Vec<usize>, String> {
    struct Conn {
        core: Connection,
        recorder: Recorder,
        ended: bool,
    }
    let mut connections: HashMap<u32, Conn> = HashMap::new();
    let mut reached = Vec::new();
    let mut expected = Vec::new();
    let mut not_issued = Vec::new();
    let mut after = "the start".to_owned();
    for (index, step) in scenario.steps.iter().enumerate() {
        if let StepKind::Expect(want) = &step.kind {
            expected.push((step.connection, want.clone()));
            continue;
        }
        compare(&after, &mut reached, &mut expected)?;
        after = format!("step {index}");
        let c = connections.entry(step.connection).or_insert_with(|| Conn {
            core: Connection::new(Options::default()),
            recorder: Recorder::default(),
            ended: false,
        });
        match &step.kind {
            StepKind::Send { frame, .. } => {
                // The Connect the core sent on its own in place of a refused one is written, not issued.
                let repeated = std::mem::take(&mut c.recorder.repeated);
                if !repeated {
                    c.core.take_outgoing();
                }
                if repeated || issue(&mut c.core, frame)? {
                    let got = to_hex(&c.core.take_outgoing());
                    let want = to_hex(&wire(frame));
                    if got != want {
                        return Err(format!("step {index} writes\n {got}\nwant\n {want}"));
                    }
                } else {
                    not_issued.push(index);
                }
            }
            StepKind::Receive(frame) => c.core.receive(&wire(frame)),
            StepKind::Close(side) if side == "server" => c.core.receive_end(),
            StepKind::Close(_) => {
                c.core.close(None);
                c.ended = true;
            }
            StepKind::Expect(_) => unreachable!("expect steps are collected above"),
        }
        let events = c.core.take_events();
        if c.ended {
            continue;
        }
        for event in events {
            if let Some(outcome) = c.recorder.outcome(step.connection, event) {
                reached.push(outcome);
            }
        }
    }
    compare(&after, &mut reached, &mut expected)?;
    Ok(not_issued)
}

/// A server frame's fields in `frames.json`'s form; `connect_ok` tells a Connect-Ok from a Reset-Ok, and
/// `asked_outcome` whether an Error answers a request that asked for its commit's outcome.
#[allow(clippy::too_many_lines)]
pub fn server_fields(opcode: u8, payload: &[u8], connect_ok: bool, asked_outcome: bool) -> Result<Json, String> {
    use mnemic_protocol::{
        ChangeNotification, ConnectOk, ErrorFrame, MqlOk, PluginNotification, Pong, ResetOk, ResultEnd, SchemaChanged,
        SessionTerminated, StatementAnnotations, SubscriptionEnded,
    };
    let e = |e: mnemic_protocol::ProtocolError| e.to_string();
    let request_id = || -> Result<u32, String> {
        payload.get(..4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes).ok_or_else(|| "short".to_owned())
    };
    Ok(match opcode {
        0x80 if connect_ok => {
            let f = ConnectOk::parse(payload, true).map_err(e)?;
            let mut fields = json!({
                "requestId": f.request_id, "schemaLevel": f.schema_level, "protocolVersion": f.protocol_version,
                "serverVersion": f.server_version,
            });
            if let Some(report) = &f.report {
                fields["serverGroup"] = report_json(report);
            }
            fields
        }
        0x80 => {
            let f = ResetOk::parse(payload).map_err(e)?;
            json!({"requestId": f.request_id, "schemaLevel": f.schema_level})
        }
        0x81 => {
            let f = ErrorFrame::parse(payload, asked_outcome).map_err(e)?;
            let mut fields = json!({
                "requestId": f.request_id, "sessionState": f.session_state.bits(), "message": f.message,
                "errorClass": f.class.as_byte(), "code": f.code,
            });
            if let Some(commit) = f.commit {
                let (outcome, transaction) = match commit {
                    CommitOutcome::Known => (0, None),
                    CommitOutcome::InDoubt(transaction) => (1, Some(transaction.to_string())),
                };
                fields["outcome"] = json!(outcome);
                fields["txId"] = json!(transaction);
            }
            fields
        }
        0xA2 => {
            let f = ResultEnd::parse(payload).map_err(e)?;
            json!({
                "requestId": f.request_id, "sessionState": f.session_state.bits(),
                "statementOutcome": f.statement_outcome, "totalCount": f.total_count.to_string(),
            })
        }
        0xA3 => {
            let f = MqlOk::parse(payload).map_err(e)?;
            let kind = match f.result_kind {
                ResultKind::Affected => 1,
                ResultKind::Done => 2,
            };
            json!({
                "requestId": f.request_id, "sessionState": f.session_state.bits(), "resultKind": kind,
                "affectedCount": f.affected_count.to_string(), "message": f.message,
                "txId": f.transaction_id.map(|t| t.to_string()),
                "subscriptionId": f.subscription.as_ref().map(|s| s.id.clone()),
                "subscriptionKind": f.subscription.as_ref().map(|s| s.kind.as_byte()),
            })
        }
        0x71 => json!({"echo": to_hex(&Pong::parse(payload).map_err(e)?.echo)}),
        0x72 => {
            let f = ChangeNotification::parse(payload).map_err(e)?;
            let (source_collection, source_key) = match &f.source {
                Some((collection, key)) => (json!(collection), key_json(key)),
                None => (Json::Null, Json::Null),
            };
            json!({
                "subscriptionId": f.subscription_id, "collection": f.collection, "key": key_json(&f.key),
                "changeType": f.change_type.as_str(), "timestamp": f.timestamp.to_string(),
                "sourceCollection": source_collection, "sourceKey": source_key,
            })
        }
        0x73 => json!({"schemaLevel": SchemaChanged::parse(payload).map_err(e)?.schema_level}),
        0x74 => {
            let f = PluginNotification::parse(payload).map_err(e)?;
            json!({
                "subscriptionId": f.subscription_id, "pluginId": f.plugin_id.to_string(), "channel": f.channel,
                "payload": to_hex(&f.payload),
            })
        }
        0x76 => {
            let f = SubscriptionEnded::parse(payload).map_err(e)?;
            json!({
                "subscriptionId": f.subscription_id, "message": f.error.message(),
                "errorClass": f.error.class().as_byte(), "code": f.error.code(),
            })
        }
        0x75 => {
            let f = SessionTerminated::parse(payload).map_err(e)?;
            json!({"message": f.error.message(), "errorClass": f.error.class().as_byte(), "code": f.error.code()})
        }
        0x78 => report_json(&ServerReport::parse(payload).map_err(e)?),
        0x77 => {
            let f = SessionEnded::parse(payload).map_err(e)?;
            json!({
                "reason": f.reason, "message": f.error.message(), "errorClass": f.error.class().as_byte(),
                "code": f.error.code(),
            })
        }
        0xA6 => {
            let f = StatementAnnotations::parse(payload).map_err(e)?;
            json!({"requestId": f.request_id, "annotations": annotations_json(&f.annotations)})
        }
        0xA5 => json!({"requestId": request_id()?, "schema": to_hex(&payload[4..])}),
        0xA4 => json!({"requestId": request_id()?, "row": to_hex(&payload[4..])}),
        other => return Err(format!("no server frame has the opcode {other}")),
    })
}
