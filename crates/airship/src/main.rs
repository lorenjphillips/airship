use std::io::{self, Write};
fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--framework-builtin") {
        return airship::framework_builtin::main(&args[1..]);
    }
    let json = std::env::var("AIRSHIP_JSON").is_ok_and(|v| v == "1")
        || args
            .iter()
            .take_while(|v| v.as_str() != "--")
            .any(|v| v == "--json");
    let outcome =
        airship::cli::execute(&args, std::env::var("AIRSHIP_TEST").is_ok_and(|v| v == "1"));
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
    let output = airship::cli::render(&outcome, json, raw);
    let result = if json || outcome.ok {
        writeln!(io::stdout().lock(), "{output}")
    } else {
        writeln!(io::stderr().lock(), "{output}")
    };
    std::process::ExitCode::from(if result.is_err() {
        1
    } else {
        outcome.exit_code()
    })
}
