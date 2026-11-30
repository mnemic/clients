// SPDX-License-Identifier: Apache-2.0

//! The Rust source of a catalog (`conventions.md#code-generation`): a struct per row shape with the client's exact
//! types, read through `#[derive(mnemic::FromRow)]` and `#[derive(mnemic::FromObject)]`; enums with their members'
//! values; a polymorphic collection's rows and a polymorphic field's values as an enum with one variant struct per
//! subtype, which derives its decode by the discriminator as an application's own enum does; and a descriptor per
//! collection with its fields' bracketed names.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use mnemic_protocol::{fold_case, same_name};

use crate::Error;
use crate::catalog::{Catalog, Collection, Enum, Field, NamedType};
use crate::names::{Table, comment_text, const_ident, doc_code, field_ident, parse_name, type_ident, type_of};

/// What [`generate`] writes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// The namespaces to generate: their collections, enums and named types.
    pub namespaces: Vec<String>,
    /// The collections to generate, with the enums and named types they use. Without either list, every collection
    /// outside `[Mnemic]` is generated.
    pub collections: Vec<String>,
}

const SYSTEM_NAMESPACE: &str = "Mnemic";
const DISCRIMINATOR_DOC: &str = "The subtype's name, as the schema declares it.";

/// The type names no generated type takes: `Self`, a keyword no identifier can be, and the standard prelude's types
/// the generated fields name unqualified, which a type of the same name would shadow throughout the file. A catalog
/// type named so takes a number, as `[Option]` is `Option2`.
const RESERVED_TYPES: [&str; 4] = ["Option", "Self", "String", "Vec"];

fn scalar(mql: &str) -> Option<&'static str> {
    Some(match mql {
        "BOOL" => "bool",
        "INT8" => "i8",
        "INT16" => "i16",
        "INT32" => "i32",
        "INT64" => "i64",
        "FLOAT32" => "f32",
        "FLOAT64" => "f64",
        "DECIMAL" => "mnemic::Decimal",
        "GUID" => "mnemic::Uuid",
        "DATETIME" => "mnemic::DateTime",
        "DATEONLY" => "mnemic::DateOnly",
        "TIMEONLY" => "mnemic::TimeOnly",
        "STRING" => "String",
        "BYTES" => "Vec<u8>",
        "VECTOR" => "Vec<f32>",
        _ => return None,
    })
}

/// One field of a collection or a named type, with the fields beneath it and those its subtypes add.
#[derive(Clone, Debug)]
struct Node {
    field: Field,
    children: Vec<Node>,
    extensions: Vec<(String, Vec<Node>)>,
}

impl Node {
    fn dimensions(&self) -> usize {
        if self.field.field_type != "ARRAY" {
            return 0;
        }
        usize::try_from(self.field.array_dimensions.unwrap_or(1).max(1)).unwrap_or(1)
    }

    fn innermost(&self) -> Result<&str, Error> {
        if self.field.field_type == "ARRAY" {
            return self.field.array_element_type.as_deref().ok_or_else(|| {
                Error::new(format!("the catalog gives the array {} no element type", self.field.field_path))
            });
        }
        Ok(&self.field.field_type)
    }
}

/// The fields each subtype adds, by its name.
type Extensions = Vec<(String, Vec<Node>)>;

/// A node while the tree is being built: its field, its children and subtype fields by index, and the names and paths
/// of both with the subtype that owns each, since a model names each column once.
#[derive(Default)]
struct Building {
    node: Option<Node>,
    children: Vec<usize>,
    extensions: Vec<(String, Vec<usize>)>,
    names: Vec<(String, String, Option<String>)>,
}

impl Building {
    /// Takes the name of a field of this level, refusing one that a field of the same struct already has as MQL
    /// compares names: a field every subtype has and any other, or two of one subtype's own; two subtypes' own fields
    /// belong to two structs (`conventions.md#decoding-rows-into-models`).
    fn name(&mut self, field: &Field, owner: &str) -> Result<(), Error> {
        let clash = self.names.iter().find(|(name, _, subtype)| {
            same_name(name, &field.field_name)
                && match (subtype, &field.sub_type) {
                    (Some(a), Some(b)) => same_name(a, b),
                    _ => true,
                }
        });
        if let Some((_, path, _)) = clash {
            return Err(Error::new(format!(
                "{owner}: the fields {path:?} and {:?} are one name as MQL compares names, which a model names once",
                field.field_path
            )));
        }
        self.names.push((field.field_name.clone(), field.field_path.clone(), field.sub_type.clone()));
        Ok(())
    }
}

fn assemble(index: usize, built: &mut [Building]) -> Node {
    let children = std::mem::take(&mut built[index].children);
    let extensions = std::mem::take(&mut built[index].extensions);
    let mut node = built[index].node.take().unwrap_or_else(|| unreachable!("each node is assembled once"));
    node.children = children.into_iter().map(|c| assemble(c, built)).collect();
    node.extensions = assemble_extensions(extensions, built);
    node
}

fn assemble_extensions(extensions: Vec<(String, Vec<usize>)>, built: &mut [Building]) -> Extensions {
    extensions.into_iter().map(|(s, list)| (s, list.into_iter().map(|c| assemble(c, built)).collect())).collect()
}

/// Reads a flat `Fields` list into its top-level fields and the fields each subtype adds: `Address.City` is a field
/// of `Address`, `Lines[].Sku` of `Lines`'s object elements and `Groups[][].Name` of `Groups`'s, and an entry with a
/// `SubType` belongs to that subtype.
fn field_tree(fields: &[Field], owner: &str) -> Result<(Vec<Node>, Extensions), Error> {
    let mut built: Vec<Building> = Vec::new();
    let mut by_path: HashMap<String, usize> = HashMap::new();
    let mut top = Building::default();
    for field in fields {
        let parent = if field.field_path == field.field_name {
            None
        } else {
            let suffix = format!(".{}", field.field_name);
            let mut prefix = field.field_path.strip_suffix(&suffix).ok_or_else(|| {
                Error::new(format!(
                    "{owner}: the field path {:?} does not end with its name {:?}",
                    field.field_path, field.field_name
                ))
            })?;
            while let Some(shorter) = prefix.strip_suffix("[]") {
                prefix = shorter;
            }
            Some(*by_path.get(prefix).ok_or_else(|| {
                Error::new(format!("{owner}: the field {:?} follows no field {prefix:?}", field.field_path))
            })?)
        };
        let index = built.len();
        built.push(Building {
            node: Some(Node { field: field.clone(), children: Vec::new(), extensions: Vec::new() }),
            ..Building::default()
        });
        by_path.insert(field.field_path.clone(), index);
        let holder = match parent {
            Some(p) => &mut built[p],
            None => &mut top,
        };
        holder.name(field, owner)?;
        match &field.sub_type {
            None => holder.children.push(index),
            Some(subtype) => match holder.extensions.iter_mut().find(|(s, _)| same_name(s, subtype)) {
                Some((_, list)) => list.push(index),
                None => holder.extensions.push((subtype.clone(), vec![index])),
            },
        }
    }
    let roots: Vec<Node> = top.children.iter().map(|&c| assemble(c, &mut built)).collect();
    let extensions = assemble_extensions(top.extensions, &mut built);
    Ok((roots, extensions))
}

/// A field's declaration in a struct.
#[derive(Clone, Debug)]
struct Member {
    ident: String,
    column: String,
    ty: String,
    array: usize,
    docs: Vec<String>,
    engine: bool,
}

struct Generator<'c> {
    collections: HashMap<String, &'c Collection>,
    enums: HashMap<String, &'c Enum>,
    types: HashMap<String, &'c NamedType>,
    names: Table,
    enum_types: HashMap<String, String>,
    named_types: HashMap<String, String>,
    out: String,
    pending: Vec<String>,
}

/// The Rust source of a catalog's selected collections, enums and named types, as rustfmt formats it. The same
/// catalog and options give the same bytes: every entity in the order of its name, every field in catalog order,
/// and a header naming the server's release, the database and its schema level, with no time.
pub fn generate(catalog: &Catalog, options: &Options) -> Result<String, Error> {
    let source = generate_unformatted(catalog, options)?;
    crate::format::rustfmt(&source)
}

/// [`generate`], before rustfmt.
pub fn generate_unformatted(catalog: &Catalog, options: &Options) -> Result<String, Error> {
    let mut g = Generator {
        collections: catalog.collections.iter().map(|c| (fold_case(&c.name), c)).collect(),
        enums: catalog.enums.iter().map(|e| (fold_case(&e.name), e)).collect(),
        types: catalog.types.iter().map(|t| (fold_case(&t.name), t)).collect(),
        names: Table::with(&RESERVED_TYPES),
        enum_types: HashMap::new(),
        named_types: HashMap::new(),
        out: String::new(),
        pending: Vec::new(),
    };
    let (chosen, enums, types) = g.select(options)?;
    g.build(&chosen, &enums, &types)?;
    let database = comment_text(&catalog.database).replace('\'', "\\'");
    let header = format!(
        "// Generated by mnemic-codegen from Mnemic {}: database '{database}', schema level {}.\n\
         // @generated: do not edit. Run mnemic-codegen again after a migration, and mnemic-codegen --check to find \
         this file stale.\n\n\
         #![allow(dead_code, missing_docs, unreachable_pub, non_camel_case_types, non_snake_case, \
         non_upper_case_globals, clippy::all, clippy::pedantic)]\n\n",
        comment_text(&catalog.server_version),
        catalog.schema_level
    );
    Ok(header + &g.out)
}

fn namespace_of(name: &str) -> String {
    parse_name(name).map(|(namespace, _)| namespace).unwrap_or_default()
}

/// What a selection generates: the collections in order, and the enums and named types, by folded name.
type Selection = (Vec<String>, BTreeSet<String>, BTreeSet<String>);

impl Generator<'_> {
    /// The chosen collections, and the enums and named types they and the chosen namespaces use, by folded name.
    fn select(&self, options: &Options) -> Result<Selection, Error> {
        let mut chosen: BTreeSet<String> = BTreeSet::new();
        let mut enums = BTreeSet::new();
        let mut types = BTreeSet::new();
        if options.namespaces.is_empty() && options.collections.is_empty() {
            for (key, c) in &self.collections {
                if !same_name(&namespace_of(&c.name), SYSTEM_NAMESPACE) {
                    chosen.insert(key.clone());
                }
            }
        }
        for namespace in &options.namespaces {
            let mut found = false;
            for (key, c) in &self.collections {
                if same_name(&namespace_of(&c.name), namespace) {
                    chosen.insert(key.clone());
                    found = true;
                }
            }
            for (key, e) in &self.enums {
                if same_name(&namespace_of(&e.name), namespace) {
                    enums.insert(key.clone());
                    found = true;
                }
            }
            for (key, t) in &self.types {
                if same_name(&namespace_of(&t.name), namespace) {
                    types.insert(key.clone());
                    found = true;
                }
            }
            if !found {
                return Err(Error::new(format!("the namespace {namespace:?} holds no collection, enum or named type")));
            }
        }
        for name in &options.collections {
            let key = fold_case(name);
            if !self.collections.contains_key(&key) {
                return Err(Error::new(format!("the catalog has no collection {name}")));
            }
            chosen.insert(key);
        }
        let mut pending: Vec<&[Field]> = chosen.iter().map(|k| self.collections[k].fields.as_slice()).collect();
        pending.extend(types.iter().map(|k| self.types[k].fields.as_slice()));
        let mut written: HashMap<String, String> = HashMap::new();
        while let Some(fields) = pending.pop() {
            for f in fields {
                if let Some(e) = &f.enum_name {
                    enums.insert(fold_case(e));
                    written.entry(fold_case(e)).or_insert_with(|| e.clone());
                }
                if let Some(t) = &f.type_name {
                    let key = fold_case(t);
                    if let Some(named) = self.types.get(&key)
                        && types.insert(key)
                    {
                        pending.push(&named.fields);
                    }
                }
            }
        }
        let missing: Vec<&String> = enums.iter().filter(|k| !self.enums.contains_key(*k)).collect();
        if !missing.is_empty() {
            let mut list: Vec<&str> =
                missing.iter().map(|k| written.get(*k).map_or(k.as_str(), String::as_str)).collect();
            list.sort_unstable();
            return Err(Error::new(format!(
                "the catalog's fields use the enums {}, which it does not list",
                list.join(", ")
            )));
        }
        let mut ordered: Vec<String> = chosen.into_iter().collect();
        ordered.sort_by(|a, b| self.collections[a].name.cmp(&self.collections[b].name));
        Ok((ordered, enums, types))
    }

    fn build(&mut self, chosen: &[String], enums: &BTreeSet<String>, types: &BTreeSet<String>) -> Result<(), Error> {
        let mut enum_keys: Vec<&String> = enums.iter().collect();
        enum_keys.sort_by(|a, b| self.enums[*a].name.cmp(&self.enums[*b].name));
        let mut type_keys: Vec<&String> = types.iter().collect();
        type_keys.sort_by(|a, b| self.types[*a].name.cmp(&self.types[*b].name));
        for key in &enum_keys {
            let name = self.names.take(&type_of(&self.enums[*key].name)?);
            self.enum_types.insert((*key).clone(), name);
        }
        for key in &type_keys {
            let name = self.names.take(&type_of(&self.types[*key].name)?);
            self.named_types.insert((*key).clone(), name);
        }
        let mut collection_types = Vec::new();
        for key in chosen {
            collection_types.push(self.names.take(&type_of(&self.collections[key].name)?));
        }
        for key in &enum_keys {
            let name = self.enum_types[*key].clone();
            self.enumeration(self.enums[*key], &name)?;
        }
        for key in &type_keys {
            let name = self.named_types[*key].clone();
            self.named_type(self.types[*key], &name)?;
        }
        for (key, name) in chosen.iter().zip(collection_types) {
            self.collection(self.collections[key], &name)?;
        }
        Ok(())
    }

    fn enumeration(&mut self, e: &Enum, name: &str) -> Result<(), Error> {
        let (underlying, variant) = match e.underlying_type.as_str() {
            "INT8" => ("i8", "Int8"),
            "INT16" => ("i16", "Int16"),
            "INT32" => ("i32", "Int32"),
            "INT64" => ("i64", "Int64"),
            "GUID" => ("mnemic::Uuid", "Guid"),
            other => {
                return Err(Error::new(format!(
                    "the enum {} has the underlying type {other:?}, which no enum may have",
                    e.name
                )));
            }
        };
        let mut members = Table::with(&["Self"]);
        let mut entries = Vec::new();
        for (i, v) in e.values.iter().enumerate() {
            let member = members.take(&type_ident(&v.description, &format!("Value{}", i + 1)));
            let literal = if variant == "Guid" {
                let uuid: mnemic::Uuid = v.value.parse().map_err(|_| {
                    Error::new(format!("the enum {} has the member value {:?}, which is no GUID", e.name, v.value))
                })?;
                format!("mnemic::Uuid::from_u128(0x{:032x})", uuid.as_u128())
            } else {
                let n: i64 = v.value.parse().map_err(|_| {
                    Error::new(format!("the enum {} has the member value {:?}, which is no integer", e.name, v.value))
                })?;
                let fits = match underlying {
                    "i8" => i8::try_from(n).is_ok(),
                    "i16" => i16::try_from(n).is_ok(),
                    "i32" => i32::try_from(n).is_ok(),
                    _ => true,
                };
                if !fits {
                    return Err(Error::new(format!(
                        "the enum {} has the member value {n}, which its {} cannot hold",
                        e.name, e.underlying_type
                    )));
                }
                n.to_string()
            };
            entries.push((member, literal, v.description.clone()));
        }
        let o = &mut self.out;
        let _ = writeln!(
            o,
            "/// {}, an enum of {} values: a row carries a member's value, never its label.",
            doc_code(&e.name),
            e.underlying_type
        );
        let _ = writeln!(o, "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]");
        let _ = writeln!(o, "pub enum {name} {{");
        for (member, _, label) in &entries {
            let _ = writeln!(o, "/// {}", doc_code(label));
            let _ = writeln!(o, "{member},");
        }
        let _ = writeln!(o, "}}\n");
        let _ = writeln!(o, "impl {name} {{");
        let _ = writeln!(o, "/// The member's value, as a row carries it.");
        let _ = writeln!(o, "pub const fn value(self) -> {underlying} {{");
        let _ = writeln!(o, "match self {{");
        for (member, literal, _) in &entries {
            let _ = writeln!(o, "Self::{member} => {literal},");
        }
        let _ = writeln!(o, "}}\n}}\n}}\n");
        let _ = writeln!(o, "impl mnemic::FromValue for {name} {{");
        let _ = writeln!(o, "/// The member a value names, refusing a value no member names.");
        let _ = writeln!(o, "fn from_value(value: &mnemic::Value) -> mnemic::Result<Self> {{");
        if variant == "Guid" {
            let _ = writeln!(o, "if let mnemic::Value::Guid(v) = value {{");
            for (member, _, _) in &entries {
                let _ = writeln!(o, "if *v == Self::{member}.value() {{\nreturn Ok(Self::{member});\n}}");
            }
            let _ = writeln!(o, "}}");
        } else {
            let _ = writeln!(o, "if let mnemic::Value::{variant}(v) = value {{");
            for (member, _, _) in &entries {
                let _ = writeln!(o, "if *v == Self::{member}.value() {{\nreturn Ok(Self::{member});\n}}");
            }
            let _ = writeln!(o, "}}");
        }
        let _ = writeln!(o, "Err(mnemic::__derive::unknown_enum_value({:?}, value))\n}}\n}}\n", e.name);
        let _ = writeln!(o, "impl mnemic::ToParameter for {name} {{");
        let _ = writeln!(o, "fn to_parameter(&self) -> mnemic::Result<mnemic::Param> {{");
        let _ = writeln!(o, "Ok(mnemic::Param::{variant}(self.value()))\n}}\n}}\n");
        Ok(())
    }

    fn named_type(&mut self, t: &NamedType, name: &str) -> Result<(), Error> {
        let (top, _) = field_tree(&t.fields, &t.name)?;
        let mut members = Table::default();
        let mut decl = Vec::new();
        for node in &top {
            decl.push(self.member(&mut members, name, &t.name, node)?);
        }
        let doc = format!("{}, a named type: the value of an OBJECT declared with it.", doc_code(&t.name));
        write_struct(&mut self.out, name, &doc, "FromObject", &decl);
        self.flush();
        Ok(())
    }

    /// A field's declaration, nullable exactly when the catalog declares it so, the own fields of a collection's
    /// subtype and of a polymorphic field's subtypes included: the statement that adds a field to a subtype gives
    /// every stored value its default, and refuses a `NOT NULL` field without one while a value exists.
    fn member(&mut self, members: &mut Table, owner: &str, mql: &str, node: &Node) -> Result<Member, Error> {
        let f = &node.field;
        let nullable = f.is_nullable;
        let inner = node.innermost()?.to_owned();
        let array = node.dimensions();
        let element = if f.is_pinned {
            "mnemic::PinnedReference".to_owned()
        } else if let Some(e) = &f.enum_name {
            self.enum_types
                .get(&fold_case(e))
                .cloned()
                .ok_or_else(|| Error::new(format!("{mql}: the enum {e} is not listed")))?
        } else if inner == "OBJECT" {
            self.object_type(owner, mql, node, array > 0)?
        } else {
            scalar(&inner)
                .ok_or_else(|| {
                    Error::new(format!(
                        "{mql}: the field {} has the type {inner:?}, which this generator does not know",
                        f.field_path
                    ))
                })?
                .to_owned()
        };
        let mut ty = element;
        for _ in 0..array {
            ty = format!("Vec<{ty}>");
        }
        if nullable {
            ty = format!("Option<{ty}>");
        }
        Ok(Member {
            ident: members.take(&field_ident(&f.field_name)),
            column: f.field_name.clone(),
            ty,
            array,
            docs: field_docs(f),
            engine: false,
        })
    }

    /// The type of an `OBJECT` field's values, or of an array's object elements: its named type, an enum of its
    /// subtypes when it is polymorphic, or a struct of its own.
    fn object_type(&mut self, owner: &str, mql: &str, node: &Node, element: bool) -> Result<String, Error> {
        let f = &node.field;
        if let Some(t) = &f.type_name
            && let Some(name) = self.named_types.get(&fold_case(t))
        {
            return Ok(name.clone());
        }
        let name = self.names.take(&format!("{owner}{}", type_ident(&f.field_name, "Field")));
        let (field, owner_text) = (doc_code(&f.field_name), doc_code(mql));
        let what = if element {
            format!("an element of the field {field} of {owner_text}")
        } else {
            format!("the value of the field {field} of {owner_text}")
        };
        if f.is_polymorphic {
            let discriminator = f.discriminator_field_name.clone().unwrap_or_else(|| "_type".to_owned());
            let each = what.replacen("the value", "a value", 1);
            self.polymorphic(
                &name,
                &what,
                &each,
                mql,
                &discriminator,
                &f.sub_types,
                &node.children,
                &node.extensions,
                false,
            )?;
            return Ok(name);
        }
        let slot = self.reserve();
        let mut members = Table::default();
        let mut decl = Vec::new();
        for child in &node.children {
            decl.push(self.member(&mut members, &name, mql, child)?);
        }
        let mut text = String::new();
        write_struct(&mut text, &name, &format!("{}.", capitalize(&what)), "FromObject", &decl);
        self.pending[slot] = text;
        Ok(name)
    }

    /// A polymorphic value's enum, one variant per subtype, the struct of each subtype with every field its rows or
    /// values carry, and the decode that chooses the variant by the discriminator.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn polymorphic(
        &mut self,
        name: &str,
        what: &str,
        each: &str,
        mql: &str,
        discriminator: &str,
        subtypes: &[String],
        base: &[Node],
        extensions: &[(String, Vec<Node>)],
        row: bool,
    ) -> Result<(), Error> {
        for (at, subtype) in subtypes.iter().enumerate() {
            if let Some(earlier) = subtypes[..at].iter().find(|s| same_name(s, subtype)) {
                return Err(Error::new(format!(
                    "{mql}: the subtypes {earlier:?} and {subtype:?} are one name as MQL compares names, which a model \
                     names once"
                )));
            }
        }
        for (subtype, _) in extensions {
            if !subtypes.iter().any(|s| same_name(s, subtype)) {
                return Err(Error::new(format!(
                    "{mql}: fields belong to the subtype {subtype}, which it does not list"
                )));
            }
        }
        let mut variants = Table::with(&["Self"]);
        let variant_names: Vec<String> = subtypes
            .iter()
            .enumerate()
            .map(|(i, s)| variants.take(&type_ident(s, &format!("Subtype{}", i + 1))))
            .collect();
        let structs: Vec<String> = variant_names.iter().map(|v| self.names.take(&format!("{name}{v}"))).collect();
        let trait_name = if row { "FromRow" } else { "FromObject" };
        // The enum derives its decode, as one an application writes does: the discriminator before any other name,
        // the variant whose subtype it names as MQL compares names, and a subtype no variant names refused.
        let mut head = String::new();
        let _ =
            writeln!(head, "/// {}: one variant per subtype, by its {}.", capitalize(what), doc_code(discriminator));
        let _ = writeln!(head, "#[derive(Clone, Debug, PartialEq, mnemic::{trait_name})]");
        let _ = writeln!(head, "#[mnemic(discriminator = {discriminator:?})]");
        let _ = writeln!(head, "pub enum {name} {{");
        for ((subtype, variant), held) in subtypes.iter().zip(&variant_names).zip(&structs) {
            let _ = writeln!(head, "/// The subtype {}.", doc_code(subtype));
            let _ = writeln!(head, "#[mnemic(subtype = {subtype:?})]");
            let _ = writeln!(head, "{variant}({held}),");
        }
        let _ = writeln!(head, "}}\n");
        self.pending.push(head);
        // Each subtype's struct has every field of its rows or values: the base fields, the discriminator among
        // them, the subtype's own, and a row's engine-managed Meta and Envelope.
        let mut base_members = Table::default();
        let mut base_decl = Vec::new();
        let mut listed = false;
        for node in base {
            let mut m = self.member(&mut base_members, name, mql, node)?;
            if same_name(&node.field.field_name, discriminator) {
                listed = true;
                m.docs.push(DISCRIMINATOR_DOC.to_owned());
            }
            base_decl.push(m);
        }
        if !listed {
            let m = Member {
                ident: base_members.take(&field_ident(discriminator)),
                column: discriminator.to_owned(),
                ty: "String".to_owned(),
                array: 0,
                docs: vec![DISCRIMINATOR_DOC.to_owned()],
                engine: false,
            };
            base_decl.insert(0, m);
        }
        for ((subtype, struct_name), _) in subtypes.iter().zip(&structs).zip(&variant_names) {
            let slot = self.reserve();
            let mut own = base_members.clone();
            let mut decl = base_decl.clone();
            for (s, nodes) in extensions {
                if !same_name(s, subtype) {
                    continue;
                }
                for node in nodes {
                    decl.push(self.member(&mut own, struct_name, mql, node)?);
                }
            }
            if row {
                decl.push(Member {
                    ident: own.take("meta"),
                    column: "Meta".to_owned(),
                    ty: "mnemic::Meta".to_owned(),
                    array: 0,
                    docs: vec!["The engine-managed metadata of the row's version.".to_owned()],
                    engine: true,
                });
                decl.push(Member {
                    ident: own.take("envelope"),
                    column: "Envelope".to_owned(),
                    ty: "Vec<u8>".to_owned(),
                    array: 0,
                    docs: vec!["The row's stored envelope, which holds its subtype's fields; never NULL.".to_owned()],
                    engine: true,
                });
            }
            let mut text = String::new();
            let doc = format!("{} whose subtype is {}.", capitalize(each), doc_code(subtype));
            write_struct(&mut text, struct_name, &doc, trait_name, &decl);
            self.pending[slot] = text;
        }
        Ok(())
    }

    fn reserve(&mut self) -> usize {
        self.pending.push(String::new());
        self.pending.len() - 1
    }

    fn flush(&mut self) {
        for chunk in self.pending.drain(..) {
            self.out.push_str(&chunk);
        }
    }

    fn collection(&mut self, c: &Collection, name: &str) -> Result<(), Error> {
        let (top, extensions) = field_tree(&c.fields, &c.name)?;
        let named = doc_code(&c.name);
        let what = format!("a row of {named}, as FROM {named} returns it");
        let mut groups: Vec<Vec<Member>> = Vec::new();
        if let Some(discriminator) = &c.discriminator {
            let start = self.pending.len();
            self.polymorphic(
                name,
                &what,
                &format!("a row of {named}"),
                &c.name,
                discriminator,
                &c.sub_types,
                &top,
                &extensions,
                true,
            )?;
            let _ = start;
            // The descriptor names the base fields and every subtype's.
            let mut members = Table::default();
            let mut decl = Vec::new();
            if !top.iter().any(|n| same_name(&n.field.field_name, discriminator)) {
                decl.push(Member {
                    ident: members.take(&field_ident(discriminator)),
                    column: discriminator.clone(),
                    ty: String::new(),
                    array: 0,
                    docs: Vec::new(),
                    engine: false,
                });
            }
            for node in &top {
                decl.push(Self::member_name(&mut members, node));
            }
            groups.push(decl);
            for (_, nodes) in &extensions {
                let mut own = members.clone();
                groups.push(nodes.iter().map(|n| Self::member_name(&mut own, n)).collect());
            }
        } else {
            let mut members = Table::default();
            let mut decl = Vec::new();
            for node in &top {
                decl.push(self.member(&mut members, name, &c.name, node)?);
            }
            decl.push(Member {
                ident: members.take("meta"),
                column: "Meta".to_owned(),
                ty: "mnemic::Meta".to_owned(),
                array: 0,
                docs: vec!["The engine-managed metadata of the row's version.".to_owned()],
                engine: true,
            });
            let mut text = String::new();
            write_struct(&mut text, name, &format!("{}.", capitalize(&what)), "FromRow", &decl);
            self.out.push_str(&text);
            groups.push(decl);
        }
        self.flush();
        self.descriptor(c, name, &groups)
    }

    /// A field's name alone, for the descriptor of a polymorphic collection.
    fn member_name(members: &mut Table, node: &Node) -> Member {
        Member {
            ident: members.take(&field_ident(&node.field.field_name)),
            column: node.field.field_name.clone(),
            ty: String::new(),
            array: 0,
            docs: Vec::new(),
            engine: false,
        }
    }

    fn descriptor(&mut self, c: &Collection, name: &str, groups: &[Vec<Member>]) -> Result<(), Error> {
        let fields_name = self.names.take(&format!("{name}Fields"));
        let mut consts = Table::default();
        let mut seen = BTreeSet::new();
        let mut entries = Vec::new();
        for group in groups {
            for m in group {
                if m.engine || !seen.insert(fold_case(&m.column)) {
                    continue;
                }
                let written = mnemic::quote_name(&m.column).map_err(|e| Error::new(format!("{}: {e}", c.name)))?;
                entries.push((consts.take(&const_ident(&m.column)), written, m.column.clone()));
            }
        }
        let o = &mut self.out;
        let _ = writeln!(o, "/// The names of {}'s fields, as MQL writes them.", doc_code(&c.name));
        let _ = writeln!(o, "#[derive(Clone, Copy, Debug)]");
        let _ = writeln!(o, "pub struct {fields_name};\n");
        let _ = writeln!(o, "impl {fields_name} {{");
        for (ident, written, column) in &entries {
            let _ = writeln!(o, "/// The field {}.", doc_code(column));
            let _ = writeln!(o, "pub const {ident}: &'static str = {written:?};");
        }
        let _ = writeln!(o, "}}\n");
        let discriminator = match &c.discriminator {
            Some(d) => format!("Some({d:?})"),
            None => "None".to_owned(),
        };
        let _ = writeln!(o, "impl mnemic::Collection for {name} {{");
        let _ = writeln!(o, "type Fields = {fields_name};");
        let _ = writeln!(o, "const NAME: &'static str = {:?};", c.name);
        let _ = writeln!(o, "const PRIMARY_KEY: &'static str = {:?};", c.primary_key);
        let _ = writeln!(o, "const DISCRIMINATOR: Option<&'static str> = {discriminator};");
        let _ = writeln!(o, "const TEMPORAL: bool = {};", c.is_temporal);
        let _ = writeln!(o, "}}\n");
        Ok(())
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default()
}

/// The comments a field's declaration earns.
fn field_docs(f: &Field) -> Vec<String> {
    let mut docs = Vec::new();
    if f.is_primary_key {
        docs.push("The primary key.".to_owned());
    }
    if f.is_computed {
        docs.push(if f.is_stored_computed { "Computed and stored." } else { "Computed." }.to_owned());
    }
    let many = f.field_type == "ARRAY";
    match (f.referenced_collection.as_deref().map(doc_code), f.is_pinned, many) {
        (Some(r), true, true) => docs.push(format!("Pinned references to {r}.")),
        (Some(r), true, false) => docs.push(format!("A pinned reference to {r}.")),
        (None, true, true) => docs.push("Pinned references.".to_owned()),
        (None, true, false) => docs.push("A pinned reference.".to_owned()),
        (Some(r), false, _) => docs.push(format!("References {r}.")),
        (None, false, _) => {}
    }
    if let Some(default) = &f.default_value {
        docs.push(format!("Defaults to {}.", doc_code(default)));
    }
    docs
}

fn write_struct(out: &mut String, name: &str, doc: &str, derive: &str, members: &[Member]) {
    let _ = writeln!(out, "/// {doc}");
    let _ = writeln!(out, "#[derive(Clone, Debug, PartialEq, mnemic::{derive})]");
    let _ = writeln!(out, "pub struct {name} {{");
    for m in members {
        for doc in &m.docs {
            let _ = writeln!(out, "/// {doc}");
        }
        match m.array {
            0 => {
                let _ = writeln!(out, "#[mnemic(rename = {:?})]", m.column);
            }
            1 => {
                let _ = writeln!(out, "#[mnemic(rename = {:?}, array)]", m.column);
            }
            n => {
                let _ = writeln!(out, "#[mnemic(rename = {:?}, array = {n})]", m.column);
            }
        }
        let _ = writeln!(out, "pub {}: {},", m.ident, m.ty);
    }
    let _ = writeln!(out, "}}\n");
}
