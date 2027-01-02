// SPDX-License-Identifier: Apache-2.0

//! The Rust guide, followed as a reader follows it, against the TLS test server. The guide is the pinned manual's
//! `Clients/Rust/`, or the folder `MNEMIC_GUIDE_DIR` names, and its manual is the folder two above it: its
//! `quickstart.md` must set `MNEMIC_URL`, which every program reads, and its `MqlReference/sample-database.md` holds the
//! sample database's script. Its pages are the README and the pages its `## Pages` list links, in that order: a page of
//! the folder the list does not link fails, as does a listed page the folder lacks. A fence's language is the first word
//! of its info string, and a word the test cannot classify fails with the page and line; a `no-run` word marks a shell
//! block the walkthrough shows and does not run, and `generated` a block the generator wrote.
//!
//! The guide runs in one project and on one database, as a reader's do:
//!
//! - The shell blocks are a reader's terminal, each command its lines up to one that ends neither in ` \` nor in `|`,
//!   as bash reads them. `cargo new <name> --vcs none` and `cd <name>` under the README's `## Install` make the project,
//!   whose manifest takes this tree's crates in place of crates.io's through `[patch.crates-io]`, and each `cargo add`
//!   runs in it as written, one of this tree's crates with `--path` and then with the dependency the published crate
//!   would get, and any other at the version the workspace's `Cargo.lock` holds, from which the project starts, so a run
//!   builds no release that this repository does not pin. `mnemic-codegen` runs the generator, `cargo run` runs the program before it, `export` sets a variable to
//!   the test's value for it, and `cargo install mnemic-codegen` names the generator the test runs from this tree.
//!   `openssl`, which Windows does not ship, fails, since a page makes a certificate in a program with a crate it adds, so
//!   a program finds only the files its pages' commands and programs made. Any other command fails, a `no-run` block runs only its `export`s, and a `powershell` block, a bash block's twin, runs nowhere. The
//!   README's first block under `## Install` is the install command alone, `cargo add mnemic`, which adds the client to
//!   a crate a reader already has, so it runs nowhere.
//! - Every `rust` block is a program titled with the file it is, `src/main.rs`, formatted as rustfmt formats it by
//!   default. The programs build as binaries of the project and run in its folder, with `MNEMIC_URL` naming the guide's
//!   database on the TLS server with that server's certificate fingerprint, as the quickstart sets it. A program that
//!   trusts the certificate as its own authority verifies the host, so `MNEMIC_TEST_TLS_URL` names one the certificate
//!   names: `localhost` or the machine's name for a server on the host, and the container's host name for a server
//!   container that a client container reaches over a Docker network. No program's text is rewritten, so a program that
//!   connects with a literal URL fails, which the test names.
//! - The README runs top to bottom on an empty database. The program under `## The examples' collections`, which comes
//!   before `## A first program`, creates the sample database, which the test then compares with the sample page's
//!   script run in a database of its own: the same collections, each one's `DESCRIBE COLLECTION` and rows, its `Meta`
//!   aside, and the same enums. A temporal collection's rows are its versions valid now or later, each with its `Meta`'s
//!   `ValidFrom` and `ValidTo`. Every page then runs in the list's order on the same database, except that the page whose
//!   last section migrates it, codegen.md, runs last, and only that section and the README's collections migrate it.
//!   After every other program the test compares the database, read in this way, with what the README left: a program
//!   that changes it puts it back, a current version's validity included, so each example prints what its page shows
//!   whichever programs ran before it, and when it runs again.
//! - A `text` block after a paragraph that ends "It prints:" is compared with what the program before it printed, by
//!   the grammar of the manual's `.tooling/STYLE.md#what-an-output-matches`. Each program of the README and each page's
//!   first program shows what it prints.
//! - A `mnemic-codegen` line runs the command once the programs before it have run, since it reads the catalog they
//!   leave, with `MNEMIC_URL` as the programs get it, and must succeed; a block titled with the file it wrote and
//!   marked `generated` is that file, its first line aside, and a program that declares `mod <name>;` for it gets the
//!   file, as it is then, beside it.
//!
//! The harness's own tests run it on the guides of `guide-fixtures/Clients/`, and hold its output grammar to the
//! walkthrough's fixture page of that grammar.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::{Read, Write as _};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mnemic::{CertificateFingerprint, Config};
use mnemic_integration::{Servers, servers, unique};

/// The shells whose blocks are a reader's terminal.
const SHELLS: [&str; 3] = ["shell", "bash", "sh"];

/// The shells whose blocks are another shell's twin, which the walkthrough runs on its own.
const TWINS: [&str; 2] = ["powershell", "pwsh"];

/// The fences shown and never run, an untagged syntax outline among them.
const SHOWN: [&str; 7] = ["", "text", "sql", "json", "toml", "xml", "yaml"];

/// This tree's crates a `cargo add` can name, each with its folder.
const LOCAL: [(&str, &str); 5] = [
    ("mnemic", "mnemic"),
    ("mnemic-protocol", "protocol"),
    ("mnemic-macros", "macros"),
    ("mnemic-codegen", "codegen"),
    ("mnemic-opentelemetry", "opentelemetry"),
];

/// The file every program is.
const PROGRAM: &str = "src/main.rs";

/// How long one example may run.
const EXAMPLE_TIMEOUT: Duration = Duration::from_secs(180);

/// One guide run at a time: a server admits only a few sign-ins of one user at a time, and the harness's own tests run
/// beside the guide's.
static RUNS: Mutex<()> = Mutex::new(());

/// The folder of the guide's pages.
fn guide_dir() -> PathBuf {
    match std::env::var_os("MNEMIC_GUIDE_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec/Clients/Rust"),
    }
}

/// The manual a guide belongs to: the folder two above the guide's.
fn manual(dir: &Path) -> PathBuf {
    dir.join("..").join("..")
}

/// The folder of a guide the harness's own tests run.
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/guide-fixtures/Clients").join(name)
}

/// One fenced block of a page: its language, the file its title names, its text, the line it opens on, the `##`
/// section it stands in, whether its info string marks it `no-run` or `generated`, and whether it shows what a program
/// prints, a `text` block after a paragraph that ends "It prints:".
struct Block {
    language: String,
    title: String,
    code: String,
    line: usize,
    section: String,
    no_run: bool,
    generated: bool,
    output: bool,
}

/// The file a fence's info string titles, `title="<file>"`, if it names one; an info string that holds `title=` in
/// another form fails, as a title the test would not read.
fn title(page: &str, line: usize, info: &str) -> String {
    let mut words = info.split_whitespace();
    let named = words.find_map(|word| word.strip_prefix("title=\"")?.strip_suffix('"'));
    match named {
        Some(file) if !file.is_empty() && !file.contains('"') => file.to_owned(),
        _ => {
            assert!(
                !info.contains("title="),
                "{page}:{line}: the fence's title is not written title=\"<file>\": {info}"
            );
            String::new()
        }
    }
}

/// The fenced blocks of a page, in order: its lines are cut at each line feed, a carriage return before one dropped, as
/// the output grammar cuts them. A first word the test cannot classify fails.
fn blocks(page: &str, text: &str) -> Vec<Block> {
    let mut found = Vec::new();
    let mut open: Option<Block> = None;
    let mut last = "";
    let mut section = String::new();
    for (index, line) in text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).enumerate() {
        match open.take() {
            None => {
                if let Some(info) = line.strip_prefix("```") {
                    let mut words = info.split_whitespace();
                    let language = words.next().unwrap_or("").to_owned();
                    let known = language == "rust"
                        || SHELLS.contains(&language.as_str())
                        || TWINS.contains(&language.as_str())
                        || SHOWN.contains(&language.as_str());
                    assert!(
                        known,
                        "{page}:{}: the fence's first word, '{language}', names no language the guide test reads",
                        index + 1
                    );
                    let words: Vec<&str> = words.collect();
                    open = Some(Block {
                        output: language == "text" && last.trim_end().ends_with("It prints:"),
                        title: title(page, index + 1, info),
                        language,
                        code: String::new(),
                        line: index + 1,
                        section: section.clone(),
                        no_run: words.contains(&"no-run"),
                        generated: words.contains(&"generated"),
                    });
                } else if !line.trim().is_empty() {
                    if let Some(heading) = line.strip_prefix("## ") {
                        heading.trim().clone_into(&mut section);
                    }
                    last = line;
                }
            }
            Some(mut block) => {
                if line == "```" {
                    found.push(block);
                    last = line;
                } else {
                    block.code.push_str(line);
                    block.code.push('\n');
                    open = Some(block);
                }
            }
        }
    }
    assert!(open.is_none(), "{page} ends inside a fenced block");
    found
}

/// The guide's pages in the order they run: the README, then the pages its `## Pages` list links. A page the list
/// links that the folder lacks fails, and so does a page of the folder the list does not link.
fn pages(dir: &Path) -> Vec<String> {
    let readme = std::fs::read_to_string(dir.join("README.md")).unwrap_or_else(|_| {
        panic!(
            "FAIL: the guide's pages are missing from {}: check out the manual, or set MNEMIC_GUIDE_DIR",
            dir.display()
        )
    });
    let lines: Vec<&str> = readme.lines().collect();
    let start = lines
        .iter()
        .position(|line| *line == "## Pages")
        .expect("README.md: the guide has no \"## Pages\" list, which names the pages the guide test runs");
    let mut pages = vec!["README.md".to_owned()];
    for (index, line) in lines.iter().enumerate().skip(start + 1).take_while(|(_, line)| !line.starts_with('#')) {
        let Some(item) = line.strip_prefix("- [").or_else(|| line.strip_prefix("* [")) else {
            continue;
        };
        let Some((_, rest)) = item.split_once("](") else {
            continue;
        };
        let Some(page) = rest.split_once(')').map(|(target, _)| target) else {
            continue;
        };
        let markdown = Path::new(page).extension().is_some_and(|extension| extension == "md");
        if !markdown || page.contains(['/', '#']) || page.contains(char::is_whitespace) {
            continue;
        }
        assert!(!pages.iter().any(|p| p == page), "README.md:{}: the \"## Pages\" list links {page} twice", index + 1);
        assert!(
            dir.join(page).is_file(),
            "README.md:{}: the \"## Pages\" list links {page}, which is missing from {}",
            index + 1,
            dir.display()
        );
        pages.push(page.to_owned());
    }
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| Path::new(name).extension().is_some_and(|extension| extension == "md"))
        .collect();
    found.sort();
    for name in found {
        assert!(
            pages.contains(&name),
            "{name}:1: README.md's \"## Pages\" list does not link this page, so the guide test would not run it"
        );
    }
    pages
}

/// The server a URL names, as `host:port`, the port `5150` when it names none.
fn address(url: &str) -> Option<String> {
    let authority = url.split_once("://")?.1.split(['/', '?']).next()?;
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let named =
        host.rsplit_once(':').is_some_and(|(_, port)| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()));
    Some(if named { host.to_owned() } else { format!("{host}:5150") })
}

/// Fails unless the manual's quickstart sets `MNEMIC_URL` in a shell block, the one variable every program reads, and
/// returns the server its URL names, as `host:port`.
fn check_quickstart(manual: &Path) -> String {
    let text = std::fs::read_to_string(manual.join("quickstart.md")).unwrap_or_else(|_| {
        panic!(
            "FAIL: quickstart.md is missing from {}: the guide test checks that it sets MNEMIC_URL, which every program \
             of the guide reads",
            manual.display()
        )
    });
    let (mut inside, mut shell, mut sets) = (false, false, false);
    let mut server = None;
    for line in text.lines() {
        if let Some(info) = line.strip_prefix("```") {
            let language = info.split_whitespace().next().unwrap_or("");
            shell = !inside && (SHELLS.contains(&language) || TWINS.contains(&language));
            inside = !inside;
        } else if shell {
            let line = line.trim_start();
            if server.is_none()
                && let Some(at) = line.find("tcps://")
            {
                server = address(line[at..].split(['"', '\'', ' ']).next().unwrap_or(""));
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            sets |= line.starts_with("MNEMIC_URL=") || line.starts_with("$env:MNEMIC_URL");
        }
    }
    assert!(
        sets,
        "quickstart.md: no shell block sets MNEMIC_URL, which every program of the guide reads (STYLE rule 16)"
    );
    server.expect("quickstart.md: no shell block names the server's tcps:// URL, which MNEMIC_URL is made of")
}

/// The statements of a script, cut at each `;` that no string, bracketed name or comment holds.
fn statements(script: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut current = String::new();
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '[' => {
                let close = if c == '\'' { '\'' } else { ']' };
                current.push(c);
                while let Some(inner) = chars.next() {
                    current.push(inner);
                    if inner == close {
                        if chars.peek() == Some(&close) {
                            current.push(chars.next().unwrap());
                        } else {
                            break;
                        }
                    }
                }
            }
            '-' if chars.peek() == Some(&'-') => {
                for inner in chars.by_ref() {
                    if inner == '\n' {
                        current.push('\n');
                        break;
                    }
                }
            }
            ';' => found.push(std::mem::take(&mut current)),
            c => current.push(c),
        }
    }
    found.push(current);
    found.into_iter().map(|statement| statement.trim().to_owned()).filter(|statement| !statement.is_empty()).collect()
}

/// The sample database's script, the statements of its page's `sql` blocks under `## The setup script` and
/// `## The data`, in order.
fn sample_script(manual: &Path) -> Vec<String> {
    let page = "MqlReference/sample-database.md";
    let text = std::fs::read_to_string(manual.join(page)).unwrap_or_else(|_| {
        panic!("FAIL: {page} is missing from {}: it holds the script the README must run", manual.display())
    });
    let mut script = Vec::new();
    let (mut setup, mut data) = (false, false);
    for block in blocks(page, &text) {
        if block.language == "sql" && ["The setup script", "The data"].contains(&block.section.as_str()) {
            setup |= block.section == "The setup script";
            data |= block.section == "The data";
            script.extend(statements(&block.code));
        }
    }
    assert!(setup && data, "{page}: no sql block under \"## The setup script\" or \"## The data\"");
    script
}

/// An output's lines, by the grammar of STYLE.md's "What an output matches": cut at each line feed, a carriage return
/// before one dropped, the spaces and tabs at the end of each line and the empty lines at the end removed.
fn output_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> =
        text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line).trim_end_matches([' ', '\t'])).collect();
    while lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

/// The positions a match of exactly `count` ASCII digits can end at, from each of `from`.
fn digits(text: &[u8], from: &[usize], count: usize) -> Vec<usize> {
    from.iter()
        .filter(|&&at| text.len() >= at + count && text[at..at + count].iter().all(u8::is_ascii_digit))
        .map(|&at| at + count)
        .collect()
}

/// The positions a match of one or more ASCII digits can end at, from each of `from`.
fn some_digits(text: &[u8], from: &[usize]) -> Vec<usize> {
    let mut ends = Vec::new();
    for &at in from {
        let mut end = at;
        while end < text.len() && text[end].is_ascii_digit() {
            end += 1;
            ends.push(end);
        }
    }
    ends
}

/// The positions a match of one byte of `any` can end at, from each of `from`.
fn one_of(text: &[u8], from: &[usize], any: &[u8]) -> Vec<usize> {
    from.iter().filter(|&&at| at < text.len() && any.contains(&text[at])).map(|&at| at + 1).collect()
}

/// The positions a match of `word` can end at, from each of `from`.
fn word(text: &[u8], from: &[usize], word: &[u8]) -> Vec<usize> {
    from.iter().filter(|&&at| text[at..].starts_with(word)).map(|&at| at + word.len()).collect()
}

/// `from` and the positions `part` can end at from them: an optional part.
fn optional(from: &[usize], part: impl Fn(&[usize]) -> Vec<usize>) -> Vec<usize> {
    let mut ends = from.to_vec();
    ends.extend(part(from));
    ends.sort_unstable();
    ends.dedup();
    ends
}

/// The positions a match of `part` repeated any number of times, none included, can end at; each repetition consumes
/// at least one byte.
fn repeated(from: &[usize], part: impl Fn(&[usize]) -> Vec<usize>) -> Vec<usize> {
    let mut ends = from.to_vec();
    let mut frontier = from.to_vec();
    while !frontier.is_empty() {
        frontier = part(&frontier).into_iter().filter(|end| !ends.contains(end)).collect();
        frontier.sort_unstable();
        frontier.dedup();
        ends.extend(&frontier);
    }
    ends
}

/// The positions a placeholder of an output block can end at, from `at`: `<uuid>`, `<instant>`, `<n>`, `<hex>` or
/// `<fingerprint>`, with ASCII digits, as STYLE.md's "What an output matches" defines them.
fn placeholder(name: &str, text: &[u8], at: usize) -> Vec<usize> {
    let hex = |b: &u8| b.is_ascii_hexdigit();
    let run = text.get(at..).map_or(0, |rest| rest.iter().take_while(|b| hex(b)).count());
    match name {
        "<hex>" => (at + 1..=at + run).collect(),
        "<fingerprint>" if run >= 64 => vec![at + 64],
        "<fingerprint>" => Vec::new(),
        "<uuid>" => {
            let groups = [8, 4, 4, 4, 12];
            let mut end = at;
            for (i, length) in groups.iter().enumerate() {
                if i > 0 {
                    if text.get(end) != Some(&b'-') {
                        return Vec::new();
                    }
                    end += 1;
                }
                if text.len() < end + length || !text[end..end + length].iter().all(hex) {
                    return Vec::new();
                }
                end += length;
            }
            vec![end]
        }
        "<n>" => {
            let whole = some_digits(text, &optional(&[at], |from| one_of(text, from, b"-")));
            optional(&whole, |from| some_digits(text, &one_of(text, from, b".")))
        }
        _ => {
            let date =
                digits(text, &one_of(text, &digits(text, &one_of(text, &digits(text, &[at], 4), b"-"), 2), b"-"), 2);
            let time = digits(text, &one_of(text, &digits(text, &one_of(text, &date, b"T "), 2), b":"), 2);
            let seconds = optional(&time, |from| {
                let whole = digits(text, &one_of(text, from, b":"), 2);
                optional(&whole, |from| some_digits(text, &one_of(text, from, b".,")))
            });
            let zones = repeated(&seconds, |from| {
                let start = optional(from, |from| one_of(text, from, b" "));
                let mut ends = word(text, &start, b"Z");
                ends.extend(word(text, &start, b"UTC"));
                let hours = digits(text, &one_of(text, &start, b"+-"), 2);
                ends.extend(optional(&hours, |from| digits(text, &optional(from, |from| one_of(text, from, b":")), 2)));
                ends
            });
            optional(&zones, |from| {
                let mut ends = Vec::new();
                for &open in &one_of(text, from, b"[") {
                    if let Some(close) = text[open..].iter().position(|&b| b == b']').filter(|&length| length > 0) {
                        ends.push(open + close + 1);
                    }
                }
                ends
            })
        }
    }
}

/// Whether a line of output matches a line of an output block, from its `segment`th piece at byte `at`.
fn line_matches(pieces: &[&str], segment: usize, text: &[u8], at: usize) -> bool {
    match pieces.get(segment) {
        None => at == text.len(),
        Some(&piece @ ("<uuid>" | "<instant>" | "<n>" | "<hex>" | "<fingerprint>")) => {
            placeholder(piece, text, at).into_iter().any(|end| line_matches(pieces, segment + 1, text, end))
        }
        Some(literal) => {
            text[at..].starts_with(literal.as_bytes()) && line_matches(pieces, segment + 1, text, at + literal.len())
        }
    }
}

/// A line of an output block cut into its literal text and its placeholders.
fn pieces(line: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = line;
    while let Some(at) = ["<uuid>", "<instant>", "<n>", "<hex>", "<fingerprint>"]
        .iter()
        .filter_map(|name| rest.find(name).map(|at| (at, *name)))
        .min()
    {
        let (start, name) = at;
        if start > 0 {
            pieces.push(&rest[..start]);
        }
        pieces.push(name);
        rest = &rest[start + name.len()..];
    }
    if !rest.is_empty() {
        pieces.push(rest);
    }
    pieces
}

/// Whether a program printed what an output block shows: line for line, `<uuid>`, `<instant>`, `<n>`, `<hex>` and
/// `<fingerprint>` standing for such a value inside a line and a line of `...` for any number of lines.
fn printed_as(shown: &str, printed: &str) -> bool {
    let want = output_lines(shown);
    let got = output_lines(printed);
    let mut tried = HashMap::new();
    lines_match(&want, &got, 0, 0, &mut tried)
}

fn lines_match(want: &[&str], got: &[&str], w: usize, g: usize, tried: &mut HashMap<(usize, usize), bool>) -> bool {
    if let Some(&known) = tried.get(&(w, g)) {
        return known;
    }
    let result = match want.get(w) {
        None => g == got.len(),
        Some(&"...") => (g..=got.len()).any(|next| lines_match(want, got, w + 1, next, tried)),
        Some(line) => {
            g < got.len()
                && line_matches(&pieces(line), 0, got[g].as_bytes(), 0)
                && lines_match(want, got, w + 1, g + 1, tried)
        }
    };
    tried.insert((w, g), result);
    result
}

/// The TLS test server's certificate fingerprint, 64 hexadecimal digits.
fn fingerprint(servers: &Servers) -> String {
    servers.fingerprint.replace([':', ' '], "")
}

/// The TLS test server's URL for `database`, an empty one for a server-level connection, with that server's
/// fingerprint, as the quickstart's `MNEMIC_URL` carries its server's.
fn tls_url(servers: &Servers, database: &str) -> String {
    let base = servers.tls_url.trim_end_matches('/');
    format!("{base}/{database}?fingerprint={}", fingerprint(servers))
}

/// A blocking connection to `database` on the TLS test server, trusted by its fingerprint.
fn connect(servers: &Servers, database: &str) -> mnemic::blocking::Connection {
    let fingerprint: CertificateFingerprint = fingerprint(servers).parse().unwrap();
    let config =
        Config::parse(&servers.tls_url).unwrap().with_database(database).with_certificate_fingerprint(fingerprint);
    mnemic::blocking::Connection::connect_with(&config).expect("a connection to the TLS test server")
}

/// A URL a program's text holds, `tcp://` or `tcps://` and a host, and its host.
fn literal_url(code: &str) -> Option<(String, String)> {
    for scheme in ["tcps://", "tcp://"] {
        let mut rest = code;
        while let Some(at) = rest.find(scheme) {
            let after = &rest[at + scheme.len()..];
            let end = after.find(|c: char| c == '"' || c == '\'' || c.is_whitespace()).unwrap_or(after.len());
            let url = &after[..end];
            let authority = url.split('/').next().unwrap_or("");
            let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
            let host = host
                .rsplit_once(':')
                .filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()))
                .map_or(host, |(h, _)| h);
            if !host.is_empty() && !host.contains(['{', '<']) {
                return Some((format!("{scheme}{url}"), host.to_owned()));
            }
            rest = after;
        }
    }
    None
}

/// Fails unless rustfmt, with its defaults, leaves `code` as it is. The code goes to rustfmt's input, so a `mod`
/// it declares is not looked for; rustfmt's `--check` of its input prints the diff and still exits with 0, so the
/// diff it prints fails the check as its exit code does.
fn check_formatted(work: &Path, label: &str, code: &str) {
    let mut child = Command::new("rustfmt")
        .args(["--edition", "2024", "--check"])
        .current_dir(work)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("FAIL: rustfmt, which checks the guide's examples, did not run: {e}"));
    child.stdin.take().unwrap().write_all(code.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success() && output.stdout.is_empty(),
        "{label}: the example is not formatted as rustfmt formats it:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// What a guide run made: the databases, dropped from the TLS server when it ends, and the folder its project is in,
/// removed then.
struct Made<'a> {
    servers: &'a Servers,
    databases: Vec<String>,
    folder: PathBuf,
}

impl Drop for Made<'_> {
    fn drop(&mut self) {
        let fingerprint: Result<CertificateFingerprint, _> = fingerprint(self.servers).parse();
        if let (Ok(fingerprint), Ok(config)) = (fingerprint, Config::parse(&self.servers.tls_url))
            && let Ok(conn) =
                mnemic::blocking::Connection::connect_with(&config.with_certificate_fingerprint(fingerprint))
        {
            for name in &self.databases {
                let _ = conn.execute(format!("DROP DATABASE [{name}]"));
            }
        }
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// Waits for an example, killing it when it runs too long, and returns what it printed. A failed example whose text
/// holds a URL whose host its output names connected with it, which the failure says.
fn finish(mut child: Child, label: &str, code: &str) -> String {
    let stdout = drain(child.stdout.take().unwrap());
    let stderr = drain(child.stderr.take().unwrap());
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > EXAMPLE_TIMEOUT {
            let _ = child.kill();
            panic!("{label}: the example ran longer than {EXAMPLE_TIMEOUT:?}:\n{code}");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = stdout.join().unwrap().unwrap();
    let stderr = stderr.join().unwrap().unwrap();
    if !status.success() {
        if let Some((url, host)) = literal_url(code).filter(|(_, host)| stdout.contains(host) || stderr.contains(host))
        {
            panic!(
                "{label}: the example connects with the literal URL {url}, which names the server {host}: a program reads \
                 its connection from MNEMIC_URL (STYLE rule 16):\n{code}\n{stdout}\n{stderr}"
            );
        }
        panic!("{label}: the example failed ({status}):\n{code}\n{stdout}\n{stderr}");
    }
    stdout
}

/// Reads a pipe to its end on a thread of its own, so a program that prints much never waits on a full pipe.
fn drain(mut pipe: impl Read + Send + 'static) -> JoinHandle<std::io::Result<String>> {
    std::thread::spawn(move || {
        let mut text = String::new();
        pipe.read_to_string(&mut text).map(|_| text)
    })
}

/// One example to run: where it came from, its text, its binary, its `MNEMIC_URL`, the variables the pages exported
/// before it, the output blocks that show what it prints, each with where it stands, and whether it leaves the
/// database as the README left it, as every program but the README's and those of the section that migrates does.
struct Example {
    label: String,
    code: String,
    binary: String,
    url: String,
    exported: Vec<(String, String)>,
    shown: Vec<(String, String)>,
    restores: bool,
}

/// One command of a shell block, as the test mirrors it.
enum Step {
    /// `cargo new <name> --vcs none`.
    New(String),
    /// `cd <name>`.
    Cd(String),
    /// `cargo add <arguments>`.
    Add(Vec<String>),
    /// `cargo run`.
    Run,
    /// `cargo install mnemic-codegen`.
    Install,
    /// A `mnemic-codegen` line.
    Codegen(String),
    /// `export <name>=<value>`.
    Export(String),
}

/// The commands of a shell block, as bash reads them: a line that ends in ` \` goes on, without the backslash, on the
/// next, and so does one that ends in `|`.
fn commands(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut command = String::new();
    for line in code.lines() {
        let line = line.trim();
        if let Some(head) = line.strip_suffix(" \\") {
            command.push_str(head);
            command.push(' ');
        } else if line.ends_with('|') {
            command.push_str(line);
            command.push(' ');
        } else {
            command.push_str(line);
            found.push(std::mem::take(&mut command));
        }
    }
    if !command.trim().is_empty() {
        found.push(command);
    }
    found
}

/// The words of a shell line, a double-quoted word as one.
fn split_shell(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                word.get_or_insert_with(String::new);
            }
            c if c.is_whitespace() && !quoted => words.extend(word.take()),
            c => word.get_or_insert_with(String::new).push(c),
        }
    }
    assert!(!quoted, "an unclosed quote in {line}");
    words.extend(word);
    words
}

/// What a line of a shell block asks for: `None` for an empty line or a comment, and a failure for a command the test
/// does not mirror, which would leave the page untested.
fn step(label: &str, line: &str) -> Option<Step> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let words = split_shell(line);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    Some(match words.as_slice() {
        ["cargo", "new", name, "--vcs", "none"] => Step::New((*name).to_owned()),
        ["cd", name] => Step::Cd((*name).to_owned()),
        ["cargo", "add", arguments @ ..] if !arguments.is_empty() => {
            Step::Add(arguments.iter().map(|word| (*word).to_owned()).collect())
        }
        ["cargo", "run"] => Step::Run,
        ["cargo", "install", "mnemic-codegen"] => Step::Install,
        ["mnemic-codegen", ..] => Step::Codegen(line.to_owned()),
        ["export", assignment] if assignment.contains('=') => {
            Step::Export(assignment.split_once('=').unwrap().0.to_owned())
        }
        ["openssl", ..] => panic!(
            "{label}: openssl, which Windows does not ship, is no command every reader of the guide has: make the \
             certificate in a program, with a crate cargo adds"
        ),
        _ => panic!(
            "{label}: the guide test mirrors no command such as `{line}`: a shell block holds cargo new <name> --vcs \
             none, cd, cargo add, cargo run, cargo install mnemic-codegen, mnemic-codegen and export lines"
        ),
    })
}

/// The value the test gives a variable a page exports: the TLS server's fingerprint, or the password of its URL.
fn exported(servers: &Servers, label: &str, name: &str) -> String {
    match name {
        "MNEMIC_TLS_FINGERPRINT" => fingerprint(servers),
        "SHOP_DB_PASSWORD" => {
            Config::parse(&servers.tls_url).unwrap().password().expect("the TLS test URL names a password").to_owned()
        }
        _ => panic!("{label}: the guide test gives no value to {name}, which the page exports"),
    }
}

/// The options of `cargo add` that take a value, which the crates it names are read past.
fn takes_value(option: &str) -> bool {
    ["--features", "-F", "--rename", "--target", "--registry", "--path", "--git", "--branch", "--tag", "--rev"]
        .contains(&option)
}

/// The crates one `cargo add` names, each with the options it applies to it: `--features` given for several crates
/// holds a `<crate>/<feature>` for each, as cargo reads it, and every other option applies to each.
fn add_commands(arguments: &[String]) -> Vec<(String, Vec<String>)> {
    let mut crates = Vec::new();
    let mut features = Vec::new();
    let mut options = Vec::new();
    let mut words = arguments.iter();
    while let Some(word) = words.next() {
        if let Some(value) = word.strip_prefix("--features=").or_else(|| word.strip_prefix("-F=")) {
            features.extend(value.split([',', ' ']).filter(|f| !f.is_empty()).map(str::to_owned));
        } else if word == "--features" || word == "-F" {
            let value = words.next().expect("--features names its features");
            features.extend(value.split([',', ' ']).filter(|f| !f.is_empty()).map(str::to_owned));
        } else if word.starts_with('-') {
            options.push(word.clone());
            if takes_value(word) && !word.contains('=') {
                options.push(words.next().expect("the option names its value").clone());
            }
        } else {
            crates.push(word.clone());
        }
    }
    let single = crates.len() == 1;
    crates
        .into_iter()
        .map(|spec| {
            let name = spec.split_once('@').map_or(spec.as_str(), |(name, _)| name).to_owned();
            let own: Vec<String> = features
                .iter()
                .filter_map(|feature| match feature.split_once('/') {
                    Some((owner, feature)) if owner == name => Some(feature.to_owned()),
                    None if single => Some(feature.clone()),
                    _ => None,
                })
                .collect();
            let mut command = options.clone();
            if !own.is_empty() {
                command.extend(["--features".to_owned(), own.join(",")]);
            }
            (spec, command)
        })
        .collect()
}

/// The folder of this tree's crate `name`, if it is one of them.
fn local_crate(name: &str) -> Option<PathBuf> {
    LOCAL
        .iter()
        .find(|(local, _)| *local == name)
        .map(|(_, folder)| Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(folder).canonicalize().unwrap())
}

/// The workspace's lock file, which pins every crate the guide's pages add.
fn lock_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../Cargo.lock")
}

/// The crate `spec` names, at the version `lock` holds where the page names none.
fn pinned(spec: &str, lock: &str) -> String {
    if spec.contains('@') {
        return spec.to_owned();
    }
    let version = lock
        .split("[[package]]")
        .find_map(|package| {
            let mut lines = package.trim_start().lines();
            (lines.next()? == format!("name = \"{spec}\"")).then(|| lines.next())??.strip_prefix("version = \"")
        })
        .and_then(|version| version.strip_suffix('"'))
        .unwrap_or_else(|| panic!("a page adds the crate {spec}, which rust/Cargo.lock does not pin"));
    format!("{spec}@{version}")
}

/// A manifest with each of this tree's crates its `[dependencies]` names by `path` named as `cargo add` names the
/// published crate, by its version and features alone, which `[patch.crates-io]` then takes from this tree.
fn published(manifest: &str) -> String {
    let mut out = String::new();
    let mut section = "";
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            section = trimmed;
        }
        let local = trimmed.split_once(" = ").is_some_and(|(name, _)| local_crate(name.trim()).is_some());
        match line.find("path = \"") {
            Some(start) if local && section.ends_with("dependencies]") => {
                let value = start + "path = \"".len();
                let end = value + line[value..].find('"').unwrap() + 1;
                let (before, after) = (&line[..start], &line[end..]);
                let line = match before.strip_suffix(", ") {
                    Some(before) => format!("{before}{after}"),
                    None => format!("{before}{}", after.strip_prefix(", ").unwrap_or(after)),
                };
                // A dependency of a version alone is a string, as cargo writes one.
                let (name, value) = line.split_once(" = ").unwrap();
                match value.strip_prefix("{ version = ").and_then(|version| version.strip_suffix(" }")) {
                    Some(version) if !version.contains(',') => writeln!(out, "{name} = {version}").unwrap(),
                    _ => writeln!(out, "{line}").unwrap(),
                }
            }
            _ => writeln!(out, "{line}").unwrap(),
        }
    }
    out
}

/// The section that takes this tree's crates in place of crates.io's.
fn patches() -> String {
    let mut out = String::from("\n[patch.crates-io]\n");
    for (name, _) in LOCAL {
        let folder = local_crate(name).unwrap();
        writeln!(out, "{name} = {{ path = '{}' }}", folder.display()).unwrap();
    }
    out
}

/// Runs cargo in `folder` with `arguments`, failing the page at `label` when it fails.
fn cargo(folder: &Path, label: &str, arguments: &[String]) {
    let program = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let output = Command::new(program)
        .args(arguments)
        .current_dir(folder)
        .env("CARGO_TARGET_DIR", target())
        .output()
        .unwrap_or_else(|e| panic!("cargo did not run: {e}"));
    assert!(
        output.status.success(),
        "{label}: cargo {} failed:\n{}",
        arguments.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The target folder every guide run's project builds in.
fn target() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("guide").join("target")
}

/// The run of one guide: the servers, what its programs' names start with, the database and what the README left in it, the folder a reader's terminal
/// is in and the project, the variables the pages exported, the files the generator wrote, and the programs written so
/// far.
struct Run<'a> {
    servers: &'a Servers,
    prefix: String,
    database: String,
    baseline: Option<Vec<String>>,
    folder: PathBuf,
    project: Option<PathBuf>,
    exported: Vec<(String, String)>,
    generated: Vec<PathBuf>,
    pending: Vec<Example>,
    /// Each program that ran, by its binary: where it came from and what it printed.
    printed: HashMap<String, (String, String)>,
    ran: usize,
}

impl Run<'_> {
    /// The project, which a program or a command before the README's `cargo new` lacks.
    fn project(&self, label: &str) -> PathBuf {
        self.project.clone().unwrap_or_else(|| {
            panic!("{label}: no project yet: the README's ## Install makes it with cargo new <name> --vcs none and cd")
        })
    }

    /// Mirrors one command of a shell block.
    fn mirror(&mut self, label: &str, step: Step) {
        match step {
            Step::New(name) => {
                assert!(self.project.is_none(), "{label}: a second cargo new: the guide runs in one project");
                cargo(&self.folder, label, &["new".to_owned(), name.clone(), "--vcs".to_owned(), "none".to_owned()]);
                let created = self.folder.join(&name);
                let manifest = created.join("Cargo.toml");
                let mut text = std::fs::read_to_string(&manifest).unwrap();
                text.push_str(&patches());
                std::fs::write(&manifest, text).unwrap();
                std::fs::copy(lock_file(), created.join("Cargo.lock")).unwrap();
                // A folder whose empty rustfmt.toml holds rustfmt to its defaults when it checks the programs.
                std::fs::create_dir_all(created.join("fmt")).unwrap();
                std::fs::write(created.join("fmt").join("rustfmt.toml"), "").unwrap();
            }
            Step::Cd(name) => {
                let into = self.folder.join(&name);
                assert!(into.join("Cargo.toml").is_file(), "{label}: cd {name}, which is no project cargo new made");
                self.folder.clone_from(&into);
                self.project = Some(into);
            }
            Step::Add(arguments) => {
                let project = self.project(label);
                let lock = std::fs::read_to_string(lock_file()).unwrap();
                for (spec, options) in add_commands(&arguments) {
                    let name = spec.split_once('@').map_or(spec.as_str(), |(name, _)| name);
                    let mut command = vec!["add".to_owned()];
                    match local_crate(name) {
                        Some(folder) => command.extend(["--path".to_owned(), folder.display().to_string()]),
                        None => command.push(pinned(&spec, &lock)),
                    }
                    command.extend(options);
                    cargo(&project, label, &command);
                }
                let manifest = project.join("Cargo.toml");
                let text = std::fs::read_to_string(&manifest).unwrap();
                std::fs::write(&manifest, published(&text)).unwrap();
            }
            Step::Run | Step::Install => {}
            Step::Codegen(line) => {
                self.run_pending();
                let project = self.project(label);
                self.generated.extend(self.codegen(&project, label, &line));
            }
            Step::Export(name) => {
                let value = exported(self.servers, label, &name);
                self.exported.retain(|(known, _)| *known != name);
                self.exported.push((name, value));
            }
        }
    }

    /// Runs a `mnemic-codegen` line against the guide's database, with `MNEMIC_URL` as the programs get it and the
    /// variables the pages exported, and returns the file it wrote.
    fn codegen(&self, project: &Path, label: &str, line: &str) -> Option<PathBuf> {
        let mut arguments: Vec<OsString> = Vec::new();
        let mut out = None;
        let mut words = split_shell(line).into_iter();
        while let Some(word) = words.next() {
            let is_out = word == "--out";
            arguments.push(word.into());
            if is_out {
                let path = project.join(words.next().expect("--out names a file"));
                arguments.push(path.clone().into());
                out = Some(path);
            }
        }
        let url = tls_url(self.servers, &self.database);
        let exported = self.exported.clone();
        let environment = move |name: &str| match name {
            "RUSTFMT" => std::env::var_os(name),
            "MNEMIC_URL" => Some(url.clone().into()),
            _ => exported.iter().find(|(known, _)| known == name).map(|(_, value)| value.into()),
        };
        assert_eq!(mnemic_codegen::cli::main_with(arguments, environment), 0, "{label}: {line} failed");
        out
    }

    /// Builds every program written so far and runs, in order, each that has not run.
    fn run_pending(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let project = self.project.clone().expect("a project for the programs");
        cargo(&project, "the guide's programs", &["build".to_owned(), "--bins".to_owned()]);
        let built = target().join("debug");
        for example in std::mem::take(&mut self.pending) {
            let program = built.join(format!("{}{}", example.binary, std::env::consts::EXE_SUFFIX));
            let mut command = Command::new(program);
            command.current_dir(&project).env("MNEMIC_URL", &example.url);
            for name in ["MNEMIC_TLS_FINGERPRINT", "SHOP_DB_PASSWORD"] {
                command.env_remove(name);
            }
            for (name, value) in &example.exported {
                command.env(name, value);
            }
            let child = command
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap_or_else(|e| panic!("{}: {e}", example.label));
            let printed = finish(child, &example.label, &example.code);
            println!("{} printed:\n{printed}", example.label);
            assert!(
                !example.code.contains("println!") || !printed.trim().is_empty(),
                "{}: the example printed nothing:\n{}",
                example.label,
                example.code
            );
            for (place, shown) in &example.shown {
                compare(place, &example.label, shown, &printed);
            }
            if example.restores {
                self.check_restored(&example.label);
            }
            self.printed.insert(example.binary, (example.label, printed));
            self.ran += 1;
        }
    }

    /// Fails unless the database holds what the README left in it, as a program that changed it put it back.
    fn check_restored(&self, label: &str) {
        let baseline = self.baseline.as_ref().expect("what the README left in the database");
        let conn = connect(self.servers, &self.database);
        let now = catalog(&conn);
        conn.close().unwrap();
        let differs = difference(baseline, &now);
        assert!(
            differs.is_empty(),
            "{label}: the program leaves the sample database other than the README made it, so a program after it, \
             and this one run again, would read other rows: put back what it changes (STYLE rules 15 and 18) (- what \
             the README left, + what the program left):\n{}",
            differs.join("\n")
        );
    }

    /// Holds an output block to what a program prints: now, if it ran, or once it runs.
    fn expect(&mut self, binary: &str, place: String, shown: String) {
        if let Some(example) = self.pending.iter_mut().find(|example| example.binary == binary) {
            example.shown.push((place, shown));
        } else {
            let (label, printed) = &self.printed[binary];
            compare(&place, label, &shown, printed);
        }
    }
}

/// Fails unless a program printed what an output block shows.
fn compare(place: &str, program: &str, shown: &str, printed: &str) {
    let line = program.rsplit_once(':').map_or(program, |(_, line)| line);
    assert!(
        printed_as(shown, printed),
        "{place}: the output block is not what the program on line {line} printed:\n--- the block\n{shown}--- printed\n{printed}"
    );
}

/// The page's last section that holds a block, See also aside: the one section of codegen.md that may migrate.
fn closing_section(blocks: &[Block]) -> &str {
    blocks.iter().map(|block| block.section.as_str()).rev().find(|section| *section != "See also").unwrap_or("")
}

/// Whether a page migrates the sample database, as only the README and codegen.md's last section may.
fn migrates(blocks: &[Block]) -> bool {
    blocks.iter().any(|block| block.language == "rust" && block.code.contains("BEGIN MIGRATION"))
}

/// Holds a page's blocks to the rules no run has to wait for: each program titled `src/main.rs` and each generated
/// file with the file it is, the README's install command alone first under `## Install`, its collections before its
/// first program, an output after each README program and each page's first program, and migrations only where the
/// guide makes them.
fn check_page(page: &str, blocks: &[Block]) {
    let readme = page == "README.md";
    let closing = closing_section(blocks);
    let mut first = true;
    for (b, block) in blocks.iter().enumerate() {
        let label = format!("{page}:{}", block.line);
        if SHELLS.contains(&block.language.as_str()) {
            for command in commands(&block.code) {
                step(&label, &command);
            }
        }
        if block.language != "rust" {
            continue;
        }
        if block.generated {
            assert!(
                !block.title.is_empty() && block.code.starts_with("// Generated by mnemic-codegen "),
                "{label}: a generated block is titled with the file mnemic-codegen wrote, and is that file"
            );
            continue;
        }
        assert_eq!(block.title, PROGRAM, "{label}: a program names its file: ```rust title=\"{PROGRAM}\"");
        let migration = block.code.contains("BEGIN MIGRATION");
        let collections = readme && block.section == "The examples' collections";
        let codegen = page == "codegen.md" && block.section == closing;
        assert!(
            !migration || collections || codegen,
            "{label}: only the README's collections and the last section of codegen.md migrate the sample database \
             (STYLE rule 15)"
        );
        let shows = blocks[b + 1..].iter().take_while(|next| next.language != "rust").any(|next| next.output);
        assert!(
            shows || !(readme || first),
            "{label}: the program shows no output: write \"It prints:\" and a text block after it"
        );
        first = false;
    }
    if readme {
        let install: Vec<&Block> = blocks.iter().filter(|block| block.section == "Install").collect();
        let alone = install
            .first()
            .is_some_and(|block| SHELLS.contains(&block.language.as_str()) && block.code.trim() == "cargo add mnemic");
        assert!(alone, "README.md: the first block under ## Install is the install command alone, `cargo add mnemic`");
        let at = |name: &str| blocks.iter().position(|block| block.language == "rust" && block.section == name);
        let (collections, program) = (at("The examples' collections"), at("A first program"));
        assert!(
            collections.is_some() && program.is_some() && collections < program,
            "README.md: the program under ## The examples' collections, which creates the sample database, comes \
             before the one under ## A first program"
        );
    }
}

/// The collections, enums and rows of a database, as the test compares them: each collection's `DESCRIBE COLLECTION`
/// but its identity and counts, its rows but their `Meta`, and each enum but its identity. A temporal collection's
/// rows are its versions valid now or later, since its past is history that no program can take back, while a version
/// scheduled for later is one it can cancel. Each such version keeps its `Meta`'s `ValidFrom` and `ValidTo`, so a
/// program that cuts or extends a current version's validity changes the catalog. The rest of `Meta`, such as when a
/// row was written, changes with every write that puts a row back.
fn catalog(conn: &mnemic::blocking::Connection) -> Vec<String> {
    let mut found = Vec::new();
    let collections = conn.execute("FROM [Mnemic].[Collections] ORDER BY [Name] SELECT [Name]").unwrap();
    for row in collections.rows() {
        let name: String = row.get("Name").unwrap();
        if name.starts_with("[Mnemic].") {
            continue;
        }
        let described = conn.execute(format!("DESCRIBE COLLECTION {name}")).unwrap();
        let mut temporal = false;
        for row in described.rows() {
            for (column, value) in row.iter() {
                temporal |= column == "IsTemporal" && matches!(value, mnemic::Value::Bool(true));
                if !["CollectionId", "DocumentCount", "NextAutoIncrementId"].contains(&column) {
                    found.push(format!("{name} {column}: {value:?}"));
                }
            }
        }
        let read = if temporal {
            format!("FROM {name} IN BETWEEN NOW AND '9999-12-31T23:59:59.9999999Z'")
        } else {
            format!("FROM {name}")
        };
        let mut rows: Vec<String> = conn
            .execute(read)
            .unwrap()
            .rows()
            .iter()
            .map(|row| {
                let fields: Vec<String> = row
                    .iter()
                    .filter_map(|(column, value)| {
                        if column != "Meta" {
                            return Some(format!("{column}: {value:?}"));
                        }
                        if !temporal {
                            return None;
                        }
                        let mnemic::Value::Object(meta) = value else {
                            panic!("{name}: a temporal version's Meta is an object, not {value:?}");
                        };
                        let bound = |field: &str| {
                            meta.get(field).unwrap_or_else(|| panic!("{name}: a version's Meta holds no {field}"))
                        };
                        Some(format!("Meta: ValidFrom {:?}, ValidTo {:?}", bound("ValidFrom"), bound("ValidTo")))
                    })
                    .collect();
                format!("{name} row ({})", fields.join(", "))
            })
            .collect();
        rows.sort();
        found.extend(rows);
    }
    for row in conn.execute("FROM [Mnemic].[Enums] ORDER BY [Name]").unwrap().rows() {
        let fields: Vec<String> = row
            .iter()
            .filter(|(column, _)| *column != "Id")
            .map(|(column, value)| format!("{column}: {value:?}"))
            .collect();
        found.push(format!("enum ({})", fields.join(", ")));
    }
    found
}

/// The lines two catalogs hold a different number of times: `- ` and a line that `want` holds more often, `+ ` and
/// one that `got` does, each as often as it differs.
fn difference(want: &[String], got: &[String]) -> Vec<String> {
    let mut counts: HashMap<&str, i64> = HashMap::new();
    for line in want {
        *counts.entry(line).or_default() -= 1;
    }
    for line in got {
        *counts.entry(line).or_default() += 1;
    }
    let mut lines: Vec<String> = counts
        .into_iter()
        .filter(|(_, count)| *count != 0)
        .flat_map(|(line, count)| {
            let sign = if count > 0 { '+' } else { '-' };
            std::iter::repeat_n(format!("{sign} {line}"), usize::try_from(count.unsigned_abs()).unwrap())
        })
        .collect();
    lines.sort();
    lines
}

/// Fails unless the README's collections are the sample page's: its script, run in a database of its own, makes the
/// catalog and rows the README's program made.
fn check_sample(run: &Run<'_>, made: &mut Made<'_>, script: &[String], label: &str) {
    let sample = unique("guide_sample");
    connect(run.servers, "").execute(format!("CREATE DATABASE [{sample}]")).unwrap();
    made.databases.push(sample.clone());
    let conn = connect(run.servers, &sample);
    for statement in script {
        conn.execute(statement.as_str())
            .unwrap_or_else(|e| panic!("MqlReference/sample-database.md: {statement}: {e}"));
    }
    let want = catalog(&conn);
    conn.close().unwrap();
    let conn = connect(run.servers, &run.database);
    let got = catalog(&conn);
    conn.close().unwrap();
    let differs = difference(&want, &got);
    assert!(
        differs.is_empty(),
        "{label}: the README's collections are not the sample database MqlReference/sample-database.md's script \
         makes (- the sample's, + the README's):\n{}",
        differs.join("\n")
    );
}

/// Runs every page of the guide in `dir`, as a reader follows it, each program named from `prefix`: the README, then
/// the pages its list links in that order, the page that migrates the sample database last. The pages, in the order
/// they ran.
fn run_guide(dir: &Path, prefix: &str) -> Vec<String> {
    let _one = RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    let manual = manual(dir);
    let pages = pages(dir);
    let mut read: Vec<(usize, String, Vec<Block>)> = pages
        .iter()
        .enumerate()
        .map(|(index, page)| {
            let text = std::fs::read_to_string(dir.join(page)).unwrap();
            let fenced = blocks(page, &text);
            check_page(page, &fenced);
            (index, page.clone(), fenced)
        })
        .collect();
    if let Some(at) = read.iter().skip(1).position(|(_, _, fenced)| migrates(fenced)) {
        let migrating = read.remove(at + 1);
        read.push(migrating);
    }
    check_quickstart(&manual);
    let script = sample_script(&manual);

    let servers = servers();
    let folder = std::env::temp_dir().join(format!("mnemic-guide-{}-{prefix}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let database = unique("guide_shop");
    connect(&servers, "").execute(format!("CREATE DATABASE [{database}]")).unwrap();
    let mut made = Made { servers: &servers, databases: vec![database.clone()], folder: folder.clone() };
    let mut run = Run {
        servers: &servers,
        prefix: prefix.to_owned(),
        database,
        baseline: None,
        folder,
        project: None,
        exported: Vec::new(),
        generated: Vec::new(),
        pending: Vec::new(),
        printed: HashMap::new(),
        ran: 0,
    };
    for (index, page, fenced) in &read {
        examples(&mut run, &mut made, &script, *index, page, fenced);
        if run.baseline.is_none() {
            run.run_pending();
            let conn = connect(run.servers, &run.database);
            run.baseline = Some(catalog(&conn));
            conn.close().unwrap();
        }
    }
    run.run_pending();
    println!("{} examples of {} pages ran", run.ran, pages.len());
    read.into_iter().map(|(_, page, _)| page).collect()
}

/// Runs a page's blocks in order: its shell blocks as a reader's terminal, its programs, and the output blocks after
/// them. Once the README's collections section ran, the sample database is checked, and every program after the
/// README's, but those of the section that migrates, is held to leave the database as the README left it.
fn examples(run: &mut Run<'_>, made: &mut Made<'_>, script: &[String], index: usize, page: &str, fenced: &[Block]) {
    let readme = page == "README.md";
    let (migrating, closing) = (!readme && migrates(fenced), closing_section(fenced));
    let mut last: Option<String> = None;
    let mut last_command: Option<usize> = None;
    let mut collections: Option<String> = None;
    for (b, block) in fenced.iter().enumerate() {
        let label = format!("{page}:{}", block.line);
        if let Some(created) = collections.take_if(|_| block.section != "The examples' collections") {
            run.run_pending();
            check_sample(run, made, script, &created);
        }
        if block.output {
            if let Some(command) = last_command {
                panic!(
                    "{label}: an output block after the command on line {command}, whose output the guide test does not read"
                );
            }
            let binary =
                last.as_deref().unwrap_or_else(|| panic!("{label}: an output block before any program on the page"));
            run.expect(binary, label, block.code.clone());
            continue;
        }
        if SHELLS.contains(&block.language.as_str()) {
            // The README's install command adds the client to a crate a reader already has.
            let install = readme && fenced.iter().position(|first| first.section == "Install") == Some(b);
            for command in commands(&block.code) {
                let Some(step) = step(&label, &command).filter(|_| !install) else {
                    continue;
                };
                if block.no_run && !matches!(step, Step::Export(_)) {
                    continue;
                }
                match step {
                    Step::Run => assert!(last.is_some(), "{label}: cargo run before any program on the page"),
                    Step::Codegen(_) => last_command = Some(block.line),
                    _ => {}
                }
                run.mirror(&label, step);
            }
            continue;
        }
        if block.language != "rust" {
            continue;
        }
        let project = run.project(&label);
        check_formatted(&project.join("fmt"), &label, &block.code);
        if block.generated {
            let written = run.generated.last().unwrap_or_else(|| panic!("{label}: a generated file no command wrote"));
            assert_eq!(
                written.strip_prefix(&project).ok(),
                Some(Path::new(&block.title)),
                "{label}: the block is titled {}, and mnemic-codegen last wrote {}",
                block.title,
                written.display()
            );
            let text = std::fs::read_to_string(written).unwrap();
            let rest = |text: &str| text.split_once('\n').map(|(_, rest)| rest.to_owned());
            assert_eq!(
                rest(&text),
                rest(&block.code),
                "{label}: the block is not the file mnemic-codegen wrote:\n{text}"
            );
            assert!(text.starts_with("// Generated by mnemic-codegen from Mnemic "), "{text}");
            continue;
        }
        let binary = format!("{}p{index}_{b}", run.prefix);
        let folder = project.join("src").join("bin").join(&binary);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("main.rs"), &block.code).unwrap();
        for file in &run.generated {
            let module = file.file_stem().unwrap().to_string_lossy();
            if block.code.contains(&format!("mod {module};")) {
                std::fs::copy(file, folder.join(file.file_name().unwrap())).unwrap();
            }
        }
        // The README makes the sample database, and the section that migrates changes it for good.
        let keeps_its_change = readme || (migrating && block.section == closing);
        run.pending.push(Example {
            label: label.clone(),
            code: block.code.clone(),
            binary: binary.clone(),
            url: tls_url(run.servers, &run.database),
            exported: run.exported.clone(),
            shown: Vec::new(),
            restores: !keeps_its_change,
        });
        run.printed.remove(&binary);
        last = Some(binary);
        last_command = None;
        if readme && block.section == "The examples' collections" {
            collections = Some(label);
        }
    }
    if let Some(created) = collections {
        run.run_pending();
        check_sample(run, made, script, &created);
    }
}

/// Runs a fixture guide that must fail, and returns the message it fails with.
fn failure(name: &str) -> String {
    let caught = std::panic::catch_unwind(AssertUnwindSafe(|| {
        run_guide(&fixture(name), &format!("f{}_", name.replace('-', "_")))
    }));
    panic_message(&*caught.expect_err("the guide test passed a fixture it must fail"))
}

/// The message a panic's payload holds.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .unwrap_or_default()
}

#[test]
fn the_guide_runs_as_written() {
    run_guide(&guide_dir(), "");
}

#[test]
fn the_harness_runs_a_guide_that_uses_every_mechanism() {
    assert_eq!(run_guide(&fixture("passes"), "fpasses_"), ["README.md", "listed.md"]);
}

/// The page whose last section migrates the sample database runs after every other page, so the page the list
/// links after it reads the database as the README made it.
#[test]
fn the_harness_runs_the_migrating_page_last() {
    assert_eq!(run_guide(&fixture("migration-last"), "fmigration_last_"), ["README.md", "listed.md", "codegen.md"]);
}

/// Each fixture fails at its fault, with a message that holds every piece its row names: where it failed and what
/// shows it failed for that fault, such as the program's own error for a file no command made.
#[test]
fn the_harness_fails_a_guide_at_its_fault() {
    let cases: &[(&str, &[&str])] = &[
        ("unknown-fence", &["README.md:5: the fence's first word, 'golang', names no language the guide test reads"]),
        ("unlisted-page", &["stray.md:1: README.md's \"## Pages\" list does not link this page"]),
        ("missing-page", &["README.md:7: the \"## Pages\" list links absent.md, which is missing from"]),
        ("no-output", &["README.md:60: the program shows no output"]),
        ("page-migration", &["listed.md:3: only the README's collections and the last section of codegen.md migrate"]),
        ("unknown-command", &["README.md:9: the guide test mirrors no command such as `npm install`"]),
        ("collections-late", &["README.md: the program under ## The examples' collections, which creates the sample"]),
        ("output-mismatch", &["README.md:81: the output block is not what the program on line 60 printed"]),
        ("sample-differs", &["README.md:18: the README's collections are not the sample database"]),
        (
            "literal-url",
            &["README.md:60: the example connects with the literal URL tcps://app:app-password@db.example.com"],
        ),
        ("leaves-changes", &["listed.md:3: the program leaves the sample database other than the README made it"]),
        (
            "cuts-validity",
            &[
                "listed.md:3: the program leaves the sample database other than the README made it",
                "- [Fixture].[Rates] row (Id: Int32(1), Rate: Int32(5), Meta: ValidFrom DateTime(DateTime(2026-01-01T\
                 00:00:00.0000000+00:00)), ValidTo Null)",
                "+ [Fixture].[Rates] row (Id: Int32(1), Rate: Int32(5), Meta: ValidFrom DateTime(DateTime(2026-01-01T\
                 00:00:00.0000000+00:00)), ValidTo DateTime(DateTime(2099-01-01T00:00:00.0000000+00:00)))",
            ],
        ),
        ("unmade-file", &["README.md:60: the example failed", "Error: Io(Os { code: 2, kind: NotFound"]),
        (
            "openssl",
            &["listed.md:3: openssl, which Windows does not ship, is no command every reader of the guide has"],
        ),
    ];
    for (name, expected) in cases {
        let message = failure(name);
        for piece in *expected {
            assert!(message.contains(piece), "{name} failed without {piece:?}:\n{message}");
        }
        println!("{name} fails as it should: {}", message.lines().next().unwrap_or(""));
    }
}

/// The output grammar has one owner, the manual's `.tooling/STYLE.md#what-an-output-matches`, and the walkthrough's
/// fixture page `.tooling/walkthrough/fixtures/pages/placeholders.md` holds its cases: its first section's output
/// matches by every form the grammar names, and each later section's fails at the one line the grammar refuses. The
/// harness reads each section's block as bash prints it, and a page the test writes with a carriage return inside a
/// line, which stays part of the line, and with a carriage return before each line feed, which is dropped.
#[test]
fn the_output_grammar_is_the_style_guides() {
    let page = ".tooling/walkthrough/fixtures/pages/placeholders.md";
    let text = std::fs::read_to_string(manual(&guide_dir()).join(page)).unwrap_or_else(|_| {
        panic!("FAIL: {page} is missing from the manual: check out the manual, or set MNEMIC_GUIDE_DIR")
    });
    let fenced = blocks(page, &text);
    let mut cases = 0;
    for (i, block) in fenced.iter().enumerate() {
        let Some(shown) = fenced.get(i + 1).filter(|next| next.output && block.language == "bash") else {
            continue;
        };
        let printed = Command::new("bash").args(["-c", &block.code]).output().expect("bash runs the page's blocks");
        let printed = String::from_utf8(printed.stdout).unwrap();
        let every_form = cases == 0;
        assert_eq!(
            printed_as(&shown.code, &printed),
            every_form,
            "{page}:{}: the section \"{}\" {} by the output grammar:\n--- shown\n{}--- printed\n{printed}",
            shown.line,
            shown.section,
            if every_form { "does not match" } else { "matches" },
            shown.code
        );
        cases += 1;
    }
    let sections = text.lines().filter(|line| line.starts_with("## ")).count();
    assert_eq!(cases, sections, "{page}: a section without a bash block and its output");

    let written = "It prints:\n\n```text\ncarriage before\rcarriage after\n```\n";
    let written = blocks("written.md", written);
    assert!(written[0].output);
    assert!(printed_as(&written[0].code, "carriage before\rcarriage after\n"));
    assert!(!printed_as(&written[0].code, "carriage before\ncarriage after\n"));
    let crlf = blocks("crlf.md", "It prints:\r\n\r\n```text\r\nfirst \t\r\nsecond\r\n```\r\n");
    assert!(crlf[0].output);
    assert!(printed_as(&crlf[0].code, "first\r\nsecond  \r\n\r\n"));
    assert!(!printed_as(&crlf[0].code, "first\u{a0}\nsecond\n"));
}

#[test]
fn a_cargo_add_line_names_each_crate_with_its_own_options() {
    let words = |line: &str| line.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
    let added = add_commands(&words("mnemic --features jiff,serde"));
    assert_eq!(added, [("mnemic".to_owned(), words("--features jiff,serde"))]);
    let added = add_commands(&words("mnemic-opentelemetry opentelemetry@0.33 -F opentelemetry/trace --dev"));
    assert_eq!(
        added,
        [
            ("mnemic-opentelemetry".to_owned(), words("--dev")),
            ("opentelemetry@0.33".to_owned(), words("--dev --features trace")),
        ]
    );
    let manifest = "[dependencies]\nmnemic = { version = \"0.1.0\", path = \"../x\", features = [\"jiff\"] }\n\
                    tokio = { version = \"1\", features = [\"macros\"] }\nmnemic-codegen = { path = \"../y\", version = \"0.1.0\" }\n";
    assert_eq!(
        published(manifest),
        "[dependencies]\nmnemic = { version = \"0.1.0\", features = [\"jiff\"] }\n\
         tokio = { version = \"1\", features = [\"macros\"] }\nmnemic-codegen = \"0.1.0\"\n"
    );
}

#[test]
fn a_crate_named_without_a_version_is_added_at_the_locked_one() {
    let lock = "version = 4\n\n[[package]]\nname = \"serde_core\"\nversion = \"1.0.1\"\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.2\"\n";
    assert_eq!(pinned("serde", lock), "serde@1.0.2");
    assert_eq!(pinned("serde@1", lock), "serde@1");
}

#[test]
fn a_literal_url_is_found_with_its_host() {
    assert_eq!(
        literal_url("Connection::connect(\"tcps://app:app-password@db.example.com:5150/shop\")"),
        Some(("tcps://app:app-password@db.example.com:5150/shop".to_owned(), "db.example.com".to_owned()))
    );
    assert_eq!(literal_url("let tcps = url.starts_with(\"tcps://\");"), None);
    assert_eq!(literal_url("Connection::connect(&env::var(\"MNEMIC_URL\")?)"), None);
}
