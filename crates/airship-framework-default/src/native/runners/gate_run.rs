use super::*;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::time::Duration;

const TAIL_LINES: usize = 40;
const ERROR_LINES: usize = 10;
const LINE_CHARS: usize = 400;
const SUMMARY_CHARS: usize = 200;
pub(super) const BISECT_TIMED_OUT: &str = "timed out";

#[derive(Default)]
pub(super) struct Log {
    first_error: Vec<String>,
    tail: VecDeque<String>,
    compiler_refused: bool,
    refused_version: Option<String>,
    disk_low: bool,
    pinned: bool,
}

fn is_error(line: &str) -> bool {
    let line = line.trim();
    [
        "error:", "error[", "Error:", "FAILED ", "--- FAIL", "E   ", "npm ERR!",
    ]
    .iter()
    .any(|prefix| line.starts_with(prefix))
        || line.contains(": error:")
        || line.contains(" panicked at ")
        || line.ends_with("... FAILED")
        || (line.starts_with("make") && line.contains("***"))
}

fn refused_version(line: &str) -> Option<String> {
    let (found, rest) = line.trim().strip_prefix("error: rustc ")?.split_once(' ')?;
    rest.starts_with("is not supported")
        .then(|| found.to_owned())
}

fn scan(input: impl Read) -> Result<Log> {
    let mut reader = BufReader::new(input);
    let mut log = Log::default();
    let mut bytes = vec![];
    loop {
        bytes.clear();
        let count = reader
            .by_ref()
            .take(64 * 1024)
            .read_until(b'\n', &mut bytes)
            .map_err(|e| e.to_string())?;
        if count == 0 {
            return Ok(log);
        }
        let line = String::from_utf8_lossy(&bytes);
        log.compiler_refused |= line.contains("requires rustc");
        if log.refused_version.is_none() {
            log.refused_version = refused_version(&line);
        }
        log.disk_low |= ["No space left on device", "free disk below minimum"]
            .iter()
            .any(|message| line.contains(message));
        let kept = line.trim_end().chars().take(LINE_CHARS).collect::<String>();
        if log.first_error.len() < ERROR_LINES && (!log.first_error.is_empty() || is_error(&line)) {
            log.first_error.push(kept.clone());
        }
        if log.tail.len() == TAIL_LINES {
            log.tail.pop_front();
        }
        log.tail.push_back(kept);
    }
}

pub(super) fn dependencies<H: Host>(runner: &mut Runner<'_, H>) -> Result<Value> {
    runner.step("deps", |r| {
        let bin = r.host.airship_bin().display().to_string();
        let dir = string(&r.spec["cwd"]);
        let argv = [&bin, "_rehydrate", &dir, "--json"].map(String::from);
        let limit = gates::rehydrate_limit(&r.spec);
        let output = r.host.rehydrate(&argv, cwd(&r.spec), limit)?;
        Ok(json!({"output":checked(&argv, output, true)?.stdout}))
    })
}

pub(super) fn script_changed<H: Host>(runner: &mut Runner<'_, H>) -> Result<Value> {
    if !truth(&runner.spec["ref"]) || truth(&runner.spec["settings"]["gate.command"]) {
        return Ok(Value::Null);
    }
    runner.step("gate_script", |r| {
        Ok(match gates::script_changed(r.host, &r.spec) {
            Ok(changed) => json!(changed),
            Err(message) => {
                r.host.warning(&format!(
                    "Could not tell whether the ref changes .airship/gate: {message}"
                ));
                Value::Null
            }
        })
    })
}

pub(super) fn execute<H: Host>(
    runner: &mut Runner<'_, H>,
    command: &[String],
) -> Result<(Option<i32>, Log)> {
    let path = runner.dir.join("gate.log");
    let limit = Duration::from_secs(gates::timeout_minutes(&runner.spec) * 60);
    let toolchain = pinned_toolchain(runner);
    let command = match &toolchain {
        Some(directory) => [
            "sh",
            "-c",
            "PATH=\"$1:$PATH\"; export PATH; shift; exec \"$@\"",
            "airship-gate",
            directory,
        ]
        .map(String::from)
        .into_iter()
        .chain(command.iter().cloned())
        .collect(),
        None => command.to_vec(),
    };
    let code = runner.host.gate(&command, cwd(&runner.spec), &path, limit);
    let log = code.and_then(|code| {
        let file = fs::File::open(&path).map_err(|e| e.to_string())?;
        let mut log = scan(file)?;
        log.pinned = toolchain.is_some();
        Ok((code, log))
    });
    let _ = fs::remove_file(&path);
    log
}

fn version(value: &str) -> Option<Vec<u32>> {
    value
        .split('-')
        .next()?
        .split('.')
        .map(|part| part.parse().ok())
        .collect()
}

fn channel(spec: &Value) -> Option<String> {
    let root = Path::new(text(spec, "cwd", ""));
    let pinned = fs::read_to_string(root.join("rust-toolchain.toml")).ok()?;
    pinned
        .lines()
        .find_map(|line| line.trim().strip_prefix("channel"))?
        .split(['"', '\''])
        .nth(1)
        .map(String::from)
}

fn pinned_toolchain<H: Host>(runner: &mut Runner<'_, H>) -> Option<String> {
    let selector = format!("--toolchain={}", channel(&runner.spec)?);
    let mut stdout = |argv: &[&str]| {
        let output = runner.execute(argv, false).ok()?;
        (output.code == 0).then(|| output.stdout.trim().to_owned())
    };
    let cargo = stdout(&[
        "env",
        "RUSTUP_AUTO_INSTALL=0",
        "rustup",
        "which",
        &selector,
        "cargo",
    ])?;
    let directory = Path::new(&cargo)
        .parent()
        .filter(|path| path.is_absolute())?
        .to_str()?;
    ["cargo", "rustc"]
        .into_iter()
        .any(|tool| {
            let named = stdout(&[&format!("{directory}/{tool}"), "--version"]);
            named.is_some() && named != stdout(&[tool, "--version"])
        })
        .then(|| directory.to_owned())
}

fn toolchain_problem<H: Host>(runner: &mut Runner<'_, H>, log: &Log) -> Option<String> {
    if !log.compiler_refused {
        return None;
    }
    let channel = channel(&runner.spec)?;
    let needed = version(&channel)?;
    let (subject, found) = if log.pinned {
        ("the gate command chose", log.refused_version.clone()?)
    } else {
        let probe = runner.execute(&["rustc", "--version"], false).ok()?;
        let found = probe.stdout.split_whitespace().nth(1)?;
        ("this host has", found.to_owned())
    };
    (version(&found)? < needed).then(|| {
        format!(
            "{subject} rustc {found}, rust-toolchain.toml needs {channel}; infrastructure failure, not a code failure"
        )
    })
}

pub(super) fn run<H: Host>(runner: &mut Runner<'_, H>, command: &[String]) -> Result<Value> {
    let (code, log) = execute(runner, command)?;
    let first_error = log.first_error.first().map(|line| line.trim().to_owned());
    let (failure, outcome, detail) = match code {
        Some(0) => (None, "gate passed".to_owned(), None),
        None => (
            Some("timeout"),
            format!(
                "gate timed out after {} min (gate.timeout_minutes)",
                gates::timeout_minutes(&runner.spec)
            ),
            first_error,
        ),
        Some(code) => match toolchain_problem(runner, &log) {
            Some(problem) => (
                Some("toolchain"),
                "toolchain too old".to_owned(),
                Some(problem),
            ),
            None if log.disk_low => (
                Some("disk"),
                "disk space too low".to_owned(),
                Some(
                    "this host ran low on disk space; infrastructure failure, not a code failure"
                        .to_owned(),
                ),
            ),
            None => (
                Some("command"),
                "gate failed".to_owned(),
                first_error.or_else(|| Some(format!("exit code {code}"))),
            ),
        },
    };
    let infrastructure = matches!(failure, Some("timeout" | "toolchain" | "disk"));
    let first_error = if failure.is_some() {
        log.first_error
    } else {
        vec![]
    };
    Ok(
        json!({"exit":code,"failure":failure,"infrastructure":infrastructure,"outcome":outcome,"detail":detail,"first_error":first_error,"tail":log.tail}),
    )
}

pub(super) fn restore(mut result: Value) -> Result<Value> {
    if result.get("failure").is_some() {
        return Ok(result);
    }
    let failed = result["exit"] != 0;
    let first_error = if failed {
        let tail = rows(&result["tail"]).iter().map(string).collect::<Vec<_>>();
        scan(tail.join("\n").as_bytes())?.first_error
    } else {
        vec![]
    };
    result["failure"] = json!(failed.then_some("command"));
    result["infrastructure"] = json!(false);
    result["outcome"] = json!(if failed { "gate failed" } else { "gate passed" });
    result["detail"] = json!(first_error.first().map(|line| line.trim()));
    result["first_error"] = json!(first_error);
    Ok(result)
}

pub(super) fn report(
    spec: &Value,
    command: &[String],
    result: &Value,
    bisect: &Value,
    head: &Value,
    script_changed: &Value,
) -> Value {
    let failed = result["exit"] != 0;
    let reference = text(spec, "ref", "");
    let mut outcome = string(&result["outcome"]);
    if !reference.is_empty() {
        let head = string(head);
        outcome.push_str(&format!(
            " for {reference} at {}",
            head.get(..10).unwrap_or(&head)
        ));
    }
    let mut chips = vec![json!({"text":outcome,"tone":if failed {"bad"} else {"ok"}})];
    let mut summary = outcome;
    if *script_changed == true {
        summary.push_str("; the ref changes .airship/gate");
        chips.push(json!({"text":"gate script changed","tone":"warn"}));
    }
    if let Some(detail) = result["detail"].as_str() {
        summary.push_str(&format!(": {detail}"));
    }
    let summary = summary.chars().take(SUMMARY_CHARS).collect::<String>();
    let (first_bad, bisect) = if *bisect == BISECT_TIMED_OUT {
        (&Value::Null, bisect)
    } else {
        (bisect, &Value::Null)
    };
    json!({"status":if failed {"failed"} else {"done"},"summary":summary,"chips":chips,"data":{"command":command,"failure":result["failure"],"infrastructure":result["infrastructure"],"first_error":result["first_error"],"tail":result["tail"],"first_bad_pr":first_bad,"bisect":bisect,"ref":reference,"base":string(&spec["base"]),"head":head,"gate_script_changed":script_changed}})
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        gates: VecDeque<(Option<i32>, String)>,
        rustc: (i32, &'static str),
        limits: Vec<Duration>,
        rehydrations: Vec<Duration>,
    }

    impl Host for Fixture {
        fn run(&mut self, argv: &[String], _: Option<&Path>) -> Result<Output> {
            let (code, stdout) = match argv[0].as_str() {
                "rustc" => self.rustc,
                "git" => (0, "fixture"),
                "/fixture/airship" => (0, ""),
                other => return Err(format!("unexpected command: {other}")),
            };
            Ok(Output {
                code,
                stdout: stdout.into(),
                stderr: String::new(),
            })
        }
        fn rehydrate(
            &mut self,
            argv: &[String],
            cwd: Option<&Path>,
            limit: Duration,
        ) -> Result<Output> {
            self.rehydrations.push(limit);
            self.run(argv, cwd)
        }
        fn gate(
            &mut self,
            _: &[String],
            _: Option<&Path>,
            log: &Path,
            limit: Duration,
        ) -> Result<Option<i32>> {
            self.limits.push(limit);
            let (code, output) = self.gates.pop_front().ok_or("unexpected gate run")?;
            fs::write(log, output).map_err(|e| e.to_string())?;
            Ok(code)
        }
        fn airship_bin(&self) -> &Path {
            Path::new("/fixture/airship")
        }
        fn framework_dir(&self) -> &Path {
            Path::new("/fixture/default")
        }
        fn warning(&mut self, _: &str) {}
    }

    struct Directory(PathBuf);
    impl Directory {
        fn new(name: &str) -> Result<Self> {
            let path = std::env::temp_dir().join(format!("as-gate-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).map_err(|e| e.to_string())?;
            for (file, text) in [
                ("Makefile", "check:\n\ttrue\n"),
                ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.99.1\"\n"),
            ] {
                fs::write(path.join(file), text).map_err(|e| e.to_string())?;
            }
            Ok(Self(path))
        }
        fn gate(&self, host: &mut Fixture, resume: bool, settings: Value) -> Result<Value> {
            super::super::run(
                "gate",
                json!({"unit":"gate","unit_id":"u-gate","launch_id":"one","resume":resume,"base":"main","cwd":self.0,"settings":settings}),
                &self.0,
                host,
            )
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn host(gates: Vec<(Option<i32>, String)>, rustc: (i32, &'static str)) -> Fixture {
        Fixture {
            gates: gates.into(),
            rustc,
            limits: vec![],
            rehydrations: vec![],
        }
    }

    #[test]
    fn resume_excludes_active_runners_and_releases_retained_descriptors() -> Result<()> {
        let directory = Directory::new("runner-lock")?;
        let mut host = host(
            vec![(Some(0), String::new())],
            (0, "rustc 1.99.1 (fixture)"),
        );
        let result = directory.0.join("result.json");
        fs::create_dir(&result).map_err(|e| e.to_string())?;
        assert!(directory.gate(&mut host, false, json!({})).is_err());
        assert_eq!(host.limits.len(), 1);
        fs::remove_dir(&result).map_err(|e| e.to_string())?;

        let active = lock_runner(&directory.0)?;
        let _retained = active.0.try_clone().map_err(|e| e.to_string())?;
        assert!(directory.gate(&mut host, true, json!({})).is_err());
        assert!(!result.exists());
        drop(active);

        let resumed = directory.gate(&mut host, true, json!({}))?;
        assert_eq!(resumed["status"], "done");
        assert_eq!(directory.gate(&mut host, true, json!({}))?, resumed);
        assert_eq!(host.limits.len(), 1);
        Ok(())
    }

    #[test]
    fn failure_names_the_first_error_when_the_tail_is_only_compile_lines() -> Result<()> {
        let directory = Directory::new("error")?;
        let compiling = "   Compiling fixture v1.0.0\n".repeat(100);
        let output =
            format!("{compiling}error[E0308]: mismatched types\n  --> src/lib.rs:4:5\n{compiling}");
        let mut host = host(vec![(Some(2), output)], (0, "rustc 1.99.1 (fixture)"));
        let result = directory.gate(&mut host, false, json!({}))?;
        assert_eq!(
            result["summary"],
            "gate failed: error[E0308]: mismatched types"
        );
        assert_eq!(result["data"]["failure"], "command");
        assert_eq!(result["data"]["infrastructure"], false);
        assert_eq!(result["data"]["first_error"][1], "  --> src/lib.rs:4:5");
        assert_eq!(rows(&result["data"]["tail"]).len(), TAIL_LINES);
        assert!(!directory.0.join("gate.log").exists());
        Ok(())
    }

    #[test]
    fn timeout_is_named_and_runs_again_on_resume() -> Result<()> {
        let directory = Directory::new("timeout")?;
        let mut host = host(
            vec![
                (None, "   Compiling fixture v1.0.0\n".into()),
                (Some(0), "test result: ok\n".into()),
            ],
            (0, "rustc 1.99.1 (fixture)"),
        );
        let result = directory.gate(&mut host, false, json!({"gate.timeout_minutes":7}))?;
        assert_eq!(result["status"], "failed");
        assert_eq!(
            result["summary"],
            "gate timed out after 7 min (gate.timeout_minutes)"
        );
        assert_eq!(result["data"]["failure"], "timeout");
        assert_eq!(result["data"]["infrastructure"], true);
        let result = directory.gate(&mut host, true, json!({}))?;
        assert_eq!(result["status"], "done");
        assert_eq!(host.limits, [420, 3600].map(Duration::from_secs));
        Ok(())
    }

    #[test]
    fn dependencies_get_the_gate_timeout_and_never_less_than_the_shared_bound() -> Result<()> {
        for (settings, limit) in [
            (json!({"gate.timeout_minutes":7}), gates::REHYDRATE_LIMIT),
            (
                json!({"gate.timeout_minutes":90}),
                Duration::from_secs(5400),
            ),
        ] {
            let directory = Directory::new("rehydrate")?;
            let mut host = host(
                vec![(Some(0), String::new())],
                (0, "rustc 1.99.1 (fixture)"),
            );
            directory.gate(&mut host, false, settings)?;
            assert_eq!(host.rehydrations, [limit]);
        }
        Ok(())
    }

    #[test]
    fn only_a_compiler_version_error_blames_the_toolchain() -> Result<()> {
        let refused =
            "error: rustc 1.98.1 is not supported\n  fixture@1.0.0 requires rustc 1.99.1\n";
        for settings in [json!({}), json!({"gate.command":"./gate"})] {
            for (output, failure, summary) in [
                (
                    "test unit::works ... FAILED\n",
                    "command",
                    "gate failed: test unit::works ... FAILED",
                ),
                (
                    refused,
                    "toolchain",
                    "toolchain too old: this host has rustc 1.98.1, rust-toolchain.toml needs 1.99.1; infrastructure failure, not a code failure",
                ),
            ] {
                let directory = Directory::new("toolchain")?;
                let mut host = host(
                    vec![(Some(2), output.into())],
                    (0, "rustc 1.98.1 (fixture)"),
                );
                let result = directory.gate(&mut host, false, settings.clone())?;
                assert_eq!(result["status"], "failed");
                assert_eq!(result["summary"], summary);
                assert_eq!(result["data"]["failure"], failure);
                assert_eq!(result["data"]["infrastructure"], failure == "toolchain");
            }
        }
        Ok(())
    }

    #[test]
    fn a_full_disk_is_named_instead_of_the_first_failed_test() -> Result<()> {
        for message in [
            "Error: no_capacity: free disk below minimum",
            "error: failed to write fixture: No space left on device (os error 28)",
        ] {
            let output = format!("test unit::works ... FAILED\n{message}\n");
            for (code, status, failure, summary) in [
                (
                    2,
                    "failed",
                    json!("disk"),
                    "disk space too low: this host ran low on disk space; infrastructure failure, not a code failure",
                ),
                (0, "done", Value::Null, "gate passed"),
            ] {
                let directory = Directory::new("disk")?;
                let mut host = host(
                    vec![(Some(code), output.clone())],
                    (0, "rustc 1.99.1 (fixture)"),
                );
                let result = directory.gate(&mut host, false, json!({}))?;
                assert_eq!(result["status"], status);
                assert_eq!(result["summary"], summary);
                assert_eq!(result["data"]["failure"], failure);
                assert_eq!(result["data"]["infrastructure"], failure == "disk");
            }
        }
        Ok(())
    }

    #[test]
    fn checkpoints_without_a_failure_keep_their_outcome() -> Result<()> {
        for (exit, line, status, summary) in [
            (2, "error: broken", "failed", "gate failed: error: broken"),
            (3, "stopped", "failed", "gate failed"),
            (0, "error: expected", "done", "gate passed"),
        ] {
            let directory = Directory::new("checkpoint")?;
            let state = json!({"unit_id":"u-gate","steps":{"run":{"exit":exit,"tail":[line]}}});
            save(&directory.0.join("runner.json"), &state)?;
            let mut host = host(vec![], (0, "rustc 1.99.1 (fixture)"));
            let result = directory.gate(&mut host, true, json!({}))?;
            assert_eq!(result["status"], status);
            assert_eq!(result["summary"], summary);
            assert!(host.limits.is_empty());
        }
        Ok(())
    }

    #[test]
    fn bisect_timeout_is_recorded_and_the_ref_is_named() -> Result<()> {
        let directory = Directory::new("bisect")?;
        let mut host = host(
            vec![(Some(2), "error: broken\n".into()), (None, String::new())],
            (0, "rustc 1.99.1 (fixture)"),
        );
        let spec = json!({"unit":"gate","unit_id":"u-gate","launch_id":"one","base":"main","ref":"topic","cwd":directory.0,"flags":{"prs":"1,2"},"settings":{}});
        let result = super::super::run("gate", spec, &directory.0, &mut host)?;
        assert_eq!(
            result["summary"],
            "gate failed for topic at fixture: error: broken"
        );
        assert_eq!(
            result["chips"][0]["text"],
            "gate failed for topic at fixture"
        );
        assert_eq!(result["data"]["bisect"], BISECT_TIMED_OUT);
        assert!(result["data"]["first_bad_pr"].is_null());
        Ok(())
    }

    #[test]
    fn versions_compare_by_number_and_ignore_named_channels() {
        assert!(version("1.99.1") < version("1.100"));
        assert!(version("1.99.1") >= version("1.99"));
        assert_eq!(version("1.98.0-nightly"), version("1.98.0"));
        assert_eq!(version("stable"), None);
    }
}
