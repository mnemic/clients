// SPDX-License-Identifier: Apache-2.0

//! MQL text is read by one scanner: the core's `Scanner`, in `protocol/src/mql.rs`, is the only source of the
//! workspace that spells a comment's delimiters, so the operation name, the subscription check, the statement builder,
//! `mql!` and the code generator, which read MQL text through it, end a line comment at a carriage return as at a line
//! feed and nest block comments alike. A reader of its own would need a block comment's delimiters, which every
//! statement may hold before its first word.

use std::path::{Path, PathBuf};

/// Comment delimiters spelled as literals: a block comment's, as text or bytes, its `*` alone, and a line comment's as
/// bytes. A literal holding more than a delimiter, a statement a test reads, is no scanner's.
const DELIMITERS: [&str; 4] = ["\"/*\"", "\"*/\"", "'*'", "b\"--\""];

/// The scanner, which alone spells them.
const SCANNER: &str = "protocol/src/mql.rs";

/// Every crate's sources, and the fuzz targets'.
const SOURCES: [&str; 8] = [
    "protocol/src",
    "mnemic/src",
    "macros/src",
    "codegen/src",
    "opentelemetry/src",
    "kit/src",
    "integration/src",
    "fuzz/fuzz_targets",
];

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("the workspace holds the core").to_path_buf()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn only_the_core_scanner_spells_a_comment_delimiter() {
    let root = workspace();
    let mut files = Vec::new();
    for dir in SOURCES {
        rust_files(&root.join(dir), &mut files);
    }
    assert!(files.len() > 40, "the workspace's sources are read: {} files", files.len());
    let scanner = std::fs::read_to_string(root.join(SCANNER)).unwrap();
    assert!(
        DELIMITERS.iter().take(3).all(|d| scanner.contains(d)),
        "the scanner spells the block comment's delimiters"
    );
    let mut found = Vec::new();
    for file in files.iter().filter(|f| !f.ends_with(SCANNER)) {
        let text = std::fs::read_to_string(file).unwrap();
        for (n, line) in text.lines().enumerate() {
            if DELIMITERS.iter().any(|d| line.contains(d)) {
                found.push(format!("{}:{}: {}", file.strip_prefix(&root).unwrap().display(), n + 1, line.trim()));
            }
        }
    }
    assert!(found.is_empty(), "MQL text read past the core's Scanner:\n{}", found.join("\n"));
}
