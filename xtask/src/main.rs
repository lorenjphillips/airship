#![forbid(unsafe_code)]

use std::ffi::OsStr;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};

#[cfg(target_os = "macos")]
mod bench;
#[cfg(target_os = "macos")]
mod contract;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = run(&args);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> std::io::Result<()> {
    if let Some(entry) = args.first()
        && (entry.starts_with("test-") || entry == "bench")
        && std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() != Some(OsStr::new("1"))
    {
        let error = Command::new(std::env::current_exe()?)
            .args(args)
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .stdin(Stdio::null())
            .exec();
        return Err(std::io::Error::other(format!(
            "xtask {entry} guarded launcher failed: {error}"
        )));
    }
    match args.first().map(String::as_str) {
        #[cfg(target_os = "macos")]
        Some("contract") => contract::run(&args[1..]),
        #[cfg(not(target_os = "macos"))]
        Some("contract") => Err(std::io::Error::other(
            "contract is macOS-only for now; Linux contract checks are pending",
        )),
        #[cfg(target_os = "macos")]
        Some("test-service") if args.len() == 1 => xtask::scenarios::service::run_suite(),
        #[cfg(not(target_os = "macos"))]
        Some("test-service") => Err(std::io::Error::other(
            "PENDING: Linux service scenarios require coordinator-owned target dependencies and a full Cargo container build",
        )),
        #[cfg(target_os = "macos")]
        Some("service-scenario") => xtask::scenarios::service::scenario(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("service-lost") => xtask::scenarios::service::lost(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("service-managed") => xtask::scenarios::service::managed(&args[1..]),
        Some("test-safety") if args.len() == 1 => xtask::safety::run_suite(),
        Some("test-identity") if args.len() == 1 => xtask::identity::run_suite(),
        Some("identity-parent") if args.len() == 2 => xtask::identity::parent(&args[1]),
        Some("identity-probe") => xtask::identity::probe(&args[1..]),
        Some("safety-launch") => xtask::safety::launch(&args[1..]),
        Some("safety-helper") => xtask::safety::helper(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("safety-measure") => xtask::safety::measure(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("bench") => bench::run(&args[1..]),
        #[cfg(not(target_os = "macos"))]
        Some("bench" | "safety-measure") => Err(std::io::Error::other(
            "bench is macOS-only for now; Linux benchmark numbers are pending",
        )),
        _ => Err(std::io::Error::other("expected test-safety")),
    }
}
