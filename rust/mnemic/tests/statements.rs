// SPDX-License-Identifier: Apache-2.0

//! URLs and certificate fingerprints, names and statements, the binding rules and the readings: everything the client
//! refuses or decides before it opens a socket.

use std::time::Duration;

use mnemic::protocol::Param;
use mnemic::{
    CertificateFingerprint, Config, DateOnly, DateTime, Decimal, Elements, Error, FromValue, Name, Null, Statement,
    TimeOnly, ToParameter, Uuid, Value, mql, quote_name,
};

fn refused<T: std::fmt::Debug>(result: mnemic::Result<T>) -> String {
    match result {
        Err(Error::Refused(r)) => r.message().to_owned(),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn urls_read_by_the_shared_grammar() {
    let c = Config::parse("tcps://app:s3cret@db.example.com/shop").unwrap();
    assert_eq!(
        (c.host(), c.port(), c.database(), c.user(), c.is_tls()),
        ("db.example.com", 5150, "shop", Some("app"), true)
    );
    let c = Config::parse("tcp://app:p%40ss@[::1]:6000/").unwrap();
    assert_eq!((c.host(), c.port(), c.database(), c.is_tls()), ("::1", 6000, "", false));
    let c = Config::parse("TCPS://app@db.example.com:5150/my%20db").unwrap();
    assert_eq!((c.database(), c.user()), ("my db", Some("app")));
    let c = Config::parse("tcp://u:a:b:c@h").unwrap();
    assert_eq!((c.user(), c.password(), c.port(), c.database()), (Some("u"), Some("a:b:c"), 5150, ""));
    let c = Config::parse("tcp://%E2%82%AC:x@127.0.0.1:00080/%e2%82%ac").unwrap();
    assert_eq!((c.user(), c.port(), c.database()), (Some("€"), 80, "€"));
}

#[test]
fn urls_the_grammar_refuses_are_refused() {
    for url in [
        "http://h/db",
        "tcp:/h/db",
        "h:5150/db",
        "tcp://h/db?x=1",
        "tcp://h/db#f",
        "tcp://h/shop/x",
        "tcp://h/shop/",
        "tcp://a@b@h/db",
        "tcp://u:p%4@h/db",
        "tcp://u:p%zz@h/db",
        "tcp://h/%ff",
        "tcp:///db",
        "tcp://:5150/db",
        "tcp://[]/db",
        "tcp://[127.0.0.1]/db",
        "tcp://[fe80::1%25eth0]/db",
        "tcp://[::1/db",
        "tcp://[::1]x/db",
        "tcp://h:/db",
        "tcp://h:0/db",
        "tcp://h:65536/db",
        "tcp://h:123456/db",
        "tcp://h:12a/db",
        "tcp://h%41/db",
        "tcp://::1/db",
    ] {
        let message = refused(Config::parse(url));
        assert!(message.contains("URL"), "{url}: {message}");
    }
}

#[test]
fn tls_options_on_a_plain_url_are_refused_before_a_socket_opens() {
    let fingerprint: CertificateFingerprint = "00".repeat(32).parse().unwrap();
    let config = Config::parse("tcp://u:p@127.0.0.1:1/db").unwrap().with_certificate_fingerprint(fingerprint);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let message = refused(runtime.block_on(mnemic::Connection::connect_with(&config)));
    assert!(message.contains("tcps://"), "{message}");
    let message = refused(mnemic::blocking::Connection::connect_with(&config));
    assert!(message.contains("tcps://"), "{message}");
}

/// Hexadecimal digits written with a `:` between every two pairs.
fn colons(digits: &str) -> String {
    digits.as_bytes().chunks(2).map(|pair| std::str::from_utf8(pair).unwrap()).collect::<Vec<_>>().join(":")
}

#[test]
fn fingerprints_are_64_hexadecimal_digits_with_an_optional_colon_between_two_pairs() {
    let digits = "B38E06C74F0C85F11204E5418B9CF9B97966A7939223AB39BFE0738D36235E44";
    for text in [
        digits.to_owned(),
        digits.to_lowercase(),
        colons(digits),
        colons(&digits.to_lowercase()),
        format!("B3:8E:06C7:{}", &digits[8..]),
    ] {
        let fingerprint: CertificateFingerprint = text.parse().unwrap_or_else(|e| panic!("{text}: {e}"));
        assert_eq!(fingerprint.to_string(), digits, "{text}");
    }
    let colon_inside_a_pair = format!("B:38E{}", &digits[4..]);
    let bad = [
        String::new(),
        "abc".to_owned(),
        "0".repeat(63),
        "0".repeat(65),
        format!("{}g", "0".repeat(63)),
        colons(digits).replace(':', " "),
        format!("{digits} "),
        format!(" {digits}"),
        format!(":{digits}"),
        format!("{digits}:"),
        format!("{}:", colons(digits)),
        colons(digits).replacen(':', "::", 1),
        colon_inside_a_pair,
        format!("{}4:4", &digits[..62]),
    ];
    let read: Vec<_> = bad.iter().filter(|text| text.parse::<CertificateFingerprint>().is_ok()).collect();
    assert!(read.is_empty(), "read as fingerprints: {read:#?}");
    for text in &bad {
        let message = refused(text.parse::<CertificateFingerprint>());
        assert!(message.contains("fingerprint"), "{text:?}: {message}");
    }
}

#[test]
fn a_urls_fingerprint_reads_as_its_bytes_and_counts_as_the_options() {
    let digits = "AB".repeat(32);
    let config = Config::parse(&format!("tcps://u:p@127.0.0.1:1/db?fingerprint={}", colons(&digits))).unwrap();
    assert_eq!(config.certificate_fingerprint().map(ToString::to_string), Some(digits.clone()));
    assert_eq!(Config::parse("tcps://u:p@127.0.0.1:1/db").unwrap().certificate_fingerprint(), None);
    let option: CertificateFingerprint = digits.parse().unwrap();
    let alone = Config::parse("tcps://u:p@127.0.0.1:1/db").unwrap().with_certificate_fingerprint(option);
    assert_eq!(alone.certificate_fingerprint(), Some(&option));
    // A database and credentials given later keep the URL's fingerprint.
    let rebound = config.clone().with_database("other").with_credentials("a", "b");
    assert_eq!(rebound.certificate_fingerprint(), config.certificate_fingerprint());
}

/// What connecting with `config` fails with, through both APIs; nothing listens on its port.
fn connect_failures(config: &Config) -> [Error; 2] {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let asynchronous = runtime.block_on(mnemic::Connection::connect_with(config)).unwrap_err();
    let blocking = mnemic::blocking::Connection::connect_with(config).unwrap_err();
    [asynchronous, blocking]
}

#[test]
fn a_fingerprint_in_the_url_and_the_options_must_name_the_same_bytes_before_a_socket_opens() {
    let digits = "AB".repeat(32);
    let url = format!("tcps://u:p@127.0.0.1:1/db?fingerprint={digits}");
    // The same bytes in another spelling: the client goes on to connect, which fails here as nothing listens.
    let same: CertificateFingerprint = colons(&digits.to_lowercase()).parse().unwrap();
    for error in connect_failures(&Config::parse(&url).unwrap().with_certificate_fingerprint(same)) {
        assert!(matches!(error, Error::Connection(_)), "the same fingerprint twice is one: {error:?}");
    }
    let other: CertificateFingerprint = "CD".repeat(32).parse().unwrap();
    for error in connect_failures(&Config::parse(&url).unwrap().with_certificate_fingerprint(other)) {
        let message = refused::<()>(Err(error));
        assert!(message.contains(&digits) && message.contains(&"CD".repeat(32)), "{message}");
    }
}

#[test]
fn a_fingerprint_beside_root_certificates_is_refused_before_a_socket_opens() {
    let key = rcgen::KeyPair::generate().unwrap();
    let authority = rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap().self_signed(&key).unwrap();
    let authority = authority.der().clone();
    let fingerprint: CertificateFingerprint = "AB".repeat(32).parse().unwrap();
    let url = Config::parse(&format!("tcps://u:p@127.0.0.1:1/db?fingerprint={fingerprint}")).unwrap();
    let plain = Config::parse("tcps://u:p@127.0.0.1:1/db").unwrap();
    for (case, config) in [
        ("the URL's beside roots", url.clone().with_root_certificates([authority.clone()])),
        ("the URL's beside extra roots", url.with_extra_root_certificates([authority.clone()])),
        (
            "an option beside roots",
            plain.clone().with_certificate_fingerprint(fingerprint).with_root_certificates([authority.clone()]),
        ),
        (
            "roots beside an option",
            plain.with_extra_root_certificates([authority.clone()]).with_certificate_fingerprint(fingerprint),
        ),
    ] {
        for error in connect_failures(&config) {
            let message = refused::<()>(Err(error));
            assert!(message.contains("fingerprint") && message.contains("root"), "{case}: {message}");
        }
    }
}

#[test]
fn names_are_bracketed_with_each_closing_bracket_doubled() {
    for (name, text) in [
        ("Orders", "[Orders]"),
        ("a b;c--", "[a b;c--]"),
        ("O'Brien", "[O'Brien]"),
        ("it''s", "[it''s]"),
        ("a]]b", "[a]]]]b]"),
        ("x[y]z", "[x[y]]z]"),
        ("[unclosed", "[[unclosed]"),
        ("]", "[]]]"),
    ] {
        assert_eq!(quote_name(name).unwrap(), text, "{name}");
    }
    // Only what MQL reads as no name is refused, by the rule names.json gives it.
    for (bad, rule) in [("", "empty"), (" ", "white-space"), ("\t\u{3000}", "white-space"), ("x\0y", "nul")] {
        match quote_name(bad) {
            Err(Error::Refused(r)) => assert_eq!(r.rule(), Some(rule), "{bad:?}: {}", r.message()),
            other => panic!("{bad:?}: {other:?}"),
        }
    }
    assert_eq!(Name::new(["Sales [EU]", "Orders"]).unwrap().as_str(), "[Sales [EU]]].[Orders]");
    refused(Name::new(Vec::<&str>::new()));
}

#[test]
fn the_macro_binds_every_value_as_a_parameter() {
    let minimum = Decimal::from(100);
    let status = "open";
    let table = Name::new(["Shop", "Orders"]).unwrap();
    let statement =
        mql!("FROM {table} WHERE [Total] > {minimum} AND [Status] = {} AND [Note] = {note}", status, note = "it's");
    statement.check().unwrap();
    assert_eq!(statement.text(), "FROM [Shop].[Orders] WHERE [Total] > @p1 AND [Status] = @p2 AND [Note] = @p3");
    let values: Vec<_> = statement.parameters().iter().map(|p| (p.name.as_str(), p.value.clone())).collect();
    assert_eq!(
        values,
        [("p1", Param::Decimal(minimum)), ("p2", Param::String("open".into())), ("p3", Param::String("it's".into()))]
    );
}

#[test]
fn generated_names_skip_names_the_text_uses() {
    let id = 7;
    let statement = mql!("FROM [A].[B] WHERE [Id] = {id} OR [Other] = @p1", id = id);
    // The text names @p1, so the value takes @p2; @p1 stays the caller's to bind.
    assert_eq!(statement.text(), "FROM [A].[B] WHERE [Id] = @p2 OR [Other] = @p1");
    assert_eq!(statement.parameters()[0].name, "p2");
}

#[test]
fn statements_compose_with_their_values_still_parameters() {
    let (low, high) = (1i64, 9i64);
    let filter = mql!("[Id] BETWEEN {low} AND {high}");
    let outer = mql!("FROM [A].[B] WHERE {filter} AND [Kind] = {}", "x");
    assert_eq!(outer.text(), "FROM [A].[B] WHERE [Id] BETWEEN @p1 AND @p2 AND [Kind] = @p3");
    assert_eq!(outer.parameters().len(), 3);
    let braces = mql!("FROM [A].[B] WHERE [Doc] = {{}}");
    assert_eq!(braces.text(), "FROM [A].[B] WHERE [Doc] = {}");
}

#[test]
fn the_builder_refuses_values_where_no_parameter_can_stand() {
    let build = |parts: &[(&str, bool)]| {
        let mut builder = Statement::builder();
        for (text, is_value) in parts {
            if *is_value {
                builder.value(&1i32);
            } else {
                builder.text(text);
            }
        }
        builder.build()
    };
    for parts in [
        &[("WHERE [Name] = '", false), ("", true), ("'", false)][..],
        &[("WHERE [", false), ("", true), ("] = 1", false)][..],
        &[("-- ", false), ("", true)][..],
        &[("/* ", false), ("", true), (" */", false)][..],
        &[("/* a /* nested */ ", false), ("", true), (" */", false)][..],
        &[("-- a line feed, not a carriage return, ends it\u{2028}", false), ("", true)][..],
        &[("WHERE x", false), ("", true)][..],
        &[("WHERE ", false), ("", true), ("x", false)][..],
        &[("WHERE ", false), ("", true), ("", false), ("", true)][..],
        &[("WHERE 'open", false)][..],
        &[("WHERE [open", false)][..],
        &[("WHERE /* open", false)][..],
    ] {
        refused(build(parts));
    }
    // A line comment may end the text, and an apostrophe or a doubled bracket inside a name hides nothing after it.
    build(&[("WHERE [O'Brien] = ", false), ("", true), (" -- done", false)]).unwrap();
    build(&[("WHERE [a]]b] = ", false), ("", true)]).unwrap();
    // A carriage return ends a line comment as a line feed does, and a block comment ends where its nesting does.
    build(&[("FROM [A].[B] -- a comment\rWHERE [N] = ", false), ("", true)]).unwrap();
    build(&[("/* a /* nested */ comment */ FROM [A].[B] WHERE [N] = ", false), ("", true)]).unwrap();
    // After a colon a bracket that a no-break space follows opens a name, where no value stands, while a value
    // inside an array stands where a parameter does.
    refused(build(&[("SET ([Copy]: [\u{00A0}", false), ("", true), ("])", false)]));
    build(&[("SET ([Copy]: [", false), ("", true), ("])", false)]).unwrap();
}

#[test]
fn values_stand_inside_array_literals_and_names_hide_no_parameter() {
    let (a, b) = ("x", "y");
    let statement = mql!(
        "UPDATE [O'Brien].[a]]b] SET ([Tags]: [{a}, {b}], ALTER [List] (APPEND [{a}], INSERT [{b}] AT 0, \
         REPLACE [{a}] AT 1)) WHERE [Id] = {}",
        1
    );
    statement.check().unwrap();
    assert_eq!(
        statement.text(),
        "UPDATE [O'Brien].[a]]b] SET ([Tags]: [@p1, @p2], ALTER [List] (APPEND [@p3], INSERT [@p4] AT 0, \
         REPLACE [@p5] AT 1)) WHERE [Id] = @p6"
    );
    // What looks like a parameter inside a name is the name's, so the values skip no number for it.
    let statement = mql!("FROM [it's @p1] WHERE [a]]@p2] = {}", 1);
    assert_eq!(statement.text(), "FROM [it's @p1] WHERE [a]]@p2] = @p1");
    // A parameter of the text's own inside an array is skipped.
    let statement = mql!("INSERT INTO [A].[B] ([Tags]: [@p1, {}])", "z");
    assert_eq!(statement.text(), "INSERT INTO [A].[B] ([Tags]: [@p1, @p2])");
}

#[test]
fn a_composed_statement_decides_what_a_bracket_after_it_opens() {
    // A statement may end with an edit verb, a colon or DEFAULT, or leave an array open after a comma, so what the
    // `[` after it opens is the builder's to read in the whole text, never the format string's.
    let tag = "new";
    let edit = mql!("ALTER [Tags] (APPEND");
    let statement = mql!("UPDATE [A].[B] SET ({edit} [{tag}])) WHERE [Id] = 1");
    statement.check().unwrap();
    assert_eq!(statement.text(), "UPDATE [A].[B] SET (ALTER [Tags] (APPEND [@p1])) WHERE [Id] = 1");
    let built = Statement::builder()
        .text("UPDATE [A].[B] SET (")
        .interpolate(&edit)
        .text(" [")
        .value(&tag)
        .text("])) WHERE [Id] = 1")
        .build()
        .unwrap();
    assert_eq!(built.text(), statement.text());
    let open = mql!("INSERT INTO [A].[B] ([Tags]: [{}", "a");
    let statement = mql!("{open}, [{tag}]])");
    assert_eq!(statement.text(), "INSERT INTO [A].[B] ([Tags]: [@p1, [@p2]])");
    // What the builder then reads as a name holding a value it refuses, as the macro does what the format string
    // alone decides.
    let field = Name::new(["Tags"]).unwrap();
    refused(mql!("UPDATE [A].[B] SET ({field} [{tag}])").check());
}

#[test]
fn the_type_decides_the_tag() {
    let tag = |p: &dyn ToParameter| p.to_parameter().unwrap();
    assert_eq!(tag(&true), Param::Bool(true));
    assert_eq!(tag(&-1i8), Param::Int8(-1));
    assert_eq!(tag(&300i16), Param::Int16(300));
    assert_eq!(tag(&7i32), Param::Int32(7));
    assert_eq!(tag(&7i64), Param::Int64(7));
    assert_eq!(tag(&7isize), Param::Int64(7));
    assert_eq!(tag(&255u8), Param::Int16(255));
    assert_eq!(tag(&65_535u16), Param::Int32(65_535));
    assert_eq!(tag(&u32::MAX), Param::Int64(i64::from(u32::MAX)));
    assert_eq!(tag(&1u64), Param::Decimal(Decimal::from(1u64)));
    assert_eq!(tag(&u64::MAX), Param::Decimal(Decimal::from(u64::MAX)));
    assert_eq!(tag(&1usize), Param::Decimal(Decimal::from(1u64)));
    assert_eq!(tag(&-5i128), Param::Decimal(Decimal::from(-5i64)));
    assert!(((1u128 << 96).to_parameter()).is_err());
    assert_eq!(tag(&0.1f32), Param::Float64(f64::from(0.1f32)));
    assert_eq!(tag(&-0.0f64), Param::Float64(-0.0));
    assert_eq!(tag(&"hi"), Param::String("hi".into()));
    assert_eq!(tag(&String::from("hi")), Param::String("hi".into()));
    assert_eq!(tag(&&b"\x00\xff"[..]), Param::Bytes(vec![0, 255]));
    assert_eq!(tag(&vec![1u8]), Param::Bytes(vec![1]));
    assert_eq!(tag(&[0.25f32, -1.0]), Param::Vector(vec![0.25, -1.0]));
    assert_eq!(tag(&None::<i32>), Param::Null);
    assert_eq!(tag(&Some(3i32)), Param::Int32(3));
    assert_eq!(tag(&Null), Param::Null);
    assert_eq!(tag(&Uuid::NIL), Param::Guid(Uuid::NIL));
    let at: DateTime = "2024-06-15T10:30:45.1234567+02:00".parse().unwrap();
    assert_eq!(tag(&at), Param::DateTime(at));
    for vector in [vec![], vec![f32::NAN], vec![f32::INFINITY], vec![0.0; 32_769]] {
        assert!(vector.to_parameter().is_err(), "{} components", vector.len());
    }
}

#[test]
fn a_value_that_cannot_bind_is_refused_when_the_statement_is_sent() {
    let statement = Statement::new("FROM [A].[B] WHERE [V] = @v").bind("v", &vec![f32::NAN]);
    assert!(refused(statement.check()).contains("@v"));
    let statement = Statement::new("FROM [A].[B] WHERE [V] = @v").bind("v", &1).bind("@v", &2);
    assert!(refused(statement.check()).contains("twice"));
    let statement = Statement::new("FROM [A].[B]").with_page(0, 0);
    refused(statement.check());
    let statement =
        Statement::new("FROM [A].[B]").with_page(5, 10).with_total_count().with_timeout(Duration::from_secs(1));
    assert_eq!(statement.options().flags(), 0x05);
}

#[test]
fn values_read_as_types_that_hold_them_exactly() {
    assert_eq!(i64::from_value(&Value::Int16(-2)).unwrap(), -2);
    assert_eq!(i32::from_value(&Value::Int8(5)).unwrap(), 5);
    assert!(i32::from_value(&Value::Int64(5)).is_err());
    // A refusal names both types as written, with no article to get wrong.
    assert_eq!(refused(i16::from_value(&Value::Int32(5))), "INT32 does not read as i16");
    assert_eq!(refused(i16::from_value(&Value::Null)), "NULL does not read as i16; read it as an Option<i16>");
    // Exactly: the same bits, which a float comparison would only approximate.
    assert_eq!(f64::from_value(&Value::Float32(0.1)).unwrap().to_bits(), f64::from(0.1f32).to_bits());
    assert_eq!(f64::from_value(&Value::Int32(i32::MAX)).unwrap().to_bits(), f64::from(i32::MAX).to_bits());
    assert!(f64::from_value(&Value::Int64(1)).is_err());
    assert!(f32::from_value(&Value::Float64(1.0)).is_err());
    assert_eq!(Decimal::from_value(&Value::Int64(i64::MIN)).unwrap(), Decimal::from(i64::MIN));
    assert_eq!(Option::<i32>::from_value(&Value::Null).unwrap(), None);
    assert!(i32::from_value(&Value::Null).unwrap_err().to_string().contains("Option"));
    assert!(String::from_value(&Value::Bytes(vec![])).is_err());
    let Elements(items) = Elements::<i32>::from_value(&Value::Array(vec![Value::Int32(1), Value::Int32(-2)])).unwrap();
    assert_eq!(items, [1, -2]);
    assert_eq!(DateOnly::from_value(&Value::DateOnly(DateOnly::MAX)).unwrap(), DateOnly::MAX);
    assert_eq!(TimeOnly::from_value(&Value::TimeOnly(TimeOnly::MAX)).unwrap(), TimeOnly::MAX);
}

#[test]
fn an_array_element_is_never_null_and_an_empty_array_is_no_null() {
    let holding_null = Value::Array(vec![Value::Int32(1), Value::Null]);
    // A NULL element is refused as a value no array holds, whatever the element type, an Option included, so the
    // refusal never advises an Option it would refuse too.
    let never = "an ARRAY's element is never NULL";
    assert_eq!(refused(Elements::<i32>::from_value(&holding_null).map(|Elements(v)| v)), never);
    assert_eq!(refused(Elements::<Option<i32>>::from_value(&holding_null).map(|Elements(v)| v)), never);
    let nested = Value::Array(vec![Value::Array(vec![]), Value::Null]);
    assert_eq!(refused(Elements::<Elements<i32>>::from_value(&nested).map(|Elements(v)| v.len())), never);
    let Elements(present) = Elements::<Option<i32>>::from_value(&Value::Array(vec![Value::Int32(1)])).unwrap();
    assert_eq!(present, [Some(1)]);
    // An empty array is a value, and NULL is no empty array.
    let empty = Value::Array(vec![]);
    assert_eq!(Option::<Elements<i32>>::from_value(&empty).unwrap().map(|Elements(v)| v), Some(vec![]));
    assert!(Option::<Elements<i32>>::from_value(&Value::Null).unwrap().is_none());
    let null = refused(Elements::<i32>::from_value(&Value::Null).map(|Elements(v)| v));
    assert!(null.starts_with("NULL does not read as"), "{null}");
}

#[test]
fn decimals_keep_their_scale_and_the_sign_of_a_zero() {
    let one: Decimal = "1.0".parse().unwrap();
    let one_hundredths: Decimal = "1.00".parse().unwrap();
    assert_ne!(one, one_hundredths);
    assert!(one.eq_value(&one_hundredths));
    assert!(one < one_hundredths, "equal values order by their scale");
    let negative_zero: Decimal = "-0.00".parse().unwrap();
    assert_eq!(negative_zero.to_string(), "-0.00");
    assert!(negative_zero.is_sign_negative() && negative_zero.eq_value(&Decimal::ZERO));
    assert_eq!(
        "79228162514264337593543950335".parse::<Decimal>().unwrap().to_string(),
        "79228162514264337593543950335"
    );
    assert!("79228162514264337593543950336".parse::<Decimal>().is_err());
    assert!("0.00000000000000000000000000001".parse::<Decimal>().is_err());
    assert_eq!(one_hundredths.rescale(1).unwrap(), one);
    assert!("1.25".parse::<Decimal>().unwrap().rescale(1).is_err());
    for bad in ["", "-", "1.", ".5", "1e5", "1,5", "+-1"] {
        assert!(bad.parse::<Decimal>().is_err(), "{bad}");
    }
}

#[test]
fn datetimes_keep_their_ticks_and_offset() {
    let at: DateTime = "2024-06-15T10:30:45.1234567+02:00".parse().unwrap();
    assert_eq!(at.offset_minutes(), 120);
    assert_eq!(at.to_string(), "2024-06-15T10:30:45.1234567+02:00");
    let utc: DateTime = "2024-06-15T08:30:45.1234567Z".parse().unwrap();
    assert!(at.same_instant(&utc) && at != utc);
    assert!(DateTime::new(0, -1).is_err(), "a wall clock before 0001-01-01");
    assert!(DateTime::new(mnemic::protocol::MAX_TICKS, 1).is_err(), "a wall clock after 9999-12-31");
    assert!(DateTime::new(0, 841).is_err());
    assert!(DateTime::from_unix_nanos(150, 0).is_err(), "a fraction below 100 ns");
    assert_eq!(DateTime::from_unix_nanos(0, 0).unwrap(), DateTime::UNIX_EPOCH);
    assert!("2024-02-30T00:00:00Z".parse::<DateTime>().is_err());
    assert!("2023-02-29".parse::<DateOnly>().is_err());
    assert_eq!("2024-02-29".parse::<DateOnly>().unwrap().day_number(), 738_944);
    assert_eq!("12:34:56.7890123".parse::<TimeOnly>().unwrap().ticks(), 452_967_890_123);
}

#[cfg(feature = "jiff")]
#[test]
fn jiff_values_convert_only_when_nothing_changes() {
    use jiff::civil::{Date, Time};
    use jiff::tz::{Offset, TimeZone};
    use jiff::{Timestamp, ZonedDateTime};
    let zone = TimeZone::fixed(Offset::from_hours(2).unwrap());
    let at: ZonedDateTime =
        Date::new(2024, 6, 15).unwrap().at(10, 30, 45, 123_456_700).to_zoned_datetime(zone).unwrap();
    let Param::DateTime(bound) = at.to_parameter().unwrap() else { panic!() };
    assert_eq!(bound.to_string(), "2024-06-15T10:30:45.1234567+02:00");
    assert_eq!(ZonedDateTime::from_value(&Value::DateTime(bound)).unwrap(), at);
    assert!(at.timestamp().checked_add(jiff::SignedDuration::from_nanos(1)).unwrap().to_parameter().is_err());
    assert!(Timestamp::from_value(&Value::DateTime(bound)).is_err(), "a Timestamp would drop the offset");
    let seconds = Date::new(2024, 1, 1)
        .unwrap()
        .at(0, 0, 0, 0)
        .to_zoned_datetime(TimeZone::fixed(Offset::from_seconds(30).unwrap()))
        .unwrap();
    assert!(seconds.to_parameter().is_err());
    assert!(Date::new(-1, 1, 1).unwrap().to_parameter().is_err());
    assert!(Time::new(1, 2, 3, 50).unwrap().to_parameter().is_err());
    assert_eq!(Time::from_value(&Value::TimeOnly(TimeOnly::MAX)).unwrap(), Time::new(23, 59, 59, 999_999_900).unwrap());
}

#[cfg(feature = "time")]
#[test]
fn time_values_convert_only_when_nothing_changes() {
    use time::{Date, Month, OffsetDateTime, UtcOffset};
    let at = Date::from_calendar_date(2024, Month::June, 15)
        .unwrap()
        .with_hms_nano(10, 30, 45, 123_456_700)
        .unwrap()
        .assume_offset(UtcOffset::from_hms(2, 0, 0).unwrap());
    let Param::DateTime(bound) = at.to_parameter().unwrap() else { panic!() };
    assert_eq!(bound.to_string(), "2024-06-15T10:30:45.1234567+02:00");
    assert_eq!(OffsetDateTime::from_value(&Value::DateTime(bound)).unwrap(), at);
    assert!(at.replace_nanosecond(1).unwrap().to_parameter().is_err());
    assert!(at.replace_offset(UtcOffset::from_hms(0, 0, 1).unwrap()).to_parameter().is_err());
}

#[cfg(feature = "rust_decimal")]
#[test]
fn rust_decimal_values_convert_exactly_both_ways() {
    for text in ["0", "0.00", "1.00", "-12.345", "79228162514264337593543950335", "0.0000000000000000000000000001"] {
        let ours: Decimal = text.parse().unwrap();
        let theirs = rust_decimal::Decimal::from_value(&Value::Decimal(ours)).unwrap();
        assert_eq!(theirs.to_parameter().unwrap(), Param::Decimal(ours), "{text}");
    }
    // rust_decimal drops the sign of a zero, so reading one would change it.
    let negative_zero: Decimal = "-0.00".parse().unwrap();
    assert!(rust_decimal::Decimal::from_value(&Value::Decimal(negative_zero)).is_err());
}

#[cfg(feature = "uuid")]
#[test]
fn uuid_values_keep_their_bytes() {
    let ours: Uuid = "0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13".parse().unwrap();
    let theirs = uuid::Uuid::from_value(&Value::Guid(ours)).unwrap();
    assert_eq!(theirs.to_string(), ours.to_string());
    assert_eq!(theirs.to_parameter().unwrap(), Param::Guid(ours));
}
