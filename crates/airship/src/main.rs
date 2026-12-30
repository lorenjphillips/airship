mod codex;

use std::io::{self, Write};
fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(status) = airship::attach::supervisor_mode(&args) {
        return status;
    }
    if let Some(status) = airship::attach::stub(&args) {
        return status;
    }
    if args.first().is_some_and(|arg| arg == "--framework-builtin") {
        return builtin(&args[1..]);
    }
    if let Some(status) = codex::turn(&args) {
        return status;
    }
    if let Some(status) = airship::client::provider_exec(&args) {
        return status;
    }
    if let Some(status) = airship::hooks::execute(&args) {
        return status;
    }
    if let Some(status) = airship::client::host_upgrade_owner(&args) {
        return status;
    }
    if args.first().is_some_and(|arg| arg == "_uninstall-owner") {
        return std::process::ExitCode::from(u8::from(
            args.len() != 1 || airship::service::maintenance_owner().is_err(),
        ));
    }
    if args.first().is_some_and(|arg| arg == "_service-bridge") {
        return std::process::ExitCode::from(u8::from(
            args.len() != 1 || airship::bridge::relay(&airship_engine::config::home()).is_err(),
        ));
    }
    let json = std::env::var("AIRSHIP_JSON").is_ok_and(|v| v == "1")
        || args
            .iter()
            .take_while(|v| v.as_str() != "--")
            .any(|v| v == "--json");
    let outcome =
        airship::cli::execute(&args, std::env::var("AIRSHIP_TEST").is_ok_and(|v| v == "1"));
    if outcome.ok
        && outcome.command == "config get"
        && let Some(raw) = outcome.data["raw"].as_str()
    {
        return std::process::ExitCode::from(u8::from(
            io::stdout().lock().write_all(raw.as_bytes()).is_err(),
        ));
    }
    if !json {
        for warning in &outcome.warnings {
            let _ = writeln!(
                io::stderr().lock(),
                "warning: {} [{}]{}",
                warning.message,
                warning.code,
                warning
                    .hint
                    .as_ref()
                    .map(|hint| format!("\n  hint: {hint}"))
                    .unwrap_or_default()
            );
        }
    }
    if outcome.ok && outcome.command == "status" && args.iter().any(|arg| arg == "--watch") {
        return std::process::ExitCode::SUCCESS;
    }
    let raw = outcome.ok && outcome.command == "schema" && args.iter().any(|arg| arg == "--raw");
    let output = airship::cli::render_with_args(&outcome, json, raw, &args);
    let result = if json || outcome.ok {
        writeln!(io::stdout().lock(), "{output}")
    } else {
        writeln!(io::stderr().lock(), "{output}")
    };
    std::process::ExitCode::from(
        if outcome.command == "transcript"
            && result
                .as_ref()
                .is_err_and(|failure| failure.kind() == io::ErrorKind::BrokenPipe)
        {
            0
        } else if result.is_err() {
            1
        } else if outcome.command == "mobile serve" && outcome.data["stopped_by"] == "signal" {
            130
        } else {
            outcome.exit_code()
        },
    )
}

fn builtin(args: &[String]) -> std::process::ExitCode {
    match airship::framework_builtin::execute(args, &mut io::stdin().lock()) {
        Ok(output) => {
            let result = io::stdout()
                .lock()
                .write_all(output.stdout.as_bytes())
                .and_then(|()| io::stderr().lock().write_all(output.stderr.as_bytes()));
            std::process::ExitCode::from(if result.is_err() {
                1
            } else {
                u8::try_from(output.code).unwrap_or(1)
            })
        }
        Err(failure) => {
            let response = serde_json::json!({"api":1,"ok":false,"error":{"code":failure.code,"message":failure.message}});
            let _ = writeln!(io::stdout().lock(), "{response}");
            std::process::ExitCode::FAILURE
        }
    }
}
