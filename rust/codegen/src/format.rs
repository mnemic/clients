// SPDX-License-Identifier: Apache-2.0

//! The generated source as rustfmt formats it: rustfmt from the `PATH`, or the program the environment's `RUSTFMT`
//! names, used as given, with edition 2024 and its defaults, whatever `rustfmt.toml` the directory around holds, so the
//! same catalog gives the same bytes wherever the generator runs.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::Error;

/// The status a program ends with that the system could not start and the call that starts one had not noticed, which POSIX
/// allows `posix_spawn` and which an emulated machine does, or a shell that did not find its command.
const NOT_FOUND: i32 = 127;

/// `source` formatted by rustfmt, the one the process environment's `RUSTFMT` names, used as given, or, when it is
/// unset, the one on the `PATH`; an empty `RUSTFMT` names none and is refused.
pub fn rustfmt(source: &str) -> Result<String, Error> {
    Rustfmt::named_by(std::env::var_os("RUSTFMT"))?.format(source)
}

/// The rustfmt the generator runs.
#[derive(Clone, Debug)]
pub(crate) struct Rustfmt {
    program: OsString,
    /// Whether `RUSTFMT` named the program, rather than its being the `rustfmt` on the `PATH`.
    named: bool,
}

impl Rustfmt {
    /// The rustfmt `RUSTFMT` names, given its value, `None` when it is unset: the program it names, used as given, or
    /// `rustfmt` from the `PATH` only when it is unset. As with every variable of the command
    /// (`conventions.md#code-generation`), one that is set but empty is refused, never read as unset: it names no
    /// program.
    pub(crate) fn named_by(variable: Option<OsString>) -> Result<Self, Error> {
        match variable {
            None => Ok(Self { program: "rustfmt".into(), named: false }),
            Some(program) if program.is_empty() => Err(Error::new(
                "RUSTFMT is set but empty, which names no program: unset it to run the rustfmt on the PATH, or name a \
                 rustfmt in it",
            )),
            Some(program) => Ok(Self { program, named: true }),
        }
    }

    /// `source` formatted by this rustfmt.
    pub(crate) fn format(&self, source: &str) -> Result<String, Error> {
        self.format_in(&std::env::temp_dir(), source)
    }

    /// `source` formatted by this rustfmt, which runs in a directory of its own inside `temp`, holding its empty
    /// configuration, so a project's rustfmt.toml never changes what is generated.
    fn format_in(&self, temp: &Path, source: &str) -> Result<String, Error> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let config = temp.join(format!(
            "mnemic-codegen-rustfmt-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&config)
            .map_err(|e| Error::new(format!("a directory for rustfmt's configuration: {e}")))?;
        let config = Scratch(config);
        let config_file = config.0.join("rustfmt.toml");
        std::fs::write(&config_file, "").map_err(|e| Error::new(format!("rustfmt's configuration: {e}")))?;
        let child = Command::new(&self.program)
            .args(["--edition", "2024", "--emit", "stdout", "--quiet", "--config-path"])
            .arg(&config_file)
            .current_dir(&config.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = child.map_err(|e| self.not_started(&e))?;
        // rustfmt reads all of its input before it writes, and is waited for whether or not it took all of it, so it
        // has left its directory before that is removed, and its own refusal is the one reported.
        let written = match child.stdin.take() {
            Some(mut stdin) => stdin.write_all(source.as_bytes()),
            None => Ok(()),
        };
        let output = child.wait_with_output().map_err(|e| Error::new(format!("rustfmt: {e}")))?;
        if output.status.code() == Some(NOT_FOUND) {
            return Err(self.not_started(&"it ended with status 127, as a program that is not there does"));
        }
        if !output.status.success() {
            return Err(Error::new(format!(
                "rustfmt refused the generated source: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        written.map_err(|e| Error::new(format!("writing to rustfmt: {e}")))?;
        String::from_utf8(output.stdout).map_err(|_| Error::new("rustfmt wrote text that is not UTF-8"))
    }

    /// Why this rustfmt did not start, with what makes it start.
    fn not_started(&self, e: &dyn std::fmt::Display) -> Error {
        if self.named {
            Error::new(format!(
                "RUSTFMT names {}, which did not start ({e}): name a rustfmt in it, or unset it to run the rustfmt on \
                 the PATH",
                Path::new(&self.program).display()
            ))
        } else {
            Error::new(format!(
                "rustfmt, which formats the generated source, did not start ({e}): install it with `rustup component \
                 add rustfmt`, or name it in RUSTFMT"
            ))
        }
    }
}

/// A directory of the formatter's own, removed with what it holds on every way out of formatting, a rustfmt that does
/// not start or fails included.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::path::PathBuf;

    use super::Rustfmt;

    #[test]
    fn rustfmt_leaves_no_directory_behind_whether_or_not_it_starts() {
        let temp = std::env::temp_dir().join(format!("mnemic-codegen-unit-rustfmt-{}", std::process::id()));
        std::fs::create_dir_all(&temp).unwrap();
        let entries = || std::fs::read_dir(&temp).unwrap().map(|entry| entry.unwrap().path()).collect::<Vec<_>>();
        let missing = Rustfmt::named_by(Some(temp.join("no-rustfmt-here").into_os_string())).unwrap();
        let refused = missing.format_in(&temp, "fn main(){}\n");
        let after_refused = entries();
        let formatted = Rustfmt::named_by(None).unwrap().format_in(&temp, "fn main(){}\n");
        let after_formatted = entries();
        let _ = std::fs::remove_dir_all(&temp);
        let refused = refused.unwrap_err();
        assert!(
            refused.message().starts_with("RUSTFMT names ") && refused.message().contains("did not start"),
            "{refused}"
        );
        assert_eq!(after_refused, Vec::<PathBuf>::new(), "a rustfmt that did not start");
        assert_eq!(formatted.unwrap(), "fn main() {}\n");
        assert_eq!(after_formatted, Vec::<PathBuf>::new(), "a rustfmt that formatted");
    }

    #[cfg(unix)]
    #[test]
    fn a_rustfmt_that_ends_as_a_program_not_found_did_not_start() {
        use std::os::unix::fs::PermissionsExt;

        let temp = std::env::temp_dir().join(format!("mnemic-codegen-unit-not-found-{}", std::process::id()));
        std::fs::create_dir_all(&temp).unwrap();
        let program = temp.join("rustfmt-in-a-script");
        std::fs::write(&program, "#!/bin/sh\nno-rustfmt-is-here \"$@\"\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let refused = Rustfmt::named_by(Some(program.into_os_string())).unwrap().format_in(&temp, "fn main(){}\n");
        let _ = std::fs::remove_dir_all(&temp);
        let refused = refused.unwrap_err();
        assert!(
            refused.message().starts_with("RUSTFMT names ") && refused.message().contains("did not start"),
            "{refused}"
        );
    }

    #[test]
    fn an_empty_rustfmt_names_no_program_and_an_unset_one_the_path() {
        let refused = Rustfmt::named_by(Some(OsString::new())).unwrap_err();
        assert!(refused.message().starts_with("RUSTFMT is set but empty"), "{refused}");
        let unset = Rustfmt::named_by(None).unwrap();
        assert_eq!((unset.program.as_os_str(), unset.named), (OsStr::new("rustfmt"), false));
        let named = Rustfmt::named_by(Some(" ".into())).unwrap();
        assert_eq!((named.program.as_os_str(), named.named), (OsStr::new(" "), true), "used as given");
    }
}
