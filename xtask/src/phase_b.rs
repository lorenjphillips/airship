use ownership::OwnedChild;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use xtask::process_ownership as ownership;

#[derive(Serialize)]
struct Failure {
    test_name: String,
    file: String,
    first_error_lines: Vec<String>,
    step: String,
}
#[derive(Debug, PartialEq, Eq, Serialize)]
struct LinuxLeg {
    name: String,
    status: String,
}

fn skipped_linux_legs(output: &str) -> Vec<LinuxLeg> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("linux leg skipped: "))
        .map(|line| LinuxLeg {
            name: line.split_whitespace().next().unwrap_or_default().into(),
            status: "skipped".into(),
        })
        .collect()
}

#[derive(Serialize)]
struct Step {
    name: String,
    argv: Vec<String>,
    status: Option<i32>,
    passed: bool,
    linux_legs: Vec<LinuxLeg>,
    seconds: f64,
    stdout: String,
    stderr: String,
}
#[derive(Default, Serialize)]
struct Report {
    complete: bool,
    passed: bool,
    steps: Vec<Step>,
    failures: BTreeMap<String, Vec<Failure>>,
}

fn suites(source: &str) -> Vec<String> {
    let mut discovered: BTreeSet<String> = source
        .split('"')
        .filter(|part| {
            part.starts_with("test-")
                && part.len() > 5
                && !part.ends_with("-linux")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
        .map(str::to_owned)
        .collect();
    let mut ordered = Vec::new();
    for suite in [
        "test-safety",
        "test-tmux",
        "test-service",
        "test-units",
        "test-observations",
    ] {
        if discovered.remove(suite) {
            ordered.push(suite.to_owned());
        }
    }
    ordered.extend(discovered);
    ordered
}

fn relative(path: &str, root: &Path) -> String {
    Path::new(path).strip_prefix(root).map_or_else(
        |_| path.to_owned(),
        |path| path.to_string_lossy().into_owned(),
    )
}
fn group(file: &str) -> String {
    Path::new(file)
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .map_or_else(
            || file.to_owned(),
            |path| path.to_string_lossy().into_owned(),
        )
}
fn first_lines(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .take(12)
        .map(str::to_owned)
        .collect()
}
fn source_files(
    root: &Path,
    directory: &Path,
    index: &mut BTreeMap<String, Vec<String>>,
) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        let metadata = path.symlink_metadata()?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            source_files(root, &path, index)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let file = relative(&path.to_string_lossy(), root);
            for line in fs::read_to_string(path)?.lines() {
                if let Some(tail) = line.trim_start().strip_prefix("fn ")
                    && let Some((name, _)) = tail.split_once('(')
                {
                    index
                        .entry(name.trim().into())
                        .or_default()
                        .push(file.clone());
                }
            }
        }
    }
    Ok(())
}
fn failures(
    step: &str,
    output: &str,
    root: &Path,
    index: &BTreeMap<String, Vec<String>>,
) -> Vec<Failure> {
    let mut found = Vec::new();
    let lines: Vec<_> = output.lines().collect();
    for (position, line) in lines.iter().enumerate() {
        if let Ok(value) = serde_json::from_str::<Value>(line)
            && value["reason"] == "compiler-message"
            && (value["message"]["level"] == "error" || value["message"]["level"] == "ice")
        {
            let diagnostic = &value["message"];
            let file = diagnostic["spans"]
                .as_array()
                .and_then(|spans| spans.iter().find(|span| span["is_primary"] == true))
                .and_then(|span| span["file_name"].as_str())
                .unwrap_or("workspace");
            found.push(Failure {
                test_name: value["target"]["name"].as_str().unwrap_or(step).into(),
                file: relative(file, root),
                first_error_lines: first_lines(
                    diagnostic["rendered"]
                        .as_str()
                        .or(diagnostic["message"].as_str())
                        .unwrap_or("compiler error"),
                ),
                step: step.into(),
            });
        }
        let block = line
            .strip_prefix("---- ")
            .and_then(|line| line.strip_suffix(" stdout ----"));
        let summary = line
            .strip_prefix("test ")
            .and_then(|line| line.strip_suffix(" ... FAILED"));
        let name = block.or_else(|| {
            summary.filter(|name| {
                !lines
                    .iter()
                    .any(|line| *line == format!("---- {name} stdout ----"))
            })
        });
        if let Some(name) = name {
            let leaf = name.rsplit("::").next().unwrap_or(name);
            let candidates = index.get(leaf);
            let mut file = candidates
                .and_then(|files| (files.len() == 1).then(|| files[0].clone()))
                .unwrap_or_else(|| format!("workspace/{name}"));
            let start = if block.is_some() {
                position + 1
            } else {
                position
            };
            let end = lines[start..]
                .iter()
                .position(|line| line.starts_with("---- ") || *line == "failures:")
                .map_or(lines.len(), |offset| start + offset);
            let detail = lines[start..end].join("\n");
            if let Some(location) = detail.lines().find_map(|line| {
                line.split_once("panicked at ")
                    .map(|(_, location)| location)
            }) {
                let path = location.split(':').next().unwrap_or(location).trim();
                if path.ends_with(".rs") {
                    file = relative(path, root);
                }
            }
            found.push(Failure {
                test_name: name.into(),
                file,
                first_error_lines: first_lines(&detail),
                step: step.into(),
            });
        }
    }
    found
}
fn save(path: &Path, report: &Report) -> io::Result<()> {
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(report)?)?;
    fs::rename(temporary, path)
}

pub fn run() -> io::Result<()> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| io::Error::other("workspace root missing"))?
        .to_path_buf();
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    let target = if target.is_absolute() {
        target
    } else {
        root.join(target)
    };
    let directory = target.join("phase-b");
    fs::create_dir_all(&directory)?;
    let report_path = directory.join("report.json");
    let mut report = Report::default();
    save(&report_path, &report)?;
    let mut index = BTreeMap::new();
    for directory in ["crates", "xtask"] {
        source_files(&root, &root.join(directory), &mut index)?;
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let exe = std::env::current_exe()?;
    let mut commands = vec![
        (
            "build".to_owned(),
            cargo.clone(),
            vec![
                "build".into(),
                "--workspace".into(),
                "--all-targets".into(),
                "--message-format=json".into(),
            ],
            Duration::from_secs(3600),
        ),
        (
            "test".to_owned(),
            cargo,
            vec![
                "test".into(),
                "--workspace".into(),
                "--no-fail-fast".into(),
                "--message-format=json".into(),
            ],
            Duration::from_secs(7200),
        ),
    ];
    for suite in suites(&fs::read_to_string(root.join("xtask/src/main.rs"))?) {
        commands.push((
            suite.clone(),
            exe.clone().into_os_string(),
            vec![suite],
            Duration::from_secs(3600),
        ));
    }
    commands.push((
        "cutover-smoke".into(),
        exe.into_os_string(),
        vec!["cutover-smoke".into()],
        Duration::from_secs(300),
    ));
    for (name, program, arguments, timeout) in commands {
        println!("phase-b: {name}");
        let stdout = directory.join(format!("{name}.stdout.log"));
        let stderr = directory.join(format!("{name}.stderr.log"));
        let mut command = Command::new(&program);
        command
            .args(&arguments)
            .current_dir(&root)
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .env("CARGO_BUILD_JOBS", "2")
            .env("RUST_TEST_THREADS", "2")
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout)?)
            .stderr(fs::File::create(&stderr)?);
        let start = Instant::now();
        let result = OwnedChild::spawn(&mut command).and_then(|mut child| child.wait(timeout));
        let passed = result.as_ref().is_ok_and(|status| status.success());
        let mut output = fs::read_to_string(&stdout)?;
        output.push('\n');
        output.push_str(&fs::read_to_string(&stderr)?);
        if let Err(error) = &result {
            output.push_str(&format!("\n{error}"));
        }
        let mut rows = failures(&name, &output, &root, &index);
        if !passed && rows.is_empty() {
            rows.push(Failure {
                test_name: name.clone(),
                file: if name == "build" || name == "test" {
                    "workspace".into()
                } else {
                    format!("xtask/src/scenarios/{}", name.trim_start_matches("test-"))
                },
                first_error_lines: {
                    let errors = fs::read_to_string(&stderr)?;
                    if errors.trim().is_empty() {
                        first_lines(&output)
                    } else {
                        first_lines(&errors)
                    }
                },
                step: name.clone(),
            });
        }
        for row in rows {
            report
                .failures
                .entry(group(&row.file))
                .or_default()
                .push(row);
        }
        report.steps.push(Step {
            name,
            argv: std::iter::once(program.to_string_lossy().into_owned())
                .chain(arguments)
                .collect(),
            status: result.ok().and_then(|status| status.code()),
            passed,
            linux_legs: skipped_linux_legs(&output),
            seconds: start.elapsed().as_secs_f64(),
            stdout: relative(&stdout.to_string_lossy(), &root),
            stderr: relative(&stderr.to_string_lossy(), &root),
        });
        save(&report_path, &report)?;
    }
    report.complete = true;
    report.passed = report.steps.iter().all(|step| step.passed);
    save(&report_path, &report)?;
    println!("phase-b report: {}", report_path.display());
    if report.passed {
        Ok(())
    } else {
        Err(io::Error::other(
            "Phase B failed; see target/phase-b/report.json",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_skipped_linux_legs_separately_from_native_success() -> Result<(), serde_json::Error>
    {
        let legs = skipped_linux_legs(
            "native acceptance passed\nlinux leg skipped: hooks (set AIRSHIP_LINUX_LEGS=1 to enable)\n",
        );
        assert_eq!(
            legs,
            vec![LinuxLeg {
                name: "hooks".into(),
                status: "skipped".into()
            }]
        );
        let value = serde_json::to_value(&legs)?;
        assert_eq!(value[0]["status"], "skipped");
        assert!(skipped_linux_legs("native acceptance passed").is_empty());
        Ok(())
    }

    #[test]
    fn discovers_suites_and_deduplicates_platform_arms() {
        assert_eq!(
            suites(
                "entry.starts_with(\"test-\") Some(\"test-units\") Some(\"test-safety\") Some(\"test-units\") Some(\"test-units-linux\")"
            ),
            vec!["test-safety", "test-units"]
        );
    }
    #[test]
    fn groups_compiler_diagnostics_and_test_panics() {
        let root = Path::new("/fixture");
        let mut index = BTreeMap::new();
        index.insert(
            "fails".into(),
            vec!["crates/airship-engine/src/sample.rs".into()],
        );
        let diagnostic = serde_json::json!({"reason":"compiler-message","target":{"name":"airship"},"message":{"level":"error","message":"type mismatch","spans":[{"is_primary":true,"file_name":"crates/airship/src/cli.rs"}]}});
        let output = format!(
            "{diagnostic}\ntest sample::fails ... FAILED\n---- sample::fails stdout ----\nassertion failed: sample\n"
        );
        let rows = failures("test", &output, root, &index);
        assert_eq!(rows.len(), 2);
        assert_eq!(group(&rows[0].file), "crates/airship/src");
        assert_eq!(rows[1].file, "crates/airship-engine/src/sample.rs");
        assert_eq!(rows[1].first_error_lines, vec!["assertion failed: sample"]);
    }
    #[test]
    fn keeps_identical_test_names_from_separate_crates() {
        let output = "test tests::same ... FAILED\n---- tests::same stdout ----\nthread 'tests::same' panicked at crates/first/src/lib.rs:4:2:\nfirst failure\nfailures:\ntest tests::same ... FAILED\n---- tests::same stdout ----\nthread 'tests::same' panicked at crates/second/src/lib.rs:8:2:\nsecond failure\nfailures:\n";
        let rows = failures("test", output, Path::new("/fixture"), &BTreeMap::new());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].file, "crates/first/src/lib.rs");
        assert_eq!(rows[1].file, "crates/second/src/lib.rs");
    }
}
