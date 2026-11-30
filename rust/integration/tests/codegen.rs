// SPDX-License-Identifier: Apache-2.0

//! The code generator against a live server: the golden catalog read over MQL is the recorded one every client's
//! generator tests with and generates the golden file, whose types decode every collection's rows and refuse a
//! projection without `Meta`; names holding brackets and apostrophes generate descriptors the server reads; odd names,
//! holding line breaks or letters no identifier holds, make the recorded catalog that generates a file that compiles,
//! whose types decode their rows; and the command writes a file, finds it current or stale with `--check`, generates several databases through
//! `{database}`, and reaches a TLS server only through its fingerprint, given by `--fingerprint` or in the URL.

// The golden file is the generator's own output, which the workspace's rustfmt settings must not rewrite.
#[rustfmt::skip]
#[path = "../../codegen/tests/golden/catalog.rs"]
mod catalog;

// The file generated from odd names, which the codegen tests compile too.
#[rustfmt::skip]
#[path = "../../codegen/tests/golden/odd_names.rs"]
mod odd_names;

#[path = "../../codegen/tests/support/mod.rs"]
mod support;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use catalog::{
    Big, BillingInvoices, BillingInvoicesGrid, BillingInvoicesPart, BillingInvoicesParts, BillingKind, BillingMoney,
    BillingPayments, BillingStatus, KitCatalog, KitCustomers, KitFleet, KitGrids, KitKeywords, KitNested, KitOrders,
    KitScalars, KitVehicles, OddNamesLineItems, String2,
};
use mnemic::{Collection, FromRow, Key, PinnedReference};
use mnemic_codegen::{Catalog, Options, generate};
use mnemic_integration::{Database, Servers, codegen_environment, config, servers, unique};
use mnemic_kit::{read, str_of};

/// The statements that build the golden catalog on a fresh database: the conformance kit's setup, then enums, named
/// types, subtypes and odd names, as every client's generator tests build it.
fn golden_setup() -> Vec<String> {
    let kit: Vec<String> =
        read("results.json")["setup"].as_array().unwrap().iter().map(|s| str_of(s).to_owned()).collect();
    let next = 1 + kit
        .iter()
        .filter_map(|s| s.strip_prefix("BEGIN MIGRATION "))
        .map(|level| level.trim().parse::<i32>().unwrap())
        .max()
        .unwrap();
    let golden = [
        format!("BEGIN MIGRATION {next}"),
        "CREATE ENUM [Billing].[Status] (INT32) VALUES (1 = 'Pending', 2 = 'Paid', 3 = 'It''s refunded')".into(),
        "CREATE ENUM [Big] (INT64) VALUES (9007199254740993 = 'Huge', -1 = 'Minus')".into(),
        "CREATE ENUM [Billing].[Kind] (GUID) VALUES ('550e8400-e29b-41d4-a716-446655440000' = 'Card', \
         '6ba7b810-9dad-11d1-80b4-00c04fd430c8' = 'Invoice')"
            .into(),
        "CREATE TYPE [Billing].[Money] AS ([Amount] DECIMAL NOT NULL, [Currency] STRING NOT NULL) \
         WITH CHECK ([Amount] >= 0)"
            .into(),
        "CREATE TYPE [Billing].[Priced] EXTENDS [Billing].[Money] AS ([Sku] STRING, [Kind] [Billing].[Kind])".into(),
        "CREATE COLLECTION [Billing].[Invoices] WITH SCHEMA ( \
         [Id] GUID PRIMARY KEY, [Status] [Billing].[Status] NOT NULL, [Statuses] ARRAY [Billing].[Status], \
         [Big] [Big], [Total] [Billing].[Money] NOT NULL, [Lines] ARRAY [Billing].[Priced], \
         [Grid] ARRAY ARRAY OBJECT ([X] INT32 NOT NULL), \
         [Part] OBJECT ([Power] INT32) WITH SUBTYPE [solar] ([Efficiency] DECIMAL) \
         WITH SUBTYPE [wind] ([Blades] INT32), \
         [Parts] ARRAY OBJECT ([Power] INT32) WITH SUBTYPE [battery] ([Capacity] INT32 NOT NULL), \
         [Doubled] INT64 AS ([Big] * 2), [Note] STRING DEFAULT 'none', [Pins] ARRAY INT64 PINNED REFERENCES \
         [Kit].[Customers], \
         [Customer] INT64 REFERENCES [Kit].[Customers], [Embedding] VECTOR(4), [Day] DATEONLY, [At] TIMEONLY, \
         [Flag] BOOL NOT NULL DEFAULT FALSE)"
            .into(),
        "CREATE COLLECTION [Billing].[Payments] WITH SCHEMA ([Id] INT64 PRIMARY KEY, [Amount] [Billing].[Money] \
         NOT NULL) WITH SUBTYPE [card] ([Last4] STRING NOT NULL) \
         WITH SUBTYPE [invoice] ([DueDays] INT32 NOT NULL, [Kind] [Billing].[Kind])"
            .into(),
        "CREATE COLLECTION [Odd Names].[Line items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [unit price] DECIMAL, \
         [2nd] STRING)"
            .into(),
        "COMMIT MIGRATION".into(),
    ];
    kit.into_iter().chain(golden).collect()
}

/// Rows for the generated types to decode; the kit's setup writes the rest.
const GOLDEN_ROWS: &[&str] = &[
    "INSERT INTO [Billing].[Invoices] ([Id]: '0193f2a1-7b5c-7d13-8e2a-91b7c4d05f13', [Status]: 2, [Statuses]: [1, 3], \
     [Big]: 9007199254740993, [Total]: ([Amount]: 12.50, [Currency]: 'SEK'), \
     [Lines]: [([Amount]: 2, [Currency]: 'SEK', [Sku]: 'A-1', [Kind]: '550e8400-e29b-41d4-a716-446655440000')], \
     [Grid]: [[([X]: 1)], []], [Part]: SUBTYPE [wind] ([Power]: 5, [Blades]: 3), \
     [Parts]: [SUBTYPE [battery] ([Power]: 1, [Capacity]: 100)], [Pins]: [PIN(7, 1)], [Customer]: 7, \
     [Embedding]: VECTOR[1, 2, 3, 4], [Day]: '2024-02-29', [At]: '12:34:56.7890123')",
    "INSERT INTO [Billing].[Invoices] ([Id]: '0193f2a1-7b5c-7d14-8e2a-91b7c4d05f13', [Status]: 1, \
     [Total]: ([Amount]: 0, [Currency]: 'EUR'))",
    "INSERT INTO [Billing].[Payments] SUBTYPE [card] \
     ([Id]: 1, [Amount]: ([Amount]: 5, [Currency]: 'SEK'), [Last4]: '4242')",
    "INSERT INTO [Billing].[Payments] SUBTYPE [invoice] ([Id]: 2, [Amount]: ([Amount]: 9, [Currency]: 'SEK'), \
     [DueDays]: 30, [Kind]: '6ba7b810-9dad-11d1-80b4-00c04fd430c8')",
    "INSERT INTO [Odd Names].[Line items] ([Id]: 1, [unit price]: 1.5, [2nd]: 'b')",
];

/// A fresh database holding the golden catalog and its rows.
fn golden_database(servers: &Servers) -> Database {
    let database = Database::create(servers, "rust_codegen");
    let conn = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    for statement in golden_setup().iter().map(String::as_str).chain(GOLDEN_ROWS.iter().copied()) {
        conn.execute(statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    conn.close().unwrap();
    database
}

fn golden_file() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../codegen/tests/golden/catalog.rs");
    std::fs::read_to_string(path).unwrap().replace("\r\n", "\n")
}

/// The catalog with what differs from one server and run to the next set to what the recorded one holds.
fn normalized(mut catalog: Catalog) -> Catalog {
    "1.0.0".clone_into(&mut catalog.server_version);
    "golden".clone_into(&mut catalog.database);
    catalog
}

#[test]
fn the_live_catalog_is_the_recorded_one_and_generates_the_golden_file() {
    let servers = servers();
    let database = golden_database(&servers);
    let conn = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    let catalog = Catalog::read(&conn).unwrap();
    let version = conn.server_version();
    conn.close().unwrap();
    assert_eq!(normalized(catalog.clone()), support::recorded(), "the catalog read over MQL is the recorded one");
    let source = generate(&catalog, &Options::default()).unwrap();
    let (header, rest) = source.split_once('\n').unwrap();
    let level = support::recorded().schema_level;
    assert_eq!(
        header,
        format!(
            "// Generated by mnemic-codegen from Mnemic {version}: database '{}', schema level {level}.",
            database.name
        )
    );
    assert_eq!(rest, golden_file().split_once('\n').unwrap().1, "the rest is the golden file");
}

/// The rows of a generated collection type, in primary-key order.
fn rows<T: FromRow + Collection>(conn: &mnemic::blocking::Connection) -> Vec<T> {
    let statement = format!("FROM {} ORDER BY [{}]", T::NAME, T::PRIMARY_KEY);
    conn.execute(statement.as_str()).unwrap().decode::<T>().unwrap_or_else(|e| panic!("{statement}: {e}"))
}

#[test]
fn the_golden_types_decode_every_collections_rows() {
    let servers = servers();
    let database = golden_database(&servers);
    let conn = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    let counts = [
        (BillingInvoices::NAME, rows::<BillingInvoices>(&conn).len()),
        (BillingPayments::NAME, rows::<BillingPayments>(&conn).len()),
        (KitCatalog::NAME, rows::<KitCatalog>(&conn).len()),
        (KitCustomers::NAME, rows::<KitCustomers>(&conn).len()),
        (KitFleet::NAME, rows::<KitFleet>(&conn).len()),
        (KitGrids::NAME, rows::<KitGrids>(&conn).len()),
        (KitKeywords::NAME, rows::<KitKeywords>(&conn).len()),
        (KitNested::NAME, rows::<KitNested>(&conn).len()),
        (KitOrders::NAME, rows::<KitOrders>(&conn).len()),
        (KitScalars::NAME, rows::<KitScalars>(&conn).len()),
        (KitVehicles::NAME, rows::<KitVehicles>(&conn).len()),
        (OddNamesLineItems::NAME, rows::<OddNamesLineItems>(&conn).len()),
    ];
    assert_eq!(
        counts,
        [
            ("[Billing].[Invoices]", 2),
            ("[Billing].[Payments]", 2),
            ("[Kit].[Catalog]", 1),
            ("[Kit].[Customers]", 1),
            ("[Kit].[Fleet]", 2),
            ("[Kit].[Grids]", 1),
            ("[Kit].[Keywords]", 1),
            ("[Kit].[Nested]", 2),
            ("[Kit].[Orders]", 2),
            ("[Kit].[Scalars]", 5),
            ("[Kit].[Vehicles]", 2),
            ("[Odd Names].[Line items]", 1),
        ]
    );
    // A type named as a keyword is named in brackets alone, so a bare keyword stays the built-in type.
    let keywords = rows::<KitKeywords>(&conn);
    let named: Vec<_> = keywords.iter().map(|k| (k.s.as_deref(), k.i, k.named.clone())).collect();
    assert_eq!(named, [(Some("x"), Some(5), Some(String2 { some: Some(7) }))]);
    let orders = rows::<KitOrders>(&conn);
    let groups: Vec<_> = orders.iter().map(|o| (o.pins.as_ref().map(Vec::len), o.groups.clone())).collect();
    assert_eq!(groups, [(Some(2), Some(vec![vec![1], vec![]])), (Some(0), Some(vec![vec![1]]))]);

    let [full, bare] = <[BillingInvoices; 2]>::try_from(rows::<BillingInvoices>(&conn)).unwrap();
    assert_eq!(
        (full.status, full.statuses.as_deref(), full.big),
        (BillingStatus::Paid, Some(&[BillingStatus::Pending, BillingStatus::ItsRefunded][..]), Some(Big::Huge))
    );
    let BillingMoney { amount, currency } = &full.total;
    assert_eq!((amount.to_string(), currency.as_str()), ("12.50".to_owned(), "SEK"));
    let line = &full.lines.as_ref().unwrap()[0];
    assert_eq!(
        (line.amount.to_string(), line.sku.as_deref(), line.kind),
        ("2".to_owned(), Some("A-1"), Some(BillingKind::Card))
    );
    assert_eq!(full.grid, Some(vec![vec![BillingInvoicesGrid { x: 1 }], vec![]]));
    let Some(BillingInvoicesPart::Wind(wind)) = &full.part else { panic!("a wind part: {:?}", full.part) };
    assert_eq!((wind.power, wind.blades, wind.r#type.as_str()), (Some(5), Some(3), "wind"));
    let Some([BillingInvoicesParts::Battery(battery)]) = full.parts.as_deref() else {
        panic!("one battery: {:?}", full.parts)
    };
    assert_eq!((battery.power, battery.capacity), (Some(1), 100));
    assert_eq!(
        (full.doubled, full.note.as_deref(), full.pins.as_deref(), full.customer),
        (
            Some(2 * 9_007_199_254_740_993),
            Some("none"),
            Some(&[PinnedReference::new(Key::Int64(7), 1).unwrap()][..]),
            Some(7)
        )
    );
    assert_eq!(full.embedding.as_deref(), Some(&[1.0, 2.0, 3.0, 4.0][..]));
    assert_eq!(
        (full.day.map(|d| d.to_string()), full.at.map(|t| t.to_string()), full.flag),
        (Some("2024-02-29".to_owned()), Some("12:34:56.7890123".to_owned()), false)
    );
    assert_eq!((bare.statuses, bare.part, bare.parts, bare.embedding), (None, None, None, None));

    let payments = rows::<BillingPayments>(&conn);
    let [BillingPayments::Card(card), BillingPayments::Invoice(invoice)] = payments.as_slice() else {
        panic!("a card and an invoice: {payments:?}")
    };
    assert_eq!((card.r#type.as_str(), card.last4.as_str()), ("card", "4242"));
    assert_eq!((invoice.due_days, invoice.kind), (30, Some(BillingKind::Invoice)));
    let odd = &rows::<OddNamesLineItems>(&conn)[0];
    assert_eq!((odd.unit_price.map(|p| p.to_string()), odd.field_2nd.as_deref()), (Some("1.5".to_owned()), Some("b")));

    // A projection without Meta is another shape than the collection's rows.
    let projected =
        conn.execute("FROM [Kit].[Orders] SELECT [Id], [CustomerId], [Pin], [Pins], [Total], [Groups]").unwrap();
    let refused = projected.decode::<KitOrders>().unwrap_err();
    assert!(refused.to_string().contains("no column \"Meta\""), "{refused}");
    conn.close().unwrap();
}

/// Names holding what MQL text reads specially, a namespace and a collection with brackets in them and a field with an
/// apostrophe, generate a descriptor whose names the server reads back as the collection and its field, each `]` of
/// a name doubled.
#[test]
fn names_holding_brackets_and_apostrophes_generate_descriptors_the_server_reads() {
    let servers = servers();
    let database = Database::create(&servers, "rust_codegen_names");
    let conn = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    for statement in [
        "BEGIN MIGRATION 0",
        "CREATE COLLECTION [Sales [EU]]].[a]]b] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [O'Brien] STRING)",
        "COMMIT MIGRATION",
        "INSERT INTO [Sales [EU]]].[a]]b] ([Id]: 1, [O'Brien]: 'x')",
    ] {
        conn.execute(statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    let catalog = Catalog::read(&conn).unwrap();
    let source = generate(&catalog, &Options::default()).unwrap();
    assert!(source.contains("pub struct SalesEUAB {"), "{source}");
    assert!(source.contains(r#"const NAME: &'static str = "[Sales [EU]]].[a]]b]";"#), "{source}");
    assert!(source.contains(r#"pub const O_BRIEN: &'static str = "[O'Brien]";"#), "{source}");
    let outcome = conn.execute("FROM [Sales [EU]]].[a]]b] SELECT [O'Brien]").unwrap();
    assert_eq!(outcome.rows()[0].get::<String>("O'Brien").unwrap(), "x");
    let narrowed = generate(&catalog, &Options { namespaces: vec!["Sales [EU]".into()], ..Options::default() });
    assert!(narrowed.unwrap().contains("pub struct SalesEUAB {"), "a namespace holding brackets selects its own");
    conn.close().unwrap();
}

/// What a name may hold that no `//` comment can: every line break, and a character that turns the text's direction,
/// which rustc refuses in a comment.
const BREAKS: &str = "\n\r\u{85}\u{2028}\u{2029}\u{202e}";

/// What a name may hold that ends or opens a comment, a string literal, an escape or a code span: a quote, both
/// block comment delimiters, a backslash, a backtick and a line comment's delimiter.
const MARKS: &str = "\" */ /* \\ ` //";

/// The statements that make the catalog of odd names, and its rows: names holding [`BREAKS`] or [`MARKS`]; names of
/// letters and digits an identifier holds only in their NFKC form, a superscript, a circled letter, a fraction, a
/// Roman numeral and full-width letters, which the compiler's `uncommon_codepoints` lint refuses as they are; an enum
/// named by a lower-case letter that has no upper case; and names that are Rust's own, the type names generated code
/// writes (`Option`, `Vec`, `String`) and keywords (`Self`, `crate`, `super`), of enums, named types, members, fields
/// and a subtype. The type `[String]` is made after every field declared `STRING`, which the server would read as it.
fn odd_names_setup() -> Vec<String> {
    let (b, m) = (BREAKS, MARKS);
    vec![
        "BEGIN MIGRATION 0".to_owned(),
        format!("CREATE ENUM [Breaks].[Mood{b}] (INT32) VALUES (1 = 'Calm{b}')"),
        "CREATE ENUM [\u{138}] (INT32) VALUES (1 = 'One')".to_owned(),
        "CREATE ENUM [Self] (INT32) VALUES (1 = 'Self', 2 = 'None')".to_owned(),
        "CREATE ENUM [Vec] (INT32) VALUES (1 = 'Some')".to_owned(),
        "CREATE TYPE [Option] AS ([Vec] INT32 NOT NULL)".to_owned(),
        format!(
            "CREATE COLLECTION [Prelude].[Values] WITH SCHEMA ([Id] INT64 PRIMARY KEY, [Self] [Self], \
             [Kinds] ARRAY [Vec], [Wrapped] [Option], [crate] STRING, [Marks{m}] STRING DEFAULT 'Marks{m}')"
        ),
        format!(
            "CREATE COLLECTION [Prelude].[Kinds{m}] WITH SCHEMA ([Id] INT64 PRIMARY KEY) \
             WITH SUBTYPE [Self] ([super] INT32 NOT NULL DEFAULT 1)"
        ),
        format!("CREATE TYPE [Breaks].[Money{b}] AS ([Amount] INT32 NOT NULL)"),
        format!("CREATE COLLECTION [Breaks].[Customers{b}] (Temporal: TRUE) WITH SCHEMA ([Id] INT64 PRIMARY KEY)"),
        format!(
            "CREATE COLLECTION [Breaks].[Orders{b}] WITH SCHEMA ([Id] INT64 PRIMARY KEY, [Mood] [Breaks].[Mood{b}], \
             [Total] [Breaks].[Money{b}], [Address{b}] OBJECT ([City{b}] STRING), \
             [Lines{b}] ARRAY OBJECT ([Sku] STRING), \
             [Part{b}] OBJECT ([Power] INT32) WITH SUBTYPE [solar{b}] ([Efficiency] DECIMAL), \
             [Customer] INT64 REFERENCES [Breaks].[Customers{b}], \
             [Pins] ARRAY INT64 PINNED REFERENCES [Breaks].[Customers{b}], \
             [Pin] INT64 PINNED REFERENCES [Breaks].[Customers{b}], \
             [Kra] [\u{138}], [Area m\u{b2}] INT32, [\u{24b6}\u{bd} x] INT32, [\u{2160} \u{ff49}\u{ff44}] INT32)"
        ),
        format!(
            "CREATE COLLECTION [Breaks].[Vehicles{b}] WITH SCHEMA ([Id] INT64 PRIMARY KEY) \
             WITH SUBTYPE [Car{b}] ([Doors] INT32 NOT NULL DEFAULT 4)"
        ),
        "CREATE TYPE [String] AS ([Some] INT32)".to_owned(),
        "CREATE COLLECTION [Prelude].[Texts] WITH SCHEMA ([Id] INT64 PRIMARY KEY, [Text] [String])".to_owned(),
        "COMMIT MIGRATION".to_owned(),
        format!("INSERT INTO [Breaks].[Customers{b}] ([Id]: 7)"),
        format!(
            "INSERT INTO [Breaks].[Orders{b}] ([Id]: 1, [Mood]: 1, [Total]: ([Amount]: 5), \
             [Address{b}]: ([City{b}]: 'Lund'), [Lines{b}]: [([Sku]: 'A-1')], \
             [Part{b}]: SUBTYPE [solar{b}] ([Power]: 3, [Efficiency]: 0.5), [Customer]: 7, [Pins]: [PIN(7, 1)], \
             [Pin]: PIN(7, 1), [Kra]: 1, [Area m\u{b2}]: 2, [\u{24b6}\u{bd} x]: 3, [\u{2160} \u{ff49}\u{ff44}]: 4)"
        ),
        format!("INSERT INTO [Breaks].[Vehicles{b}] SUBTYPE [Car{b}] ([Id]: 1, [Doors]: 2)"),
        "INSERT INTO [Prelude].[Values] ([Id]: 1, [Self]: 1, [Kinds]: [1], [Wrapped]: ([Vec]: 2), [crate]: 'c')"
            .to_owned(),
        "INSERT INTO [Prelude].[Texts] ([Id]: 1, [Text]: ([Some]: 3))".to_owned(),
        format!("INSERT INTO [Prelude].[Kinds{m}] SUBTYPE [Self] ([Id]: 1)"),
    ]
}

fn odd_names_file() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../codegen/tests/golden/odd_names.rs");
    std::fs::read_to_string(path).unwrap().replace("\r\n", "\n")
}

/// Odd names, which the server takes and no comment or identifier holds as written: names holding [`BREAKS`] of an
/// enum and its member, a named type, collections, a polymorphic collection and its subtype, nested, array and
/// polymorphic object fields and a referenced collection, names holding [`MARKS`] in a collection's, a field's and a
/// default's text, names of letters and digits Rust takes in an identifier only in their NFKC form, and names Rust
/// keeps for itself. Their catalog is the one `codegen/tests/data/odd_names_catalog.json` records, written
/// anew with `MNEMIC_UPDATE_GOLDEN=1`, and generates `odd_names.rs`, which the codegen tests compile without a warning,
/// and whose types decode the rows.
#[test]
fn odd_names_generate_a_file_that_compiles() {
    let servers = servers();
    let database = Database::create(&servers, "rust_codegen_odd");
    let conn = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    for statement in odd_names_setup() {
        conn.execute(statement.as_str()).unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    let catalog = Catalog::read(&conn).unwrap();
    let mut recorded = catalog.clone();
    "1.0.0".clone_into(&mut recorded.server_version);
    "odd_names".clone_into(&mut recorded.database);
    if std::env::var_os("MNEMIC_UPDATE_GOLDEN").is_some() {
        support::write_catalog(&support::odd_names_path(), &recorded);
    }
    assert_eq!(recorded, support::odd_names(), "the catalog read over MQL is the recorded one");
    let source = generate(&catalog, &Options::default()).unwrap();
    assert_eq!(
        source.split_once('\n').unwrap().1,
        odd_names_file().split_once('\n').unwrap().1,
        "the file is odd_names.rs but for its header"
    );
    // The descriptors name what the server reads, and the types decode its rows, whose columns and subtypes carry
    // the names.
    let [order] = <[odd_names::BreaksOrders; 1]>::try_from(rows::<odd_names::BreaksOrders>(&conn)).unwrap();
    assert_eq!(
        (order.id, order.mood, order.total),
        (1, Some(odd_names::BreaksMood::Calm), Some(odd_names::BreaksMoney { amount: 5 }))
    );
    assert_eq!(order.address.and_then(|a| a.city).as_deref(), Some("Lund"));
    assert_eq!(order.lines.unwrap()[0].sku.as_deref(), Some("A-1"));
    let Some(odd_names::BreaksOrdersPart::Solar(solar)) = &order.part else { panic!("a solar part: {:?}", order.part) };
    assert_eq!((solar.power, solar.r#type.clone()), (Some(3), format!("solar{BREAKS}")));
    assert_eq!(order.pin.map(|p| p.revision()), Some(1));
    assert_eq!(
        (order.kra, order.area_m2, order.a1_2_x, order.i_id),
        (Some(odd_names::ĸ::One), Some(2), Some(3), Some(4))
    );
    let vehicles = rows::<odd_names::BreaksVehicles>(&conn);
    let [odd_names::BreaksVehicles::Car(car)] = vehicles.as_slice() else { panic!("one car: {vehicles:?}") };
    assert_eq!((car.r#type.clone(), car.doors), (format!("Car{BREAKS}"), 2));
    let address = format!(
        "FROM {} SELECT {} AS [Address]",
        <odd_names::BreaksOrders as Collection>::NAME,
        odd_names::BreaksOrdersFields::ADDRESS
    );
    assert_eq!(conn.execute(address.as_str()).unwrap().rows().len(), 1, "{address}");
    // Names Rust keeps for itself decode as the types that took a number, and names holding MARKS read back.
    let [values] = <[odd_names::PreludeValues; 1]>::try_from(rows::<odd_names::PreludeValues>(&conn)).unwrap();
    assert_eq!(
        (values.self_, values.kinds, values.wrapped, values.crate_.as_deref()),
        (
            Some(odd_names::Self2::Self2),
            Some(vec![odd_names::Vec2::Some]),
            Some(odd_names::Option2 { vec: 2 }),
            Some("c")
        )
    );
    assert_eq!(values.marks, Some(format!("Marks{MARKS}")), "the default, as the server stores it");
    let [texts] = <[odd_names::PreludeTexts; 1]>::try_from(rows::<odd_names::PreludeTexts>(&conn)).unwrap();
    assert_eq!(texts.text, Some(odd_names::String2 { some: Some(3) }));
    let kinds = rows::<odd_names::PreludeKinds>(&conn);
    let [odd_names::PreludeKinds::Self2(kind)] = kinds.as_slice() else { panic!("one Self: {kinds:?}") };
    assert_eq!((kind.r#type.as_str(), kind.super_), ("Self", 1));
    let marks = format!(
        "FROM {} SELECT {} AS [Marks]",
        <odd_names::PreludeValues as Collection>::NAME,
        odd_names::PreludeValuesFields::MARKS
    );
    assert_eq!(
        conn.execute(marks.as_str()).unwrap().rows()[0].get::<String>("Marks").unwrap(),
        format!("Marks{MARKS}")
    );
    conn.close().unwrap();
}

/// Runs the command with these arguments, in the environment of `codegen_environment`, and returns its exit code.
fn command(arguments: &[&str]) -> i32 {
    let arguments = std::iter::once("mnemic-codegen").chain(arguments.iter().copied()).map(OsString::from);
    mnemic_codegen::cli::main_with(arguments, codegen_environment)
}

/// A directory of this test's own, removed when it is.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(unique("mnemic-codegen-live"));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn file(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn database_url(base: &str, database: &str) -> String {
    format!("{}/{database}", base.trim_end_matches('/'))
}

#[test]
fn the_command_writes_a_file_and_checks_it() {
    let servers = servers();
    let database = golden_database(&servers);
    let url = database_url(&servers.url, &database.name);
    let scratch = Scratch::new();
    let out = scratch.file("nested/billing.rs");
    assert_eq!(command(&["--url", &url, "--out", &out, "--namespace", "Billing"]), 0);
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("pub struct BillingInvoices {") && !text.contains("pub struct KitOrders"));
    assert_eq!(command(&["--url", &url, "--out", &out, "--namespace", "Billing", "--check"]), 0, "current");
    std::fs::write(&out, format!("{text}// edited\n")).unwrap();
    assert_eq!(command(&["--url", &url, "--out", &out, "--namespace", "Billing", "--check"]), 1, "stale");
    assert_eq!(std::fs::read_to_string(&out).unwrap(), format!("{text}// edited\n"), "--check writes nothing");
    assert_eq!(command(&["--url", &url, "--out", &scratch.file("missing.rs"), "--check"]), 1, "missing is stale");
    assert!(!Path::new(&scratch.file("missing.rs")).exists());
    assert_eq!(command(&["--url", &url, "--out", &out, "--collection", "[Kit].[Nope]"]), 1, "names nothing");
}

#[test]
fn the_command_generates_several_databases() {
    let servers = servers();
    let golden = golden_database(&servers);
    let other = Database::create(&servers, "rust_codegen_other");
    let conn = mnemic::blocking::Connection::connect_with(&other.config()).unwrap();
    conn.execute("BEGIN MIGRATION 0").unwrap();
    conn.execute("CREATE COLLECTION [Shop].[Products] WITH SCHEMA ([Sku] STRING PRIMARY KEY)").unwrap();
    conn.execute("COMMIT MIGRATION").unwrap();
    conn.close().unwrap();
    let scratch = Scratch::new();
    let out = scratch.file("{database}.rs");
    let server_level = database_url(&servers.url, "");
    assert_eq!(
        command(&["--url", &server_level, "--out", &out, "--database", &golden.name, "--database", &other.name]),
        0
    );
    let written = std::fs::read_to_string(scratch.file(&format!("{}.rs", golden.name))).unwrap();
    assert!(written.contains("pub enum BillingPayments {"));
    let shop = std::fs::read_to_string(scratch.file(&format!("{}.rs", other.name))).unwrap();
    assert!(shop.contains("pub struct ShopProducts {") && !shop.contains("Billing"), "{shop}");
    assert!(shop.contains(&format!("database '{}', schema level 1.", other.name)), "{shop}");
}

#[test]
fn the_command_reaches_a_tls_server_through_its_fingerprint() {
    let servers = servers();
    let fingerprint: mnemic::CertificateFingerprint = servers.fingerprint.parse().unwrap();
    let name = unique("rust_codegen_tls");
    let trusted = |database: &str| config(&servers.tls_url, database).with_certificate_fingerprint(fingerprint);
    let server = mnemic::blocking::Connection::connect_with(&trusted("")).unwrap();
    server.execute(format!("CREATE DATABASE [{name}]")).unwrap();
    let conn = mnemic::blocking::Connection::connect_with(&trusted(&name)).unwrap();
    conn.execute("BEGIN MIGRATION 0").unwrap();
    conn.execute("CREATE COLLECTION [Shop].[Products] WITH SCHEMA ([Sku] STRING PRIMARY KEY)").unwrap();
    conn.execute("COMMIT MIGRATION").unwrap();
    conn.close().unwrap();
    let scratch = Scratch::new();
    let url = database_url(&servers.tls_url, &name);
    let refused = command(&["--url", &url, "--out", &scratch.file("refused.rs")]);
    let by_option =
        command(&["--url", &url, "--out", &scratch.file("option.rs"), "--fingerprint", &servers.fingerprint]);
    let in_url = format!("{url}?fingerprint={}", servers.fingerprint.to_lowercase());
    let by_url = command(&["--url", &in_url, "--out", &scratch.file("url.rs")]);
    let _ = server.execute(format!("DROP DATABASE [{name}]"));
    assert_eq!(refused, 1, "the platform's trust store refuses the server's own certificate");
    assert_eq!((by_option, by_url), (0, 0), "--fingerprint, and the URL's fingerprint");
    for file in ["option.rs", "url.rs"] {
        let text = std::fs::read_to_string(scratch.file(file)).unwrap();
        assert!(text.contains("impl mnemic::Collection for ShopProducts {"), "{file}: {text}");
    }
}
