#![forbid(unsafe_code)]

use std::process::ExitCode;

mod boundary;
mod docs;
mod lex;
mod lint;
mod release;
mod scrub;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("release") => release::run(&args[1..]),
        Some("scrub") => scrub::run(&args[1..]),
        Some("docs") => docs::run(&args[1..]),
        Some("lint") => lint::run(&args[1..]),
        Some("lint-boundary") if args.len() == 1 => boundary::run(),
        _ => Err(std::io::Error::other(
            "expected release, scrub, docs, lint, or lint-boundary",
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
