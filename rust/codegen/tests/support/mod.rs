// SPDX-License-Identifier: Apache-2.0

//! The catalogs the generator tests with, read from their saved JSON form: the recorded catalog every client's
//! generator tests with, and the Rust generator's own catalog of odd names, which its live test records.

#![allow(dead_code, unreachable_pub)]

use std::path::{Path, PathBuf};

use mnemic_codegen::catalog::{Catalog, Collection, Enum, EnumValue, Field, NamedType};
use serde_json::{Value as Json, json};

/// The repository's recorded catalog, `python/tests/data/codegen_catalog.json`, which the other generators read too.
pub fn recorded() -> Catalog {
    read_catalog(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../python/tests/data/codegen_catalog.json"))
}

/// Where the catalog of odd names is saved: `codegen/tests/data/odd_names_catalog.json`, which the live test
/// `odd_names_generate_a_file_that_compiles` writes anew with `MNEMIC_UPDATE_GOLDEN=1`.
pub fn odd_names_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../codegen/tests/data/odd_names_catalog.json")
}

/// The catalog of odd names, which no comment or identifier holds as written: names holding every line break and a
/// character that turns the text's direction, of an enum and its member, a named type, collections, a polymorphic
/// collection and its subtype, nested, array and polymorphic objects and a referenced collection; and names of letters
/// and digits no identifier holds, or holds only with a lint's warning, compatibility characters and a lower-case
/// letter without an upper case among them.
pub fn odd_names() -> Catalog {
    read_catalog(&odd_names_path())
}

/// Saves a catalog in the form [`read_catalog`] reads, the recorded catalog's.
pub fn write_catalog(path: &Path, catalog: &Catalog) {
    let fields = |fields: &[Field]| -> Json {
        fields
            .iter()
            .map(|f| {
                json!({
                    "FieldPath": f.field_path,
                    "SubType": f.sub_type,
                    "FieldName": f.field_name,
                    "FieldType": f.field_type,
                    "IsNullable": f.is_nullable,
                    "IsPrimaryKey": f.is_primary_key,
                    "EnumName": f.enum_name,
                    "TypeName": f.type_name,
                    "ArrayElementType": f.array_element_type,
                    "ArrayDimensions": f.array_dimensions,
                    "VectorDimensions": f.vector_dimensions,
                    "IsPolymorphic": f.is_polymorphic,
                    "DiscriminatorFieldName": f.discriminator_field_name,
                    "SubTypes": f.sub_types,
                    "ReferencedCollection": f.referenced_collection,
                    "IsPinned": f.is_pinned,
                    "IsComputed": f.is_computed,
                    "IsStoredComputed": f.is_stored_computed,
                    "DefaultValue": f.default_value,
                })
            })
            .collect()
    };
    let saved = json!({
        "serverVersion": catalog.server_version,
        "database": catalog.database,
        "schemaLevel": catalog.schema_level,
        "collections": catalog.collections.iter().map(|c| json!({
            "Name": c.name,
            "PrimaryKey": c.primary_key,
            "IsTemporal": c.is_temporal,
            "Discriminator": c.discriminator,
            "SubTypes": c.sub_types,
            "Fields": fields(&c.fields),
        })).collect::<Vec<_>>(),
        "enums": catalog.enums.iter().map(|e| json!({
            "Name": e.name,
            "UnderlyingType": e.underlying_type,
            "Values": e.values.iter().map(|v| json!({"Value": v.value, "Description": v.description})).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "types": catalog.types.iter().map(|t| json!({"Name": t.name, "Fields": fields(&t.fields)})).collect::<Vec<_>>(),
    });
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        serde_json::to_string_pretty(&saved).unwrap()
            + "
",
    )
    .unwrap();
}

/// A catalog saved as JSON, in the recorded catalog's form.
pub fn read_catalog(path: &Path) -> Catalog {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let json: Json = serde_json::from_str(&text).unwrap();
    let mut catalog = Catalog {
        server_version: json["serverVersion"].as_str().unwrap().to_owned(),
        database: json["database"].as_str().unwrap().to_owned(),
        schema_level: i32::try_from(json["schemaLevel"].as_i64().unwrap()).unwrap(),
        collections: json["collections"].as_array().unwrap().iter().map(collection).collect(),
        enums: json["enums"].as_array().unwrap().iter().map(enumeration).collect(),
        types: json["types"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| NamedType { name: text_of(&t["Name"]), fields: fields(&t["Fields"]) })
            .collect(),
    };
    catalog.sort();
    catalog
}

fn text_of(v: &Json) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn optional(v: &Json) -> Option<String> {
    v.as_str().map(str::to_owned)
}

fn texts(v: &Json) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(Json::as_str).map(str::to_owned).collect()).unwrap_or_default()
}

fn collection(c: &Json) -> Collection {
    Collection {
        name: text_of(&c["Name"]),
        primary_key: text_of(&c["PrimaryKey"]),
        is_temporal: c["IsTemporal"].as_bool().unwrap_or_default(),
        discriminator: optional(&c["Discriminator"]),
        sub_types: texts(&c["SubTypes"]),
        fields: fields(&c["Fields"]),
    }
}

fn enumeration(e: &Json) -> Enum {
    Enum {
        name: text_of(&e["Name"]),
        underlying_type: text_of(&e["UnderlyingType"]),
        values: e["Values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| EnumValue { value: text_of(&v["Value"]), description: text_of(&v["Description"]) })
            .collect(),
    }
}

fn fields(v: &Json) -> Vec<Field> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|f| Field {
            field_path: text_of(&f["FieldPath"]),
            sub_type: optional(&f["SubType"]),
            field_name: text_of(&f["FieldName"]),
            field_type: text_of(&f["FieldType"]),
            is_nullable: f["IsNullable"].as_bool().unwrap_or_default(),
            is_primary_key: f["IsPrimaryKey"].as_bool().unwrap_or_default(),
            enum_name: optional(&f["EnumName"]),
            type_name: optional(&f["TypeName"]),
            array_element_type: optional(&f["ArrayElementType"]),
            array_dimensions: f["ArrayDimensions"].as_i64(),
            vector_dimensions: f["VectorDimensions"].as_i64(),
            is_polymorphic: f["IsPolymorphic"].as_bool().unwrap_or_default(),
            discriminator_field_name: optional(&f["DiscriminatorFieldName"]),
            sub_types: texts(&f["SubTypes"]),
            referenced_collection: optional(&f["ReferencedCollection"]),
            is_pinned: f["IsPinned"].as_bool().unwrap_or_default(),
            is_computed: f["IsComputed"].as_bool().unwrap_or_default(),
            is_stored_computed: f["IsStoredComputed"].as_bool().unwrap_or_default(),
            default_value: optional(&f["DefaultValue"]),
        })
        .collect()
}
