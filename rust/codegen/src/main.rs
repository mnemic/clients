// SPDX-License-Identifier: Apache-2.0

//! `mnemic-codegen`: Rust types of a Mnemic database's collections from its catalog.

fn main() {
    std::process::exit(mnemic_codegen::cli::main(std::env::args_os()));
}
