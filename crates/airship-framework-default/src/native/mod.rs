mod completions;
pub use completions::{
    COMPLETION_BATCH, completion_check, completion_gap, completion_message, completion_result,
};
mod feedback;
pub use feedback::feedback_check;
mod forge;
mod gates;
pub use gates::{
    REHYDRATE_LIMIT, gate_check, gate_runner, gate_since, main_gate_runner, rehydrate_limit,
};
mod hooks;
mod nudges;
pub use nudges::timed_check;
mod runners;
mod time;

pub use hooks::static_reply;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

const SERVICE_LOST: &str = "The host service did not return; this lane resumes from its checkpoint when the service starts";

pub type Result<T> = std::result::Result<T, String>;

#[derive(Debug, Clone)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub trait Host {
    fn run(&mut self, argv: &[String], cwd: Option<&Path>) -> Result<Output>;
    fn turn(&mut self, argv: &[String], cwd: Option<&Path>) -> Result<Output> {
        self.run(argv, cwd)
    }
    fn rehydrate(
        &mut self,
        argv: &[String],
        cwd: Option<&Path>,
        _limit: Duration,
    ) -> Result<Output> {
        self.run(argv, cwd)
    }
    fn gate(
        &mut self,
        argv: &[String],
        cwd: Option<&Path>,
        log: &Path,
        _limit: Duration,
    ) -> Result<Option<i32>> {
        let output = self.run(argv, cwd)?;
        std::fs::write(log, format!("{}{}", output.stdout, output.stderr))
            .map_err(|e| e.to_string())?;
        Ok(Some(output.code))
    }
    fn airship_bin(&self) -> &Path;
    fn framework_dir(&self) -> &Path;
    fn warning(&mut self, message: &str);
}

pub fn is_runner(mode: &str) -> bool {
    matches!(
        mode,
        "default.build" | "default.review" | "default.resolve" | "default.gate"
    )
}

pub fn hook(mode: &str, request: &Value, host: &mut impl Host) -> Result<Value> {
    let kind = match mode {
        "default.roles" => "role.resolve",
        "default.probe" => "refresh.busy",
        "default.move" => "move.preflight",
        "default.status" => "status.collect",
        "default.ticks" => "tick.check",
        mode if is_runner(mode) => "",
        _ => return Err(format!("unknown framework builtin: {mode}")),
    };
    let result = if request["hook"] == "describe" {
        Ok(
            json!({"api":1,"ok":true,"result":{"hooks":if kind.is_empty() {vec![]} else {vec![kind]},"version":"1.0.0"}}),
        )
    } else if request["dry_run"] == true {
        Ok(
            json!({"api":1,"ok":true,"result":if mode == "default.roles" {hooks::dry_roles(request)} else {json!({})}}),
        )
    } else if request["hook"] != kind || kind.is_empty() {
        Err("unsupported hook".into())
    } else {
        hooks::call(mode, request, host)
    };
    Ok(result.unwrap_or_else(
        |message| json!({"api":1,"ok":false,"error":{"code":"framework_failed","message":message}}),
    ))
}

pub fn runner(mode: &str, spec: Value, unit_dir: &Path, host: &mut impl Host) -> Result<Value> {
    if !is_runner(mode) {
        return Err(format!("unknown framework runner: {mode}"));
    }
    runners::run(mode.trim_start_matches("default."), spec, unit_dir, host)
}

fn string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        _ => value.to_string(),
    }
}
fn text<'a>(value: &'a Value, key: &str, default: &'a str) -> &'a str {
    value[key].as_str().unwrap_or(default)
}
fn rows(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn truth(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
        Value::Number(value) => value.as_f64().is_some_and(|v| v != 0.0),
    }
}
fn cwd(spec: &Value) -> Option<&Path> {
    spec["cwd"].as_str().map(Path::new)
}
fn execute(host: &mut impl Host, spec: &Value, argv: &[&str], check: bool) -> Result<Output> {
    let argv = argv.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let result = host.run(&argv, cwd(spec))?;
    checked(&argv, result, check)
}
fn checked(argv: &[String], result: Output, check: bool) -> Result<Output> {
    if service_lost(&result) {
        return Err(SERVICE_LOST.into());
    }
    if check && result.code != 0 {
        return Err(format!(
            "{}: {}",
            argv.join(" "),
            if result.stderr.trim().is_empty() {
                result.stdout.trim()
            } else {
                result.stderr.trim()
            }
        ));
    }
    Ok(result)
}
fn service_lost(output: &Output) -> bool {
    serde_json::from_str::<Value>(&output.stdout)
        .is_ok_and(|reply| reply["error"]["details"]["reason"] == "interrupted")
}
fn git(host: &mut impl Host, spec: &Value, args: &[&str], check: bool) -> Result<String> {
    let mut argv = vec!["git"];
    argv.extend_from_slice(args);
    execute(host, spec, &argv, check).map(|p| p.stdout.trim().to_owned())
}
fn labels(record: &Value, label: &str) -> bool {
    rows(&record["labels"])
        .iter()
        .any(|x| x.as_str() == Some(label) || x["name"] == label)
}
fn digits(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|c| c.is_ascii_digit())
}
