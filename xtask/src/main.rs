#![forbid(unsafe_code)]

use std::ffi::OsStr;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};
#[cfg(target_os = "linux")]
use xtask::process_ownership;

#[cfg(target_os = "macos")]
mod bench;
mod boundary;
#[path = "safety/cargo_leg.rs"]
mod cargo_leg;
mod checkpoints;
#[path = "scenarios/config.rs"]
mod config;
mod contract;
#[path = "scenarios/cutover.rs"]
mod cutover;
mod docs;
#[path = "scenarios/hooks_linux.rs"]
mod hooks;
mod phase_b;
mod release;
mod scrub;
#[cfg(target_os = "linux")]
#[path = "scenarios/service.rs"]
mod service;
#[cfg(target_os = "linux")]
#[path = "scenarios/tmux.rs"]
mod tmux;
#[path = "scenarios/transport_service.rs"]
mod transport_service;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = if std::env::args().next().is_some_and(|path| {
        std::path::Path::new(&path)
            .file_name()
            .is_some_and(|name| name == "ssh")
    }) {
        transport_service::ssh(&args)
    } else {
        run(&args)
    };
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
        && (entry.starts_with("test-")
            || matches!(entry.as_str(), "bench" | "cutover-smoke" | "phase-b"))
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
    if let Some(entry) = args.first()
        && (matches!(
            entry.as_str(),
            "test-delivery-linux"
                | "test-service-linux"
                | "test-tmux-linux"
                | "test-transport-linux"
                | "test-hooks-linux"
                | "test-units-linux"
        ) || (cfg!(target_os = "linux") && entry.starts_with("test-")))
        && std::env::var_os("AIRSHIP_LINUX_LEGS").as_deref() != Some(OsStr::new("1"))
    {
        println!("linux leg skipped: {entry} (set AIRSHIP_LINUX_LEGS=1 to enable)");
        return Ok(());
    }
    match args.first().map(String::as_str) {
        Some("cutover-smoke") if args.len() == 1 => cutover::run(),
        Some("cutover-scenario") => cutover::scenario(&args[1..]),
        Some("phase-b") if args.len() == 1 => phase_b::run(),
        Some("release") => release::run(&args[1..]),
        Some("scrub") => scrub::run(&args[1..]),
        Some("test-checkpoints") => checkpoints::run(&args[1..]),
        Some("docs") => docs::run(&args[1..]),
        Some("lint-boundary") if args.len() == 1 => boundary::run(),
        Some("test-delivery") if args.len() == 1 => {
            xtask::scenarios::delivery::run_suite()?;
            #[cfg(target_os = "macos")]
            {
                let evidence = xtask::safety::Fixture::new(&[])?;
                cargo_leg::run("delivery", evidence.root())?;
                evidence.cleanup()?;
            }
            Ok(())
        }
        Some("test-delivery-linux") if args.len() == 1 => xtask::scenarios::delivery::run_suite(),
        Some("delivery-scenario") => xtask::scenarios::delivery::scenario(&args[1..]),
        Some("transport-helper") => transport_service::helper(&args[1..]),
        Some("test-config") if args.len() == 1 => config::run_suite(),
        Some("test-install") if args.len() == 1 => config::run_install_suite(),
        Some("test-config-mutations") if args.len() == 1 => config::run_mutations_suite(),
        Some("config-scenario") => config::scenario(&args[1..]),
        Some("contract") => {
            contract::run(&args[1..])?;
            #[cfg(target_os = "macos")]
            if args.get(1).map(String::as_str) == Some("--check") {
                let evidence = xtask::safety::Fixture::new(&[])?;
                cargo_leg::run("contract", evidence.root())?;
                evidence.cleanup()?;
            }
            Ok(())
        }
        #[cfg(target_os = "macos")]
        Some("test-service") if args.len() == 1 => {
            xtask::scenarios::service::run_suite()?;
            let evidence = xtask::safety::Fixture::new(&[])?;
            cargo_leg::run("service", evidence.root())?;
            evidence.cleanup()
        }
        #[cfg(target_os = "linux")]
        Some("test-service" | "test-service-linux") if args.len() == 1 => service::run_suite(),
        #[cfg(target_os = "linux")]
        Some("service-scenario") => service::scenario(&args[1..]),
        #[cfg(target_os = "linux")]
        Some("service-lost") => service::lost(&args[1..]),
        #[cfg(target_os = "linux")]
        Some("service-managed") => service::managed(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("service-scenario") => xtask::scenarios::service::scenario(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("service-lost") => xtask::scenarios::service::lost(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("service-managed") => xtask::scenarios::service::managed(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("test-service-linux") if args.len() == 1 => {
            let evidence = xtask::safety::Fixture::new(&[])?;
            cargo_leg::run("service", evidence.root())?;
            evidence.cleanup()
        }
        #[cfg(target_os = "linux")]
        Some("test-identity") if args.len() == 1 => cargo_leg::socket_admission(),
        #[cfg(target_os = "macos")]
        Some("test-tmux") if args.len() == 1 => {
            xtask::scenarios::tmux::run_suite()?;
            let evidence = xtask::safety::Fixture::new(&[])?;
            cargo_leg::run("tmux", evidence.root())?;
            evidence.cleanup()
        }
        #[cfg(target_os = "macos")]
        Some("test-tmux-linux") if args.len() == 1 => {
            let evidence = xtask::safety::Fixture::new(&[])?;
            cargo_leg::run("tmux", evidence.root())?;
            evidence.cleanup()
        }
        #[cfg(target_os = "macos")]
        Some("tmux-scenario") => xtask::scenarios::tmux::scenario(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("test-transport-linux") if args.len() == 1 => {
            let evidence = xtask::safety::Fixture::new(&[])?;
            cargo_leg::run("transport", evidence.root())?;
            evidence.cleanup()
        }
        Some("test-transport") if args.len() == 1 => xtask::scenarios::transport::run_suite(),
        #[cfg(target_os = "linux")]
        Some("test-tmux" | "test-tmux-linux") if args.len() == 1 => tmux::run_suite(),
        #[cfg(target_os = "linux")]
        Some("tmux-scenario") => tmux::scenario(&args[1..]),
        Some("test-hooks") if args.len() == 1 => {
            hooks::run_suite()?;
            #[cfg(target_os = "macos")]
            {
                let evidence = xtask::safety::Fixture::new(&[])?;
                cargo_leg::run("hooks", evidence.root())?;
                evidence.cleanup()?;
            }
            Ok(())
        }
        #[cfg(target_os = "linux")]
        Some("test-hooks-linux") if args.len() == 1 => hooks::run_suite(),
        #[cfg(target_os = "macos")]
        Some("test-launchd") if args.len() == 1 => xtask::scenarios::units::run_launchd_suite(),
        #[cfg(target_os = "macos")]
        Some("test-launchd")
            if args.get(1).is_some_and(|arg| arg == "--move-profile") && args.len() == 2 =>
        {
            xtask::scenarios::units::run_launchd_move_suite()
        }
        Some("test-units") if args.len() == 1 => {
            xtask::scenarios::units::run_suite()?;
            #[cfg(target_os = "macos")]
            {
                let evidence = xtask::safety::Fixture::new(&[])?;
                cargo_leg::run("units", evidence.root())?;
                evidence.cleanup()?;
            }
            Ok(())
        }
        Some("test-units-linux") if args.len() == 1 => xtask::scenarios::units::run_suite(),
        Some("units-scenario") => xtask::scenarios::units::scenario(&args[1..]),
        #[cfg(target_os = "macos")]
        Some("test-observations") if args.len() == 1 => xtask::scenarios::observations::run_suite(),
        #[cfg(target_os = "macos")]
        Some("observations-scenario") => xtask::scenarios::observations::scenario(&args[1..]),
        Some("test-safety") if args.len() == 1 => xtask::safety::run_suite(),
        Some("test-identity") if args.len() == 1 => xtask::identity::run_suite(),
        Some("identity-process") if args.len() == 1 => xtask::identity::run_suite(),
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
