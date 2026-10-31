mod service;

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use xtask::safety::{Fixture, Measured};

const CASES: &[&[&str]] = &[
    &["version", "--json"],
    &["--version"],
    &["help", "--json"],
    &["help", "start", "--json"],
    &["commands", "--json"],
    &["schema", "--json"],
];

struct Options {
    case: String,
    seconds: Option<u64>,
    binary: Option<PathBuf>,
    samples: usize,
    warmup: usize,
    json: Option<PathBuf>,
}

fn options(args: &[String]) -> io::Result<Options> {
    let mut result = Options {
        case: String::new(),
        seconds: None,
        binary: None,
        samples: 100,
        warmup: 10,
        json: None,
    };
    let mut profile = None;
    let mut case = None;
    let mut seconds = None;
    let mut seen = std::collections::BTreeSet::new();
    let normalized = if args.first().is_some_and(|arg| !arg.starts_with('-')) {
        let mut normalized = vec![
            "--profile".into(),
            "gate0".into(),
            "--case".into(),
            args[0].clone(),
        ];
        normalized.extend_from_slice(&args[1..]);
        normalized
    } else {
        args.to_vec()
    };
    let mut args = normalized.iter();
    while let Some(flag) = args.next() {
        if !seen.insert(flag.as_str()) {
            return Err(io::Error::other(format!(
                "duplicate benchmark option: {flag}"
            )));
        }
        if flag == "--reference" {
            return Err(io::Error::other(
                "reference benchmarks were retired; use --binary with a native baseline",
            ));
        }
        if !matches!(
            flag.as_str(),
            "--profile" | "--case" | "--binary" | "--samples" | "--warmup" | "--json" | "--seconds"
        ) {
            return Err(io::Error::other(format!(
                "unknown benchmark option: {flag}"
            )));
        }
        let value = args
            .next()
            .ok_or_else(|| io::Error::other(format!("missing value for {flag}")))?;
        match flag.as_str() {
            "--profile" => profile = Some(value.as_str()),
            "--case" => case = Some(value.as_str()),
            "--binary" => result.binary = Some(value.into()),
            "--samples" => result.samples = value.parse().map_err(io::Error::other)?,
            "--warmup" => result.warmup = value.parse().map_err(io::Error::other)?,
            "--json" => result.json = Some(value.into()),
            "--seconds" => seconds = Some(value),
            _ => return Err(io::Error::other("invalid benchmark option")),
        }
    }
    if profile != Some("gate0") {
        return Err(io::Error::other("bench requires --profile gate0"));
    }
    result.case = match case {
        Some(
            "offline" | "status-100" | "observation" | "remote" | "move-recovery" | "idle"
            | "idle-one" | "slow-subscriber",
        ) => case.unwrap_or_default().into(),
        Some("soak") => return Err(io::Error::other("soak is deferred")),
        _ => return Err(io::Error::other("bench requires a recognized --case")),
    };
    result.seconds = seconds
        .map(|value| value.parse::<u64>().map_err(io::Error::other))
        .transpose()?;
    if let Some(seconds) = result.seconds {
        let maximum = match result.case.as_str() {
            "idle" | "idle-one" => 600,
            "slow-subscriber" => 90,
            _ => 0,
        };
        if seconds == 0 || seconds > maximum {
            return Err(io::Error::other(
                "--seconds is supported for idle (1..600) and slow-subscriber (1..90)",
            ));
        }
    }
    if result.samples == 0 || result.samples > 10_000 || result.warmup > 10_000 {
        return Err(io::Error::other(
            "samples must be 1..10000; warmup must be 0..10000",
        ));
    }
    Ok(result)
}

fn quote(value: &str) -> String {
    let mut result = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => result.push_str("\\\""),
            '\\' => result.push_str("\\\\"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            ch if ch < ' ' => result.push_str(&format!("\\u{:04x}", u32::from(ch))),
            ch => result.push(ch),
        }
    }
    result.push('"');
    result
}

fn executable(name: &OsStr) -> io::Result<PathBuf> {
    let path = Path::new(name);
    if path.components().count() > 1 {
        return path.canonicalize();
    }
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|directory| directory.join(path))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| io::Error::other(format!("executable unavailable: {}", path.display())))?
        .canonicalize()
}

fn candidate(root: &Path) -> io::Result<PathBuf> {
    let mut child = Command::new("cargo")
        .args(["build", "--release", "--locked", "--package", "airship"])
        .current_dir(root)
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .spawn()?;
    if !child.wait()?.success() {
        return Err(io::Error::other("release candidate build failed"));
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    root.join(target).join("release/airship").canonicalize()
}

fn percentile(values: &mut [f64], q: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    let index = (values.len() - 1) as f64 * q;
    let low = index.floor() as usize;
    let high = index.ceil() as usize;
    values[low] + (values[high] - values[low]) * index.fract()
}

fn summary(samples: &[Measured], metric: impl Fn(&Measured) -> f64) -> String {
    let mut values = samples.iter().map(metric).collect::<Vec<_>>();
    format!(
        "{{\"p50\":{},\"p95\":{},\"p99\":{}}}",
        percentile(&mut values, 0.50),
        percentile(&mut values, 0.95),
        percentile(&mut values, 0.99)
    )
}

fn raw(samples: &[Measured]) -> String {
    samples.iter().map(|s| format!(
        "{{\"wall_ns\":{},\"user_cpu_ns\":{},\"system_cpu_ns\":{},\"cpu_ns\":{},\"max_rss_bytes\":{},\"shim_direct_children\":{},\"target_descendants\":null,\"fds_at_exit\":null,\"exit_code\":{},\"stdout_bytes\":{},\"stderr_bytes\":{}}}",
        s.wall.as_nanos(), s.user_cpu.as_nanos(), s.system_cpu.as_nanos(),
        (s.user_cpu + s.system_cpu).as_nanos(), s.max_rss_bytes,
        s.direct_children, s.status.code().map_or(String::from("null"), |v| v.to_string()),
        s.stdout.len(), s.stderr.len()
    )).collect::<Vec<_>>().join(",")
}

fn sample(
    fixture: &Fixture,
    program: &Path,
    argv: &[OsString],
    deadline: Instant,
) -> io::Result<Measured> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "offline benchmark 300 s group deadline exceeded",
        ));
    }
    let result = fixture.run_measured(
        program.as_os_str(),
        argv,
        remaining.min(Duration::from_secs(2)),
    )?;
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "offline benchmark 300 s group deadline exceeded",
        ));
    }
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "offline invocation failed: {:?}: {}; stdout: {}; stderr: {}",
            argv,
            result.status,
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        )));
    }
    Ok(result)
}

pub fn run(args: &[String]) -> io::Result<()> {
    if args.first().is_some_and(|arg| arg == "--environment") {
        return service::environment();
    }
    if args.first().is_some_and(|arg| arg == "--worker") {
        return service::worker(&args[1..]);
    }
    let options = options(args)?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| io::Error::other("workspace root unavailable"))?;
    let program = match options.binary {
        Some(ref path) => executable(path.as_os_str())?,
        None => candidate(root)?,
    };
    if options.case != "offline" {
        return service::run(&options, &program, root);
    }
    let commit = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .output()?;
    if !commit.status.success() {
        return Err(io::Error::other("cannot identify measured source commit"));
    }
    let status = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=normal"])
        .current_dir(root)
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .output()?;
    if !status.status.success() {
        return Err(io::Error::other("cannot identify measured worktree state"));
    }
    let binary_origin = if options.binary.is_some() {
        "provided-build-profile-unverified"
    } else {
        "cargo-release"
    };
    let fixture = Fixture::new(std::slice::from_ref(&program))?;
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut cases = Vec::new();
    for case in CASES {
        eprintln!("bench offline: {}", case.join(" "));
        let mut argv = Vec::<OsString>::new();
        argv.extend(case.iter().map(OsString::from));
        for _ in 0..3 {
            sample(&fixture, &program, &argv, deadline)?;
        }
        let warmups = (0..options.warmup)
            .map(|_| sample(&fixture, &program, &argv, deadline))
            .collect::<io::Result<Vec<_>>>()?;
        let samples = (0..options.samples)
            .map(|_| sample(&fixture, &program, &argv, deadline))
            .collect::<io::Result<Vec<_>>>()?;
        let wall = summary(&samples, |s| s.wall.as_secs_f64() * 1000.0);
        eprintln!("  wall_ms: {wall}");
        cases.push(format!(
            "{{\"argv\":[{}],\"preheats\":3,\"warmups\":[{}],\"samples\":[{}],\"summary\":{{\"wall_ms\":{},\"user_cpu_ms\":{},\"system_cpu_ms\":{},\"cpu_ms\":{},\"max_rss_bytes\":{},\"shim_direct_children\":{},\"target_descendants\":null,\"fds_at_exit\":null}}}}",
            case.iter().map(|s| quote(s)).collect::<Vec<_>>().join(","), raw(&warmups), raw(&samples), wall,
            summary(&samples, |s| s.user_cpu.as_secs_f64() * 1000.0),
            summary(&samples, |s| s.system_cpu.as_secs_f64() * 1000.0),
            summary(&samples, |s| (s.user_cpu + s.system_cpu).as_secs_f64() * 1000.0),
            summary(&samples, |s| s.max_rss_bytes as f64),
            summary(&samples, |s| s.direct_children as f64)
        ));
    }
    let report = format!(
        "{{\"profile\":\"gate0\",\"case\":\"offline\",\"reference\":{},\"source_commit\":{},\"workspace_dirty\":{},\"frozen_procedure\":{},\"binary_origin\":{},\"binary\":{},\"platform\":{},\"arch\":{},\"samples\":{},\"warmup\":{},\"preheats\":3,\"method\":{{\"wall\":\"fresh contained shim; monotonic Instant immediately before target spawn through reap; includes identity check and 50 us polling, excludes shim/sandbox startup and receipt IO\",\"resources\":\"fresh shim getrusage(RUSAGE_CHILDREN) after target reap; user+system CPU, max RSS in Darwin bytes; Linux benchmarking pending\",\"processes\":\"one direct target spawn per shim; target descendant count unavailable; shim and sandbox excluded from target footprint\",\"fds\":\"unavailable at exit\",\"percentiles\":\"linear interpolation at (n-1)*q\",\"cache\":\"warm filesystem cache; three preheats immediately before warmups; no cache purge\",\"fixture\":\"empty disposable HOME/AIRSHIP_HOME, fixture-only PATH and sockets, inherited containment, closed stdin, AIRSHIP_TEST_NO_SERVICES=1\"}},\"cases\":[{}]}}\n",
        false,
        quote(String::from_utf8_lossy(&commit.stdout).trim()),
        !status.stdout.is_empty(),
        options.samples == 100 && options.warmup == 10,
        quote(binary_origin),
        quote(&program.to_string_lossy()),
        quote(std::env::consts::OS),
        quote(std::env::consts::ARCH),
        options.samples,
        options.warmup,
        cases.join(",")
    );
    if let Some(path) = options.json {
        fs::write(path, report)?;
    } else {
        print!("{report}");
    }
    fixture.cleanup()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| (*s).into()).collect()
    }

    #[test]
    fn profile_and_options_are_strict() {
        assert!(options(&args(&["--profile", "gate0", "--case", "offline"])).is_ok());
        for values in [
            vec!["--profile", "gate0", "--case", "offline", "--samples", "0"],
            vec!["--profile", "gate0", "--case", "offline", "--samples", "-1"],
            vec![
                "--profile",
                "gate0",
                "--case",
                "offline",
                "--reference",
                "--reference",
            ],
            vec!["--profile", "other", "--case", "offline"],
            vec![
                "--profile",
                "gate0",
                "--case",
                "offline",
                "--unknown",
                "value",
            ],
        ] {
            assert!(options(&args(&values)).is_err());
        }
    }

    #[test]
    fn service_profiles_accept_disposable_cases_and_defer_soak() {
        for case in [
            "status-100",
            "observation",
            "remote",
            "idle",
            "slow-subscriber",
        ] {
            assert!(options(&args(&["--profile", "gate0", "--case", case])).is_ok());
            assert_eq!(
                options(&args(&[case])).map(|options| options.case).ok(),
                Some(case.into())
            );
        }
        assert!(options(&args(&["soak"])).is_err_and(|e| e.to_string().contains("deferred")));
        assert!(options(&args(&["idle", "--seconds", "600"])).is_ok());
        assert!(options(&args(&["idle-one", "--seconds", "30"])).is_ok());
        assert!(options(&args(&["slow-subscriber", "--seconds", "90"])).is_ok());
        for arguments in [
            vec!["idle", "--seconds", "0"],
            vec!["idle", "--seconds", "601"],
            vec!["offline", "--seconds", "1"],
            vec!["slow-subscriber", "--seconds", "91"],
        ] {
            assert!(options(&args(&arguments)).is_err());
        }
    }

    #[test]
    fn percentile_interpolates_reference_method() {
        let mut values = [100.0, 0.0, 50.0];
        assert_eq!(percentile(&mut values, 0.5), 50.0);
        assert_eq!(percentile(&mut values, 0.95), 95.0);
        assert_eq!(percentile(&mut values, 0.99), 99.0);
        assert_eq!(percentile(&mut [7.0], 0.99), 7.0);
    }

    #[test]
    fn json_strings_escape_control_characters() {
        assert_eq!(quote("a\"\\\n\t\r\0"), "\"a\\\"\\\\\\n\\t\\r\\u0000\"");
    }
}
