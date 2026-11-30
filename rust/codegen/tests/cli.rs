// SPDX-License-Identifier: Apache-2.0

//! The command's options and exit codes (`conventions.md#code-generation`): `2`, before it connects, for an option
//! missing, unknown or malformed, a URL that does not parse included, authorities that are no certificate, a fingerprint or
//! authorities on a URL without TLS or both together, a collection not written `[Namespace].[Name]` and an empty name;
//! `1` when the server cannot be reached; `0` for `--help`. Every test runs the command with the environment it
//! names and no other, so a variable the caller's shell exports changes no outcome.

use std::ffi::OsString;

use mnemic_codegen::cli::main_with;

/// The command's exit code over these arguments, with every environment variable unset.
fn run(arguments: &[&str]) -> i32 {
    let mut all = vec![OsString::from("mnemic-codegen")];
    all.extend(arguments.iter().map(OsString::from));
    main_with(all, |_| None)
}

#[test]
fn a_missing_unknown_or_malformed_option_exits_with_2() {
    let out = std::env::temp_dir().join("mnemic-codegen-cli-test.rs");
    let out = out.to_str().unwrap();
    let key = rcgen::KeyPair::generate().unwrap();
    let certificate =
        rcgen::CertificateParams::new(vec!["db.example.com".to_owned()]).unwrap().self_signed(&key).unwrap();
    let authority = std::env::temp_dir().join(format!("mnemic-codegen-cli-authority-{}.pem", std::process::id()));
    std::fs::write(&authority, certificate.pem()).unwrap();
    let authority = authority.to_str().unwrap().to_owned();
    let empty = std::env::temp_dir().join(format!("mnemic-codegen-cli-no-certificate-{}.pem", std::process::id()));
    std::fs::write(&empty, "no certificate here\n").unwrap();
    let empty = empty.to_str().unwrap().to_owned();
    // A CERTIFICATE block whose DER is no certificate, alone and after one that is.
    let block = "-----BEGIN CERTIFICATE-----\nAAECAwQFBgcICQ==\n-----END CERTIFICATE-----\n";
    let malformed = std::env::temp_dir().join(format!("mnemic-codegen-cli-malformed-{}.pem", std::process::id()));
    std::fs::write(&malformed, block).unwrap();
    let malformed = malformed.to_str().unwrap().to_owned();
    let mixed = std::env::temp_dir().join(format!("mnemic-codegen-cli-mixed-{}.pem", std::process::id()));
    std::fs::write(&mixed, format!("{}{block}", certificate.pem())).unwrap();
    let mixed = mixed.to_str().unwrap().to_owned();
    for arguments in [
        vec!["--out", out],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop"],
        vec!["--url", "ftp://db.example.com/shop", "--out", out],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/", "--out", out],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--database", "a", "--database", "b"],
        vec!["--url", "", "--out", out],
        vec!["--url", "tcps://sa:pw@127.0.0.1:1/shop", "--out", out, "--fingerprint", "not-a-fingerprint"],
        vec!["--url", "tcps://sa:pw@127.0.0.1:1/shop", "--out", out, "--fingerprint", ""],
        vec!["--url", "tcps://sa:pw@127.0.0.1:1/shop", "--out", out, "--ca-file", ""],
        vec!["--url", "tcps://sa:pw@127.0.0.1:1/shop", "--out", out, "--ca-file", "/nowhere/authority.pem"],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--colour"],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out"],
        vec!["--check=yes", "--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out],
        vec!["--help=1"],
        // A value that begins with a dash is written after a `=`, and the command takes no argument.
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", "-x.rs"],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--", "extra"],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "extra"],
        // A fingerprint or authorities on a URL without TLS, and both together, which trust a server two ways, the URL's
        // fingerprint among them, and a fingerprint that names another key than the URL's.
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--fingerprint", &"AB".repeat(32)],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--ca-file", authority.as_str()],
        vec![
            "--url",
            "tcps://sa:pw@127.0.0.1:1/shop",
            "--out",
            out,
            "--fingerprint",
            &"AB".repeat(32),
            "--ca-file",
            authority.as_str(),
        ],
        vec![
            "--url",
            "tcps://sa:pw@127.0.0.1:1/shop?fingerprint=ABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABAB",
            "--out",
            out,
            "--ca-file",
            authority.as_str(),
        ],
        vec![
            "--url",
            "tcps://sa:pw@127.0.0.1:1/shop?fingerprint=ABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABAB",
            "--out",
            out,
            "--fingerprint",
            &"CD".repeat(32),
        ],
        vec!["--url", "tcps://sa:pw@127.0.0.1:1/shop", "--out", out, "--fingerprint", &"AB ".repeat(32)],
        // A CA file that holds no certificate, or a CERTIFICATE block that is none.
        vec!["--url", "tcps://sa:pw@127.0.0.1:1/shop", "--out", out, "--ca-file", empty.as_str()],
        vec!["--url", "tcps://sa:pw@127.0.0.1:1/shop", "--out", out, "--ca-file", malformed.as_str()],
        vec!["--url", "tcps://sa:pw@127.0.0.1:1/shop", "--out", out, "--ca-file", mixed.as_str()],
        // A collection not written [Namespace].[Name], each part bracketed by the bracket rule, and an empty namespace
        // or database.
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--collection", "Products"],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--collection", "[Shop]"],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--collection", "Shop.Products"],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--collection", "[Shop].Products"],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--collection", "[Shop].[]"],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--collection", "[\u{a0}].[Products]"],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--collection", "[Shop].[Products].[Id]"],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--collection", " [Shop].[Products]"],
        // One name holding `].[`, whose `]` is doubled, names no namespace.
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--collection", "[Shop]].[Orders]"],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--namespace", ""],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--database", " "],
        vec!["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", ""],
    ] {
        assert_eq!(run(&arguments), 2, "{arguments:?}");
    }
    for file in [&authority, &empty, &malformed, &mixed] {
        let _ = std::fs::remove_file(file);
    }
}

#[test]
fn a_server_that_cannot_be_reached_exits_with_1_and_help_with_0() {
    let out = std::env::temp_dir().join("mnemic-codegen-cli-unreachable-{database}.rs");
    let out = out.to_str().unwrap();
    assert_eq!(run(&["--url=tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--database", "a", "--database", "b"]), 1);
    // A namespace whose name holds brackets is written with each ] doubled, and the option is read so.
    assert_eq!(run(&["--url=tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--collection", "[Sales [EU]]].[Orders]"]), 1);
    // A value that begins with a dash after a `=`, and a `--` that ends the options.
    assert_eq!(run(&["--url=tcp://sa:pw@127.0.0.1:1/shop", "--out=-x.rs"]), 1);
    assert_eq!(run(&["--url=tcp://sa:pw@127.0.0.1:1/shop", "--out", out, "--"]), 1);
    // A URL's fingerprint, alone and beside the same one in another spelling.
    let url = format!("--url=tcps://sa:pw@127.0.0.1:1/shop?fingerprint={}", "AB".repeat(32));
    assert_eq!(run(&[&url, "--out", out]), 1);
    assert_eq!(run(&[&url, "--out", out, "--fingerprint", &vec!["ab"; 32].join(":")]), 1);
    assert_eq!(run(&["--help"]), 0);
}

/// The installed command's exit code and standard error over these arguments, with `MNEMIC_URL`, `MNEMIC_TLS_FINGERPRINT` and
/// `RUSTFMT` set as `variables` gives them and unset otherwise.
fn command(arguments: &[&str], variables: &[(&str, &std::ffi::OsStr)]) -> (i32, String) {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_mnemic-codegen"));
    command.args(arguments).env_remove("MNEMIC_URL").env_remove("MNEMIC_TLS_FINGERPRINT").env_remove("RUSTFMT");
    for (name, value) in variables {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    (output.status.code().unwrap(), String::from_utf8_lossy(&output.stderr).into_owned())
}

#[test]
fn an_option_or_a_set_variable_is_used_as_given_and_only_an_unset_variable_means_no_value() {
    let out = std::env::temp_dir().join("mnemic-codegen-cli-environment.rs");
    let out = out.to_str().unwrap();
    let tcp = "tcp://sa:pw@127.0.0.1:1/shop";
    let tcps = "tcps://sa:pw@127.0.0.1:1/shop";
    let fingerprint = "AB".repeat(32);
    let os = std::ffi::OsStr::new;
    for (arguments, variables, source) in [
        (&["--url", ""][..], &[("MNEMIC_URL", os(tcp))][..], "--url"),
        (&["--url", tcps, "--fingerprint", ""], &[("MNEMIC_TLS_FINGERPRINT", os(&fingerprint))], "--fingerprint"),
        (&["--url", tcp, "--fingerprint", ""], &[], "--fingerprint"),
        (&[], &[("MNEMIC_URL", os(""))], "MNEMIC_URL"),
        (&["--url", tcps], &[("MNEMIC_TLS_FINGERPRINT", os(""))], "MNEMIC_TLS_FINGERPRINT"),
        (&["--url", tcp], &[("MNEMIC_TLS_FINGERPRINT", os(""))], "MNEMIC_TLS_FINGERPRINT"),
        (&[], &[("MNEMIC_URL", os(tcps)), ("MNEMIC_TLS_FINGERPRINT", os(" "))], "MNEMIC_TLS_FINGERPRINT"),
        (&["--url", tcp], &[("RUSTFMT", os(""))], "RUSTFMT"),
    ] {
        let arguments = [arguments, &["--out", out]].concat();
        let (code, stderr) = command(&arguments, variables);
        assert_eq!(code, 2, "{arguments:?} {variables:?}: {stderr}");
        assert!(stderr.starts_with(source), "the refusal names {source}: {stderr}");
    }
    assert_eq!(command(&["--out", out], &[("MNEMIC_URL", os(tcp))]).0, 1, "MNEMIC_URL, unreachable");
    assert_eq!(command(&["--out", out, "--url", tcp], &[("MNEMIC_URL", os(""))]).0, 1, "--url leaves it unread");
    assert_eq!(
        command(&["--out", out, "--url", tcps], &[]).0,
        1,
        "an unset MNEMIC_TLS_FINGERPRINT gives no fingerprint"
    );
}

/// An environment value no `String` holds: a byte that is no UTF-8 on Unix, an unpaired surrogate on Windows.
#[test]
#[cfg(any(unix, windows))]
fn a_variable_that_is_not_unicode_is_set_and_malformed() {
    #[cfg(unix)]
    let value: OsString = std::os::unix::ffi::OsStringExt::from_vec(vec![b'x', 0xff]);
    #[cfg(windows)]
    let value: OsString = std::os::windows::ffi::OsStringExt::from_wide(&[u16::from(b'x'), 0xd800]);
    let out = std::env::temp_dir().join("mnemic-codegen-cli-not-unicode.rs");
    let out = out.to_str().unwrap();
    let tcps = std::ffi::OsStr::new("tcps://sa:pw@127.0.0.1:1/shop");
    for variables in
        [&[("MNEMIC_URL", value.as_os_str())][..], &[("MNEMIC_URL", tcps), ("MNEMIC_TLS_FINGERPRINT", &value)]]
    {
        let variable = variables.last().unwrap().0;
        let (code, stderr) = command(&["--out", out], variables);
        assert_eq!(code, 2, "{variable}: {stderr}");
        assert!(stderr.starts_with(variable), "the refusal names {variable}: {stderr}");
    }
}
