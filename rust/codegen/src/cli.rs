// SPDX-License-Identifier: Apache-2.0

//! The command `mnemic-codegen`, with the options and exit codes every client's generator shares
//! (`conventions.md#code-generation`): `0` when it wrote the file or found it current; `1` when `--check` found it
//! stale or missing, the server could not be reached or refused or failed a request, or a selection names nothing the
//! catalog holds; and `2`, before it connects, when an option is missing, unknown or malformed: a URL from `--url` or
//! `MNEMIC_URL` that is empty, does not parse or names no database without `--database`, a blank `--database` or
//! `--namespace`, a `--collection` not written `[Namespace].[Name]`, a fingerprint from `--fingerprint` or
//! `MNEMIC_TLS_FINGERPRINT` that is empty, not written by the fingerprint grammar or names other bytes than the URL's,
//! an empty `--out` or `--ca-file`, a CA file that cannot be read, holds no certificate or holds a `CERTIFICATE` block
//! that is no certificate, an empty `RUSTFMT`, a fingerprint or a CA file with a `tcp://` URL, and a fingerprint, the
//! URL's included, with a CA file. An option, and a variable that is set, is used as given; only an unset variable
//! means its option has no value.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};

use mnemic::protocol::is_blank;
use mnemic::tls::{CertificateDer, PemObject};
use mnemic::{CertificateFingerprint, Config};

use crate::format::Rustfmt;
use crate::names::parse_name;
use crate::{Catalog, Error, Options, generate_unformatted};

const USAGE: &str = "\
usage: mnemic-codegen --out <file> [--url <url>] [--database <name>]... [--namespace <name>]... [--collection <name>]...
                      [--fingerprint <fingerprint>] [--ca-file <pem>] [--check]
       mnemic-codegen --help

Writes Rust types of a Mnemic database's collections from its catalog, which it reads through MQL.

  --url         The server's URL; MNEMIC_URL when absent.
  --out         The file to write; a {database} in it is the database's name.
  --database    A database to generate, instead of the URL's; repeated for several, each needing {database} in --out.
  --namespace   Generate only this namespace's collections, enums and named types; repeated for several.
  --collection  Generate only this collection, with the enums and named types it uses; repeated for several.
  --fingerprint The server certificate's fingerprint, for a tcps:// URL; MNEMIC_TLS_FINGERPRINT when absent.
  --ca-file     Certificate authorities to trust besides the platform's, as PEM, for a tcps:// URL instead of a
                fingerprint.
  --check       Write nothing, and fail when the file differs from what would be written.
  --help, -h    Print this help and exit, checking only the options given beside it.
";

/// The options as read from the command line.
#[derive(Debug, Default)]
struct Arguments {
    url: Option<String>,
    out: Option<String>,
    databases: Vec<String>,
    namespaces: Vec<String>,
    collections: Vec<String>,
    fingerprint: Option<String>,
    ca_file: Option<PathBuf>,
    check: bool,
    help: bool,
}

/// A failure of the command, with its exit code.
struct Exit {
    code: i32,
    message: String,
}

impl Exit {
    fn usage(message: impl Into<String>) -> Self {
        Self { code: 2, message: message.into() }
    }

    fn failed(error: &Error) -> Self {
        Self { code: 1, message: error.to_string() }
    }
}

/// Reads a command line as every client's generator reads it (`conventions.md#code-generation`): each option written
/// with two dashes, `-h` alone excepted, a valued option followed by its value as the next argument or after a `=`, and
/// `--check` and `--help` without a value. A next argument that begins with `-` and is more than the dash alone reads as
/// an option, never as the value before it, so such a value is written after a `=`, as in `--out=-x.rs`. A `--` ends the
/// options, and the command takes no other argument, after it or anywhere else. Each refusal names the option it reads.
fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Arguments, Exit> {
    let mut out = Arguments::default();
    let mut arguments = arguments.into_iter().skip(1);
    while let Some(argument) = arguments.next() {
        // A long option gives its value after its first `=`: the argument is cut there before either part is read as
        // text, so a value that is not UTF-8 is refused by the name of its option.
        let bytes = argument.as_encoded_bytes();
        let (option, inline) = match bytes.iter().position(|&b| b == b'=') {
            Some(at) if text(&bytes[..at]).is_some_and(|name| name.starts_with("--")) => {
                (text(&bytes[..at]), Some(text(&bytes[at + 1..])))
            }
            _ => (text(bytes), None),
        };
        let Some(option) = option else {
            return Err(Exit::usage(format!("the argument {} is not UTF-8", argument.to_string_lossy())));
        };
        let mut value = |name: &str| -> Result<String, Exit> {
            let not_text = || Exit::usage(format!("{name} takes UTF-8 text, and its value is not"));
            match inline {
                Some(value) => value.map(str::to_owned).ok_or_else(not_text),
                None => match arguments.next() {
                    Some(value) if !option_like(&value) => value.into_string().map_err(|_| not_text()),
                    _ => Err(Exit::usage(format!(
                        "{name} takes a value; one that begins with - is written {name}=<value>"
                    ))),
                },
            }
        };
        match option {
            "--url" => out.url = Some(value("--url")?),
            "--out" => out.out = Some(value("--out")?),
            "--database" => out.databases.push(value("--database")?),
            "--namespace" => out.namespaces.push(value("--namespace")?),
            "--collection" => out.collections.push(value("--collection")?),
            "--fingerprint" => out.fingerprint = Some(value("--fingerprint")?),
            "--ca-file" => out.ca_file = Some(PathBuf::from(value("--ca-file")?)),
            "--check" | "--help" if inline.is_some() => return Err(Exit::usage(format!("{option} takes no value"))),
            "--check" => out.check = true,
            "--help" | "-h" => out.help = true,
            "--" if inline.is_none() => {
                if let Some(argument) = arguments.next() {
                    return Err(no_argument(&argument));
                }
            }
            other if option_like(&argument) => return Err(Exit::usage(format!("the option {other} is unknown"))),
            _ => return Err(no_argument(&argument)),
        }
    }
    Ok(out)
}

/// These bytes of an argument as text, when they are UTF-8: the argument's encoded bytes cut only beside an ASCII `=`,
/// where UTF-8 text is cut whole.
fn text(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes).ok()
}

/// Whether an argument reads as an option: a `-` and anything after it.
fn option_like(argument: &OsStr) -> bool {
    let bytes = argument.as_encoded_bytes();
    bytes.len() > 1 && bytes[0] == b'-'
}

/// The refusal of an argument that is no option, which the command takes none of.
fn no_argument(argument: &OsStr) -> Exit {
    Exit::usage(format!("mnemic-codegen takes no argument {:?}", argument.to_string_lossy()))
}

/// The value of `option`, or of its environment variable `variable` when the option is absent, with the name of the
/// one that gave it; `None` only when the option is absent and the variable unset. Each is used as given, so an empty
/// value, from the option or from a variable that is set, is refused as what it names, `what`, never read as no value
/// nor replaced by the variable, an empty variable's refusal offering `remedy`; and a variable set to text that is not
/// Unicode is malformed, never unset.
fn option_or_variable(
    (option, given): (&'static str, Option<String>),
    variable: &'static str,
    what: &str,
    remedy: &str,
    environment: &dyn Fn(&str) -> Option<OsString>,
) -> Result<Option<(&'static str, String)>, Exit> {
    let (source, value) = match given {
        Some(value) => (option, value),
        None => match environment(variable) {
            None => return Ok(None),
            Some(value) => {
                let value = value.into_string().map_err(|_| {
                    Exit::usage(format!("{variable} is set to text that is not Unicode, which is {what}"))
                })?;
                (variable, value)
            }
        },
    };
    if value.is_empty() {
        let refusal = if source == variable {
            format!("{variable} is set but empty, which is {what}: {remedy}")
        } else {
            format!("{option} is empty, which is {what}")
        };
        return Err(Exit::usage(refusal));
    }
    Ok(Some((source, value)))
}

/// Runs the command with these arguments, the program's name first, and returns its exit code, reading `MNEMIC_URL`,
/// `MNEMIC_TLS_FINGERPRINT` and `RUSTFMT` from the process environment.
pub fn main(arguments: impl IntoIterator<Item = OsString>) -> i32 {
    main_with(arguments, |name| std::env::var_os(name))
}

/// [`main`], reading the environment's variables through `environment`, which gives a variable's value as it is set,
/// or `None` when it is unset: the command runs as it would in a process whose environment holds those variables and
/// no others, whatever the caller's own holds.
pub fn main_with(arguments: impl IntoIterator<Item = OsString>, environment: impl Fn(&str) -> Option<OsString>) -> i32 {
    match run(arguments, &environment) {
        Ok(()) => 0,
        Err(exit) => {
            let _ = writeln!(std::io::stderr(), "{}", exit.message);
            if exit.code == 2 {
                let _ = write!(std::io::stderr(), "\n{USAGE}");
            }
            exit.code
        }
    }
}

/// The command over these arguments, run once every value given passed its checks ([`checked`]): the help, or each
/// database's file written, or checked with `--check`.
fn run(
    arguments: impl IntoIterator<Item = OsString>,
    environment: &dyn Fn(&str) -> Option<OsString>,
) -> Result<(), Exit> {
    let Some(command) = checked(parse(arguments)?, environment)? else {
        let _ = write!(std::io::stdout(), "{USAGE}");
        return Ok(());
    };
    let mut stale = Vec::new();
    for database in &command.databases {
        let path = PathBuf::from(command.out.replace("{database}", database));
        let config = command.config.clone().with_database(database.as_str());
        let source = generated(&config, &command.options, &command.rustfmt).map_err(|e| Exit::failed(&e))?;
        if command.check {
            match std::fs::read(&path) {
                Ok(written) if written == source.as_bytes() => {}
                _ => stale.push(path.display().to_string()),
            }
            continue;
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .map_err(|e| Exit::failed(&Error::new(format!("{}: {e}", parent.display()))))?;
        }
        std::fs::write(&path, source).map_err(|e| Exit::failed(&Error::new(format!("{}: {e}", path.display()))))?;
    }
    if stale.is_empty() {
        Ok(())
    } else {
        Err(Exit {
            code: 1,
            message: format!(
                "mnemic-codegen: {} is stale: run mnemic-codegen without --check to write it",
                stale.join(", ")
            ),
        })
    }
}

/// What a command line asks for once every value it gives passed its checks.
struct Command {
    /// The server, its credentials and how to trust it, the URL's database aside.
    config: Config,
    /// The file to write, a `{database}` in it replaced by each database's name.
    out: String,
    /// The databases to generate.
    databases: Vec<String>,
    /// The collections and namespaces chosen.
    options: Options,
    /// The rustfmt that formats each file.
    rustfmt: Rustfmt,
    /// Whether to compare the files rather than write them.
    check: bool,
}

/// The command these arguments ask for, reading `MNEMIC_URL` and `MNEMIC_TLS_FINGERPRINT` through `environment` only
/// when `--url` or `--fingerprint` is absent, and `RUSTFMT`, which has no option. An option, and a variable that is set,
/// is used as given, so one that is empty or malformed is refused, never read as no value nor replaced by the variable,
/// and only an unset variable leaves its option without a value, or names the rustfmt on the `PATH`. Every value, the
/// URL, the fingerprint, the CA file and its certificates included, is refused for what it holds before any is refused
/// for how it combines with the others: no page calls a URL or a fingerprint blank, so one of white space alone is a
/// URL that does not parse or a fingerprint the grammar refuses, whatever the URL, and a CA file that cannot be read is
/// refused as that, whatever the URL and the fingerprint; blank text, empty or only Unicode `White_Space`
/// (`framing.md#white-space`) tested with that set exactly, is a malformed `--database` or `--namespace` and a URL's
/// database that names none. The URL's own `fingerprint` counts as a fingerprint the command was given: the option's
/// must name the same bytes, and neither stands beside a CA file. With `--help` every option given is checked as it is
/// without it, so one the command refuses wins over the help with 2, and the command is `None`, the help, only once
/// every one passed; the options left out and the environment are not read then, so `--help` alone prints it
/// (`conventions.md#code-generation`).
fn checked(arguments: Arguments, environment: &dyn Fn(&str) -> Option<OsString>) -> Result<Option<Command>, Exit> {
    let help = arguments.help;
    let unset = |_: &str| None;
    let environment: &dyn Fn(&str) -> Option<OsString> = if help { &unset } else { environment };
    let missing_url = || Exit::usage("--url is missing, and MNEMIC_URL is not set");
    let missing_out = || Exit::usage("--out is missing");
    let url = ("--url", arguments.url);
    let url = option_or_variable(url, "MNEMIC_URL", "no URL", "set it to a URL, or give --url", environment)?;
    if url.is_none() && !help {
        return Err(missing_url());
    }
    let parsed = match url {
        Some((source, url)) => Some((source, Config::parse(&url).map_err(|e| Exit::usage(format!("{source}: {e}")))?)),
        None => None,
    };
    let tls = parsed.as_ref().map(|(_, config)| config.is_tls());
    let fingerprint = given_fingerprint(arguments.fingerprint, tls, arguments.ca_file.is_some(), environment)?;
    let out = match arguments.out {
        Some(out) if out.is_empty() => return Err(Exit::usage("--out names no file")),
        Some(out) => Some(out),
        None if help => None,
        None => return Err(missing_out()),
    };
    let authorities = match &arguments.ca_file {
        Some(path) if path.as_os_str().is_empty() => return Err(Exit::usage("--ca-file names no file")),
        Some(path) => Some(authorities(path)?),
        None => None,
    };
    for (option, names) in [("--namespace", &arguments.namespaces), ("--database", &arguments.databases)] {
        if let Some(name) = names.iter().find(|name| is_blank(name)) {
            return Err(Exit::usage(format!("{option} takes a name, and {name:?} is empty or white space alone")));
        }
    }
    if let Some(collection) =
        arguments.collections.iter().find(|c| !parse_name(c).is_ok_and(|(namespace, _)| !namespace.is_empty()))
    {
        return Err(Exit::usage(format!("--collection {collection:?} is not written [Namespace].[Name]")));
    }
    let rustfmt = Rustfmt::named_by(environment("RUSTFMT")).map_err(|e| Exit::usage(e.message()))?;
    trust_combines(parsed.as_ref().map(|(source, config)| (*source, config)), fingerprint, authorities.is_some())?;
    let databases = match (&parsed, arguments.databases.is_empty()) {
        (Some((url_source, config)), true) if config.is_server_level() => {
            return Err(Exit::usage(format!("{url_source} names no database, and no --database is given")));
        }
        (Some((_, config)), true) => vec![config.database().to_owned()],
        _ => arguments.databases,
    };
    if out.as_ref().is_some_and(|out| databases.len() > 1 && !out.contains("{database}")) {
        return Err(Exit::usage("several --database options need {database} in --out"));
    }
    if help {
        return Ok(None);
    }
    // Without --help both were given, or the command stopped above.
    let Some((_, mut config)) = parsed else {
        return Err(missing_url());
    };
    let Some(out) = out else {
        return Err(missing_out());
    };
    if let Some((_, fingerprint)) = fingerprint {
        config = config.with_certificate_fingerprint(fingerprint);
    }
    if let Some(roots) = authorities {
        config = config.with_extra_root_certificates(roots);
    }
    let options = Options { namespaces: arguments.namespaces, collections: arguments.collections };
    Ok(Some(Command { config, out, databases, options, rustfmt, check: arguments.check }))
}

/// The fingerprint `--fingerprint` gives, or `MNEMIC_TLS_FINGERPRINT` when the option is absent, which stands in for
/// it, so whatever refuses the option refuses the variable, named as given: empty, or not written by the fingerprint
/// grammar. `tls` is whether the URL, when there is one, is `tcps://`, and `ca_file` whether a CA file is given: an
/// empty variable is offered `--fingerprint` as its remedy only where a fingerprint can be used, on a `tcps://` URL
/// without a CA file.
fn given_fingerprint(
    option: Option<String>,
    tls: Option<bool>,
    ca_file: bool,
    environment: &dyn Fn(&str) -> Option<OsString>,
) -> Result<Option<(&'static str, CertificateFingerprint)>, Exit> {
    let remedy = if tls == Some(true) && !ca_file { "unset it, or give --fingerprint" } else { "unset it" };
    let given =
        option_or_variable(("--fingerprint", option), "MNEMIC_TLS_FINGERPRINT", "no fingerprint", remedy, environment)?;
    let Some((source, text)) = given else {
        return Ok(None);
    };
    let fingerprint = text.parse::<CertificateFingerprint>().map_err(|e| Exit::usage(format!("{source}: {e}")))?;
    Ok(Some((source, fingerprint)))
}

/// Refuses how the URL, the fingerprint the options give and a CA file combine, each value already read for what it
/// holds (`conventions.md#code-generation`): a fingerprint or a CA file with a `tcp://` URL, which presents no
/// certificate; a fingerprint that names other bytes than the URL's own `fingerprint`, which counts as given too; and
/// a fingerprint, the URL's included, beside a CA file, which a fingerprint replaces. `url` is the URL as read, with
/// the option or variable that gave it.
fn trust_combines(
    url: Option<(&str, &Config)>,
    fingerprint: Option<(&str, CertificateFingerprint)>,
    authorities: bool,
) -> Result<(), Exit> {
    if url.is_some_and(|(_, config)| !config.is_tls()) {
        if let Some((source, _)) = fingerprint {
            return Err(Exit::usage(format!(
                "{source} names a certificate fingerprint, which only a tcps:// URL's server presents a certificate for"
            )));
        }
        if authorities {
            return Err(Exit::usage("--ca-file trusts authorities, which only a tcps:// URL uses"));
        }
    }
    // A tcp:// URL carries no fingerprint, which its grammar refuses.
    let in_url = url.and_then(|(source, config)| config.certificate_fingerprint().map(|f| (source, *f)));
    if let (Some((url_source, in_url)), Some((source, given))) = (in_url, fingerprint)
        && in_url != given
    {
        return Err(Exit::usage(format!(
            "{source} and the fingerprint of {url_source} name different keys: give one of them, or the same in both"
        )));
    }
    if authorities {
        if let Some((source, _)) = fingerprint {
            return Err(Exit::usage(format!("{source} and --ca-file trust the server two ways: give one of them")));
        }
        if let Some((url_source, _)) = in_url {
            return Err(Exit::usage(format!(
                "the fingerprint of {url_source} and --ca-file trust the server two ways: give one of them"
            )));
        }
    }
    Ok(())
}

/// The certificate authorities of the PEM file `--ca-file` names, refused when the file cannot be read, holds no
/// certificate, or holds a `CERTIFICATE` block whose DER is no certificate, which the connection would refuse too.
fn authorities(path: &Path) -> Result<Vec<CertificateDer<'static>>, Exit> {
    let refused = |reason: &dyn std::fmt::Display| Exit::usage(format!("--ca-file {}: {reason}", path.display()));
    let pem = std::fs::read(path).map_err(|e| refused(&e))?;
    let roots = CertificateDer::pem_slice_iter(&pem).collect::<Result<Vec<_>, _>>().map_err(|e| refused(&e))?;
    if roots.is_empty() {
        return Err(Exit::usage(format!("--ca-file {} holds no certificate", path.display())));
    }
    mnemic::tls::check_root_certificates(&roots).map_err(|e| match &e {
        mnemic::Error::Refused(refusal) => refused(&refusal.message()),
        other => refused(other),
    })?;
    Ok(roots)
}

/// The source of one database's catalog, as `rustfmt` formats it.
fn generated(config: &Config, options: &Options, rustfmt: &Rustfmt) -> Result<String, Error> {
    let conn = mnemic::blocking::Connection::connect_with(config)?;
    let catalog = Catalog::read(&conn);
    let _ = conn.close();
    rustfmt.format(&generate_unformatted(&catalog?, options)?)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::run;

    /// The command's exit code and message over these arguments and environment variables, every other variable
    /// unset.
    fn outcome_in(arguments: &[&str], variables: &[(&str, OsString)]) -> (i32, String) {
        let arguments = std::iter::once("mnemic-codegen").chain(arguments.iter().copied()).map(OsString::from);
        let environment = |name: &str| variables.iter().find(|(n, _)| *n == name).map(|(_, value)| value.clone());
        run(arguments, &environment).map_or_else(|exit| (exit.code, exit.message), |()| (0, String::new()))
    }

    fn outcome(arguments: &[&str], variables: &[(&str, &str)]) -> (i32, String) {
        let variables: Vec<_> = variables.iter().map(|(name, value)| (*name, OsString::from(value))).collect();
        outcome_in(arguments, &variables)
    }

    fn code(arguments: &[&str], variables: &[(&str, &str)]) -> i32 {
        outcome(arguments, variables).0
    }

    #[test]
    fn the_url_and_the_fingerprint_come_from_the_environment_when_no_option_gives_them() {
        let out = ["--out", "unused.rs"];
        let (code_, message) = outcome(&out, &[]);
        assert_eq!(code_, 2, "no URL anywhere");
        assert!(message.contains("MNEMIC_URL is not set"), "{message}");
        assert_eq!(code(&out, &[("MNEMIC_URL", "tcp://sa:pw@127.0.0.1:1/shop")]), 1, "MNEMIC_URL, unreachable");
        assert_eq!(code(&out, &[("MNEMIC_URL", "nonsense")]), 2, "MNEMIC_URL that does not parse");
        let tls = [("MNEMIC_URL", "tcps://sa:pw@127.0.0.1:1/shop"), ("MNEMIC_TLS_FINGERPRINT", "not-a-fingerprint")];
        assert_eq!(code(&out, &tls), 2, "MNEMIC_TLS_FINGERPRINT that does not parse");
        assert_eq!(code(&out, &tls[..1]), 1, "an unset MNEMIC_TLS_FINGERPRINT gives no fingerprint");
        let given = ["--out", "unused.rs", "--fingerprint", &"AB".repeat(32)];
        assert_eq!(code(&given, &tls), 1, "--fingerprint before MNEMIC_TLS_FINGERPRINT");
        let url = ["--out", "unused.rs", "--url", "tcp://sa:pw@127.0.0.1:1/shop"];
        assert_eq!(code(&url, &[("MNEMIC_URL", "nonsense")]), 1, "--url before MNEMIC_URL");
    }

    #[test]
    fn an_option_is_used_as_given_and_never_falls_back_to_its_variable_or_to_no_value() {
        let tcp = "tcp://sa:pw@127.0.0.1:1/shop";
        let tcps = "tcps://sa:pw@127.0.0.1:1/shop";
        let fingerprint = "AB".repeat(32);
        for (arguments, variables, option) in [
            (&["--url", ""][..], &[("MNEMIC_URL", tcp)][..], "--url"),
            (&["--url="], &[("MNEMIC_URL", tcp)], "--url"),
            (&["--url", ""], &[], "--url"),
            (&["--url", "nonsense"], &[("MNEMIC_URL", tcp)], "--url"),
            (
                &["--url", tcps, "--fingerprint", ""],
                &[("MNEMIC_TLS_FINGERPRINT", fingerprint.as_str())],
                "--fingerprint",
            ),
            (&["--url", tcps, "--fingerprint="], &[("MNEMIC_TLS_FINGERPRINT", fingerprint.as_str())], "--fingerprint"),
            (&["--url", tcps, "--fingerprint", ""], &[], "--fingerprint"),
            (&["--url", tcp, "--fingerprint", ""], &[], "--fingerprint"),
            (
                &["--url", tcps, "--fingerprint", "not-a-fingerprint"],
                &[("MNEMIC_TLS_FINGERPRINT", fingerprint.as_str())],
                "--fingerprint",
            ),
        ] {
            let arguments = [arguments, &["--out", "unused.rs"]].concat();
            let (code, message) = outcome(&arguments, variables);
            assert_eq!(code, 2, "{arguments:?} {variables:?}: {message}");
            assert!(message.starts_with(option), "the refusal names the option {option}: {message}");
        }
    }

    #[test]
    fn a_set_variable_is_used_as_given_and_only_an_unset_one_means_no_value() {
        let tcp = "tcp://sa:pw@127.0.0.1:1/shop";
        let tcps = "tcps://sa:pw@127.0.0.1:1/shop";
        for (arguments, variables, variable) in [
            (&[][..], &[("MNEMIC_URL", "")][..], "MNEMIC_URL"),
            (&[], &[("MNEMIC_URL", "nonsense")], "MNEMIC_URL"),
            (&[], &[("MNEMIC_URL", tcps), ("MNEMIC_TLS_FINGERPRINT", "")], "MNEMIC_TLS_FINGERPRINT"),
            (&["--url", tcps], &[("MNEMIC_TLS_FINGERPRINT", "")], "MNEMIC_TLS_FINGERPRINT"),
            (&["--url", tcp], &[("MNEMIC_TLS_FINGERPRINT", "")], "MNEMIC_TLS_FINGERPRINT"),
            (
                &["--url", tcps, "--ca-file", "authorities.pem"],
                &[("MNEMIC_TLS_FINGERPRINT", "")],
                "MNEMIC_TLS_FINGERPRINT",
            ),
        ] {
            let arguments = [arguments, &["--out", "unused.rs"]].concat();
            let (code, message) = outcome(&arguments, variables);
            assert_eq!(code, 2, "{arguments:?} {variables:?}: {message}");
            assert!(message.starts_with(variable), "the refusal names the variable {variable}: {message}");
        }
        // The refusal of an empty variable offers only a remedy the command takes: --fingerprint only where a
        // fingerprint can be used, on a tcps:// URL without --ca-file.
        for (arguments, offered) in [
            (&["--url", tcps][..], true),
            (&["--url", tcp], false),
            (&["--url", tcps, "--ca-file", "authorities.pem"], false),
        ] {
            let arguments = [arguments, &["--out", "unused.rs"]].concat();
            let (_, message) = outcome(&arguments, &[("MNEMIC_TLS_FINGERPRINT", "")]);
            assert_eq!(message.contains("--fingerprint"), offered, "{arguments:?}: {message}");
        }
        let (_, message) = outcome(&["--out", "unused.rs"], &[("MNEMIC_URL", "")]);
        assert!(message.contains("--url"), "{message}");
        // An option present leaves its variable unread, whatever the variable holds.
        assert_eq!(code(&["--out", "unused.rs", "--url", tcp], &[("MNEMIC_URL", "")]), 1);
        assert_eq!(
            code(
                &["--out", "unused.rs", "--url", tcps, "--fingerprint", &"AB".repeat(32)],
                &[("MNEMIC_TLS_FINGERPRINT", "")]
            ),
            1
        );
    }

    /// A value no `String` holds: a byte that is no UTF-8 on Unix, an unpaired surrogate on Windows.
    #[cfg(any(unix, windows))]
    fn not_unicode() -> OsString {
        #[cfg(unix)]
        let value = std::os::unix::ffi::OsStringExt::from_vec(vec![b'x', 0xff]);
        #[cfg(windows)]
        let value = std::os::windows::ffi::OsStringExt::from_wide(&[u16::from(b'x'), 0xd800]);
        value
    }

    #[test]
    #[cfg(any(unix, windows))]
    fn a_value_that_is_not_unicode_is_malformed() {
        let tcps = OsString::from("tcps://sa:pw@127.0.0.1:1/shop");
        for variables in [
            vec![("MNEMIC_URL", not_unicode())],
            vec![("MNEMIC_URL", tcps.clone()), ("MNEMIC_TLS_FINGERPRINT", not_unicode())],
        ] {
            let (code, message) = outcome_in(&["--out", "unused.rs"], &variables);
            let variable = variables.last().unwrap().0;
            assert_eq!(code, 2, "{variable}: {message}");
            assert!(message.starts_with(variable), "the refusal names the variable {variable}: {message}");
        }
        let given = |value: [OsString; 2]| {
            let arguments = ["mnemic-codegen", "--url", "tcps://sa:pw@127.0.0.1:1/shop", "--out", "unused.rs"];
            run(arguments.map(OsString::from).into_iter().chain(value), &|_: &str| None)
        };
        for option in ["--url", "--fingerprint", "--out"] {
            // The value after the option, and after a `=`, which names its option too.
            let mut inline = OsString::from(format!("{option}="));
            inline.push(not_unicode());
            for value in [[OsString::from(option), not_unicode()], [inline, OsString::from("--check")]] {
                let exit = given(value).expect_err(option);
                assert_eq!(exit.code, 2, "{option}: {}", exit.message);
                assert!(exit.message.starts_with(option) && exit.message.contains("UTF-8"), "{}", exit.message);
            }
        }
        let mut check = OsString::from("--check=");
        check.push(not_unicode());
        let exit = given([check, OsString::from("--help")]).expect_err("--check");
        assert_eq!((exit.code, exit.message.as_str()), (2, "--check takes no value"));
    }

    #[test]
    fn a_value_of_white_space_is_refused_as_what_it_holds() {
        // No page calls a fingerprint or a URL blank: white space alone is a fingerprint the grammar refuses, whatever the
        // URL, and a URL that does not parse, from the option or from its variable.
        let url = ["--out", "unused.rs", "--url", "tcp://sa:pw@127.0.0.1:1/shop"];
        let tls = ["--out", "unused.rs", "--url", "tcps://sa:pw@127.0.0.1:1/shop"];
        for blank in [" ", "\u{a0}", "\u{3000}"] {
            for arguments in [&url, &tls] {
                let (code, message) = outcome(arguments, &[("MNEMIC_TLS_FINGERPRINT", blank)]);
                assert_eq!(code, 2, "{blank:?} with {}: {message}", arguments[3]);
                assert!(
                    message.starts_with("MNEMIC_TLS_FINGERPRINT: ") && message.contains("64 hexadecimal digits"),
                    "{message}"
                );
                let (code, message) = outcome(&[&arguments[..], &["--fingerprint", blank]].concat(), &[]);
                assert_eq!(code, 2, "--fingerprint {blank:?} with {}: {message}", arguments[3]);
                assert!(
                    message.starts_with("--fingerprint: ") && message.contains("64 hexadecimal digits"),
                    "{message}"
                );
            }
            let (code, message) = outcome(&["--out", "unused.rs"], &[("MNEMIC_URL", blank)]);
            assert_eq!(code, 2, "MNEMIC_URL {blank:?}: {message}");
            assert!(message.starts_with("MNEMIC_URL: "), "{message}");
            let (code, message) = outcome(&["--out", "unused.rs", "--url", blank], &[]);
            assert_eq!(code, 2, "--url {blank:?}: {message}");
            assert!(message.starts_with("--url: "), "{message}");
        }
    }

    #[test]
    fn only_an_empty_out_or_ca_file_names_no_file() {
        let url = "tcp://sa:pw@127.0.0.1:1/shop";
        let (code, message) = outcome(&["--out", "", "--url", url], &[]);
        assert_eq!(code, 2, "{message}");
        assert!(message.contains("--out"), "{message}");
        // A path of white space is a path: the command goes on to connect, which fails here.
        assert_eq!(outcome(&["--out", " ", "--url", url], &[]).0, 1);
        let tls = "tcps://sa:pw@127.0.0.1:1/shop";
        let (code, message) = outcome(&["--out", "unused.rs", "--url", tls, "--ca-file", ""], &[]);
        assert_eq!((code, message.as_str()), (2, "--ca-file names no file"));
        let (code, message) = outcome(&["--out", "unused.rs", "--url", tls, "--ca-file", " "], &[]);
        assert_eq!(code, 2, "a path of white space that names no file cannot be read: {message}");
        assert!(message.starts_with("--ca-file  : "), "{message}");
    }

    #[test]
    fn a_blank_database_or_namespace_is_malformed_by_the_white_space_set() {
        let url = "tcp://sa:pw@127.0.0.1:1/shop";
        for (blank, encoded) in [
            ("", ""),
            (" ", "%20"),
            ("\u{a0}", "%C2%A0"),
            ("\u{3000}", "%E3%80%80"),
            ("\u{85}\u{2028}", "%C2%85%E2%80%A8"),
            ("\u{2007}\u{202f}", "%E2%80%87%E2%80%AF"),
        ] {
            for option in ["--database", "--namespace"] {
                let (code, message) = outcome(&["--out", "unused.rs", "--url", url, option, blank], &[]);
                assert_eq!(code, 2, "{option} {blank:?}: {message}");
                assert!(message.starts_with(option), "{message}");
            }
            // The refusal names where the URL came from.
            let server_level = format!("tcp://sa:pw@127.0.0.1:1/{encoded}");
            let (code, message) = outcome(&["--out", "unused.rs", "--url", &server_level], &[]);
            assert_eq!(code, 2, "{server_level}: {message}");
            assert!(message.starts_with("--url names no database"), "{message}");
            let (code, message) = outcome(&["--out", "unused.rs"], &[("MNEMIC_URL", &server_level)]);
            assert_eq!(code, 2, "{server_level}: {message}");
            assert!(message.starts_with("MNEMIC_URL names no database"), "{message}");
        }
        // Characters that are no white space, such as U+FEFF, U+200B, U+001C or U+180E, make a name: the server is
        // asked for it.
        for (name, encoded) in
            [("\u{feff}", "%EF%BB%BF"), ("\u{200b}", "%E2%80%8B"), ("\u{1c}", "%1C"), ("\u{180e}", "%E1%A0%8E")]
        {
            for option in ["--database", "--namespace"] {
                assert_eq!(code(&["--out", "unused.rs", "--url", url, option, name], &[]), 1, "{option} {name:?}");
            }
            let database = format!("tcp://sa:pw@127.0.0.1:1/{encoded}");
            assert_eq!(code(&["--out", "unused.rs", "--url", &database], &[]), 1, "{database}");
        }
    }

    #[test]
    fn a_ca_file_block_that_is_no_certificate_is_refused_before_connecting() {
        let path =
            std::env::temp_dir().join(format!("mnemic-codegen-unit-not-a-certificate-{}.pem", std::process::id()));
        std::fs::write(&path, "-----BEGIN CERTIFICATE-----\nAAECAwQFBgcICQ==\n-----END CERTIFICATE-----\n").unwrap();
        let file = path.to_str().unwrap();
        let (code, message) =
            outcome(&["--out", "unused.rs", "--url", "tcps://sa:pw@127.0.0.1:1/shop", "--ca-file", file], &[]);
        let _ = std::fs::remove_file(&path);
        assert_eq!(code, 2, "{message}");
        assert!(message.starts_with(&format!("--ca-file {file}: root certificate 1 is no certificate")), "{message}");
        assert!(!message.contains("platform"), "the refusal names the file, not the platform: {message}");
    }

    /// A PEM file of one self-signed certificate, which a verifier reads as an authority, removed when this is dropped.
    struct Authority(std::path::PathBuf);

    impl Authority {
        fn new(name: &str) -> Self {
            let key = rcgen::KeyPair::generate().unwrap();
            let params = rcgen::CertificateParams::new(vec!["db.example.com".to_owned()]).unwrap();
            let path = std::env::temp_dir().join(format!("mnemic-codegen-unit-{name}-{}.pem", std::process::id()));
            std::fs::write(&path, params.self_signed(&key).unwrap().pem()).unwrap();
            Self(path)
        }

        fn path(&self) -> &str {
            self.0.to_str().unwrap()
        }
    }

    impl Drop for Authority {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn the_fingerprint_from_the_environment_is_refused_where_the_option_would_be() {
        let fingerprint = "AB".repeat(32);
        let out = ["--out", "unused.rs"];
        let authority = Authority::new("environment-fingerprint");
        for (url, arguments, what) in [
            ("tcp://sa:pw@127.0.0.1:1/shop", &out[..], "tcps://"),
            ("tcps://sa:pw@127.0.0.1:1/shop", &["--out", "unused.rs", "--ca-file", authority.path()][..], "--ca-file"),
        ] {
            let (code, message) =
                outcome(arguments, &[("MNEMIC_URL", url), ("MNEMIC_TLS_FINGERPRINT", fingerprint.as_str())]);
            assert_eq!(code, 2, "{url} {arguments:?}: {message}");
            assert!(message.contains("MNEMIC_TLS_FINGERPRINT") && message.contains(what), "{message}");
        }
        let (_, malformed) =
            outcome(&out, &[("MNEMIC_URL", "tcps://sa:pw@127.0.0.1:1/shop"), ("MNEMIC_TLS_FINGERPRINT", "x")]);
        assert!(
            malformed.starts_with("MNEMIC_TLS_FINGERPRINT: "),
            "the refusal names where the fingerprint came from: {malformed}"
        );
        let (_, option) = outcome(
            &["--out", "unused.rs", "--fingerprint", &fingerprint],
            &[("MNEMIC_URL", "tcp://sa:pw@127.0.0.1:1/x")],
        );
        assert!(option.contains("--fingerprint") && option.contains("tcps://"), "{option}");
    }

    #[test]
    fn every_value_is_refused_for_what_it_holds_before_how_it_combines() {
        let tcp = "tcp://sa:pw@127.0.0.1:1/shop";
        let tcps = "tcps://sa:pw@127.0.0.1:1/shop";
        let fingerprint = "AB".repeat(32);
        let nowhere = std::env::temp_dir().join("mnemic-codegen-unit-nowhere").join("authority.pem");
        let nowhere = nowhere.to_str().unwrap();
        // A CA file that cannot be read is refused as that, whatever the URL and the fingerprint.
        for (arguments, variables) in [
            (&["--url", tcp][..], &[][..]),
            (&["--url", tcps, "--fingerprint", &fingerprint], &[]),
            (&["--url", tcps], &[("MNEMIC_TLS_FINGERPRINT", fingerprint.as_str())]),
        ] {
            let arguments = [arguments, &["--out", "unused.rs", "--ca-file", nowhere]].concat();
            let (code, message) = outcome(&arguments, variables);
            assert_eq!(code, 2, "{arguments:?}: {message}");
            assert!(message.starts_with(&format!("--ca-file {nowhere}: ")), "{message}");
        }
        // A CA file that holds an authority is refused only for how it combines.
        let authority = Authority::new("combined");
        for (arguments, refusal) in [
            (&["--url", tcp][..], "--ca-file trusts authorities, which only a tcps:// URL uses".to_owned()),
            (
                &["--url", tcps, "--fingerprint", &fingerprint],
                "--fingerprint and --ca-file trust the server two ways: give one of them".to_owned(),
            ),
        ] {
            let arguments = [arguments, &["--out", "unused.rs", "--ca-file", authority.path()]].concat();
            assert_eq!(outcome(&arguments, &[]), (2, refusal), "{arguments:?}");
        }
        // A fingerprint the grammar refuses is refused as that, on a tcp:// URL and beside a CA file alike.
        for arguments in [&["--url", tcp][..], &["--url", tcps, "--ca-file", authority.path()]] {
            let arguments = [arguments, &["--out", "unused.rs", "--fingerprint", "not-a-fingerprint"]].concat();
            let (code, message) = outcome(&arguments, &[]);
            assert_eq!(code, 2, "{arguments:?}: {message}");
            assert!(message.starts_with("--fingerprint: "), "{message}");
        }
    }

    #[test]
    fn a_fingerprint_in_the_url_counts_with_the_fingerprint_option_and_the_ca_file() {
        let digits = "AB".repeat(32);
        let url = format!("tcps://sa:pw@127.0.0.1:1/shop?fingerprint={digits}");
        let out = ["--out", "unused.rs"];
        let authority = Authority::new("url-fingerprint");
        // Alone, or beside the same bytes in another spelling, the command goes on to connect, which fails here.
        let same = digits.to_lowercase();
        for (arguments, variables) in [
            (&["--url", url.as_str()][..], &[][..]),
            (&["--url", url.as_str(), "--fingerprint", &same], &[]),
            (&[], &[("MNEMIC_URL", url.as_str()), ("MNEMIC_TLS_FINGERPRINT", same.as_str())]),
        ] {
            let arguments = [&out[..], arguments].concat();
            assert_eq!(outcome(&arguments, variables).0, 1, "{arguments:?} {variables:?}");
        }
        // Another fingerprint than the URL's, and a CA file beside the URL's, are refused before connecting, with
        // --help too.
        let other = "CD".repeat(32);
        for (arguments, variables, says) in [
            (&["--url", url.as_str(), "--fingerprint", &other][..], &[][..], ["--fingerprint", "--url"]),
            (
                &[],
                &[("MNEMIC_URL", url.as_str()), ("MNEMIC_TLS_FINGERPRINT", other.as_str())],
                ["MNEMIC_TLS_FINGERPRINT", "MNEMIC_URL"],
            ),
            (&["--url", url.as_str(), "--ca-file", authority.path()], &[], ["--url", "--ca-file"]),
            (&["--ca-file", authority.path()], &[("MNEMIC_URL", url.as_str())], ["MNEMIC_URL", "--ca-file"]),
        ] {
            let arguments = [&out[..], arguments].concat();
            let (code, message) = outcome(&arguments, variables);
            assert_eq!(code, 2, "{arguments:?} {variables:?}: {message}");
            assert!(says.iter().all(|source| message.contains(source)), "{says:?}: {message}");
            if variables.is_empty() {
                let (code, message) = outcome(&[&["--help"][..], &arguments].concat(), &[]);
                assert_eq!(code, 2, "--help {arguments:?}: {message}");
            }
        }
        let (code, message) = outcome(
            &["--out", "unused.rs", "--url", &format!("tcp://sa:pw@127.0.0.1:1/shop?fingerprint={digits}")],
            &[],
        );
        assert_eq!(code, 2, "{message}");
        assert!(message.starts_with("--url: ") && message.contains("tcp://"), "{message}");
    }

    #[test]
    fn a_fingerprint_is_read_by_the_grammar_every_client_shares() {
        let tcps = "tcps://sa:pw@127.0.0.1:1/shop";
        let digits = "AB".repeat(32);
        let colons = vec!["AB"; 32].join(":");
        for given in [digits.clone(), digits.to_lowercase(), colons.clone()] {
            assert_eq!(code(&["--out", "unused.rs", "--url", tcps, "--fingerprint", &given], &[]), 1, "{given}");
        }
        let bad = [
            colons.replace(':', " "),
            format!(" {digits}"),
            format!("{colons}:"),
            format!(":{digits}"),
            colons.replacen(':', "::", 1),
            format!("A:B{}", &digits[2..]),
        ];
        let outcomes: Vec<_> = bad
            .iter()
            .map(|bad| (bad, outcome(&["--out", "unused.rs", "--url", tcps, "--fingerprint", bad], &[])))
            .collect();
        let taken: Vec<_> = outcomes.iter().filter(|(_, (code, _))| *code != 2).collect();
        assert!(taken.is_empty(), "taken as fingerprints: {taken:#?}");
        for (bad, (_, message)) in outcomes {
            assert!(
                message.starts_with("--fingerprint: ") && message.contains("64 hexadecimal digits"),
                "{bad:?}: {message}"
            );
        }
    }

    #[test]
    fn a_flag_given_a_value_is_refused_as_taking_none() {
        let url = ["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", "unused.rs"];
        for (flag, option) in [("--check=yes", "--check"), ("--check=", "--check"), ("--help=1", "--help")] {
            let (code, message) = outcome(&[&url[..], &[flag]].concat(), &[]);
            assert_eq!((code, message.as_str()), (2, format!("{option} takes no value").as_str()), "{flag}");
        }
        // A word written with one dash is no option but -h.
        for unknown in ["-h=1", "-x", "---url"] {
            let (code, message) = outcome(&[&url[..], &[unknown]].concat(), &[]);
            assert_eq!((code, message), (2, format!("the option {unknown} is unknown")), "{unknown}");
        }
    }

    #[test]
    fn a_value_that_begins_with_a_dash_is_taken_only_after_an_equals_sign() {
        let url = ["--url", "tcp://sa:pw@127.0.0.1:1/shop"];
        // A next argument of a dash and more reads as an option, as every generator reads it.
        for (arguments, option) in [
            (&["--out", "-x.rs"][..], "--out"),
            (&["--out", "unused.rs", "--database", "-1"], "--database"),
            (&["--out", "unused.rs", "--namespace", "-"], ""),
            (&["--out", "unused.rs", "--url", "--out"], "--url"),
            (&["--out", "unused.rs", "--collection", "-[Shop].[Products]"], "--collection"),
        ] {
            let (code, message) = outcome(&[&url[..], arguments].concat(), &[]);
            if option.is_empty() {
                // A dash alone is a value: a namespace of that name, which this server cannot be asked for.
                assert_eq!(code, 1, "{arguments:?}: {message}");
                continue;
            }
            assert_eq!(code, 2, "{arguments:?}: {message}");
            assert_eq!(message, format!("{option} takes a value; one that begins with - is written {option}=<value>"));
        }
        // After `=`, the value is whatever follows it: the command goes on to connect, which fails here.
        for arguments in [&["--out=-x.rs"][..], &["--out", "-"], &["--out", "unused.rs", "--database=-1"]] {
            let (code, message) = outcome(&[&url[..], arguments].concat(), &[]);
            assert_eq!(code, 1, "{arguments:?}: {message}");
        }
    }

    #[test]
    fn a_double_dash_ends_the_options_and_the_command_takes_no_argument() {
        let url = ["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", "unused.rs"];
        assert_eq!(outcome(&[&url[..], &["--"]].concat(), &[]).0, 1, "-- with nothing after it ends the options");
        for (arguments, argument) in [
            (&["--", "--check"][..], "--check"),
            (&["--", "x"], "x"),
            (&["x"], "x"),
            (&["-"], "-"),
            (&["--", "--"], "--"),
        ] {
            let (code, message) = outcome(&[&url[..], arguments].concat(), &[]);
            assert_eq!((code, message), (2, format!("mnemic-codegen takes no argument {argument:?}")), "{arguments:?}");
        }
    }

    #[test]
    fn an_option_the_command_refuses_wins_over_help() {
        let tcp = "tcp://sa:pw@127.0.0.1:1/shop";
        let tcps = "tcps://sa:pw@127.0.0.1:1/shop";
        let fingerprint = "AB".repeat(32);
        let authority = Authority::new("help");
        let nowhere = std::env::temp_dir().join("mnemic-codegen-unit-nowhere").join("authority.pem");
        let nowhere = nowhere.to_str().unwrap();
        for help in ["--help", "-h"] {
            // Each exits with 2 as it would without --help (`conventions.md#code-generation`).
            for (arguments, says) in [
                (&["--bogus"][..], "--bogus"),
                (&["--out"], "--out"),
                (&["-url", tcp], "-url"),
                (&["--check=false"], "--check"),
                (&["--fingerprint", "nope"], "--fingerprint"),
                (&["--fingerprint="], "--fingerprint is empty"),
                (&["--url="], "--url is empty"),
                (&["--url", "http://db.example.com/shop"], "--url"),
                (&["--url", "tcp://sa:pw@127.0.0.1:1/"], "names no database"),
                (&["--collection", "Shop.Products"], "--collection"),
                (&["--database", ""], "--database"),
                (&["--namespace", " "], "--namespace"),
                (&["--out", ""], "--out names no file"),
                (&["--out", "unused.rs", "--database", "a", "--database", "b"], "{database}"),
                (&["--ca-file", nowhere], "--ca-file"),
                (&["--ca-file", ""], "--ca-file names no file"),
                (&["--url", tcp, "--fingerprint", &fingerprint], "tcps://"),
                (&["--url", tcp, "--ca-file", authority.path()], "tcps://"),
                (&["--fingerprint", &fingerprint, "--ca-file", authority.path()], "--ca-file"),
            ] {
                let (code, message) = outcome(&[&[help][..], arguments].concat(), &[]);
                assert_eq!(code, 2, "{help} {arguments:?}: {message}");
                assert!(message.contains(says), "{help} {arguments:?}: {message}");
            }
            // The options it requires and the environment are not read, so these print the help.
            for (arguments, variables) in [
                (&[][..], &[][..]),
                (&[], &[("MNEMIC_URL", ""), ("MNEMIC_TLS_FINGERPRINT", ""), ("RUSTFMT", "")]),
                (&["--url", tcp], &[("MNEMIC_TLS_FINGERPRINT", fingerprint.as_str())]),
                (&["--url", tcp], &[]),
                (&["--out", "unused.rs", "--check"], &[]),
                (&["--fingerprint", &fingerprint], &[]),
                (&["--database", "a", "--database", "b"], &[]),
                (
                    &[
                        "--url",
                        tcps,
                        "--out",
                        "{database}.rs",
                        "--database",
                        "a",
                        "--database",
                        "b",
                        "--namespace",
                        "Shop",
                        "--collection",
                        "[Shop].[Products]",
                        "--ca-file",
                        authority.path(),
                        "--check",
                    ],
                    &[],
                ),
            ] {
                let (code, message) = outcome(&[&[help][..], arguments].concat(), variables);
                assert_eq!((code, message.as_str()), (0, ""), "{help} {arguments:?} {variables:?}");
            }
        }
    }

    #[test]
    fn rustfmt_from_the_environment_is_used_as_given() {
        let url = ["--url", "tcp://sa:pw@127.0.0.1:1/shop", "--out", "unused.rs"];
        let (code, message) = outcome(&url, &[("RUSTFMT", "")]);
        assert_eq!(code, 2, "{message}");
        assert!(message.starts_with("RUSTFMT is set but empty"), "{message}");
        // A program it names is run only once there is a catalog to format: the command goes on to connect.
        assert_eq!(outcome(&url, &[("RUSTFMT", " ")]).0, 1);
        assert_eq!(outcome(&url, &[]).0, 1, "an unset RUSTFMT runs the rustfmt on the PATH");
        assert_eq!(outcome(&["--help"], &[("RUSTFMT", "")]).0, 0, "--help reads no variable");
    }
}
