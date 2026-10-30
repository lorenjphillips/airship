#![forbid(unsafe_code)]

use std::process::ExitCode;

mod bench;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("test-safety") if args.len() == 1 => xtask::safety::run_suite(),
        Some("safety-launch") => xtask::safety::launch(&args[1..]),
        Some("safety-helper") => xtask::safety::helper(&args[1..]),
        Some("safety-measure") => xtask::safety::measure(&args[1..]),
        Some("bench") => bench::run(&args[1..]),
        _ => Err(std::io::Error::other("expected test-safety")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
