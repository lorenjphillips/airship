#[cfg(target_os = "linux")]
#[path = "tmux_boundary.rs"]
mod boundary;

use std::{
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn require(condition: bool, message: &str) -> io::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}

fn binary(prefix: &str) -> io::Result<PathBuf> {
    let directory = std::env::current_exe()?
        .parent()
        .ok_or_else(|| io::Error::other("missing target directory"))?
        .join("deps");
    newest_binary(&directory, prefix)
}

fn newest_binary(directory: &Path, prefix: &str) -> io::Result<PathBuf> {
    let mut candidates = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(prefix) && !name.contains('.'))
            && path.is_file()
            && path.metadata()?.permissions().mode() & 0o111 != 0
        {
            candidates.push((path.metadata()?.modified()?, path));
        }
    }
    candidates.sort();
    candidates
        .pop()
        .map(|(_, path)| path)
        .ok_or_else(|| io::Error::other(format!("build hook test executable matching {prefix}")))
}

pub(crate) fn run_suite() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    boundary::verify_boundary()?;
    require(
        std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1"),
        "hook suite requires service guard",
    )?;
    for tool in ["/bin/sh", "/bin/sleep", "/bin/cat", "/usr/bin/mkfifo"] {
        require(
            Path::new(tool).is_file(),
            &format!("PENDING: hook suite requires pinned image tool {tool}"),
        )?;
    }
    #[cfg(target_os = "linux")]
    require(
        Path::new("/opt/offline/usr/bin/kill").is_file(),
        "PENDING: hook suite requires offline tool /opt/offline/usr/bin/kill",
    )?;
    #[cfg(target_os = "macos")]
    require(
        Path::new("/bin/kill").is_file(),
        "PENDING: hook suite requires /bin/kill",
    )?;
    let mut token = [0u8; 16];
    use std::io::Read;
    fs::File::open("/dev/urandom")?.read_exact(&mut token)?;
    let root = std::env::temp_dir().join(format!("as-hooks-{:032x}", u128::from_le_bytes(token)));
    fs::create_dir(&root)?;
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
    let root = root.canonicalize()?;
    let identity = fs::File::open(&root)?;
    use std::os::unix::fs::MetadataExt;
    let metadata = identity.metadata()?;
    for (prefix, case, marker, receipt) in [
        (
            "airship_engine-",
            "framework::tests::hook_dispatch_contained",
            "AIRSHIP_FRAMEWORK_HOOK_FIXTURE",
            "hooks-passed",
        ),
        (
            "builtins-",
            "native_failure_boundaries_contained",
            "AIRSHIP_BUILTIN_BOUNDARY_FIXTURE",
            "builtins-passed",
        ),
    ] {
        let program = binary(prefix)?;
        let fixture = root.join(receipt);
        fs::create_dir(&fixture)?;
        for relative in ["home/.airship", "run", "tmp"] {
            fs::create_dir_all(fixture.join(relative))?;
        }
        let stdout = fixture.join("stdout.log");
        let stderr = fixture.join("stderr.log");
        let mut command = Command::new(program);
        command
            .args(["--exact", case, "--nocapture"])
            .env_clear()
            .env("AIRSHIP_TEST_NO_SERVICES", "1")
            .env("HOME", fixture.join("home"))
            .env("AIRSHIP_HOME", fixture.join("home/.airship"))
            .env("TMPDIR", fixture.join("tmp"))
            .env("AIRSHIP_TMUX_SOCKET", fixture.join("run/tmux.sock"))
            .env("AIRSHIP_SERVICE_SOCKET", fixture.join("run/service.sock"))
            .env("XDG_RUNTIME_DIR", fixture.join("run"))
            .env("PATH", "/usr/bin:/bin")
            .env("RUST_TEST_THREADS", "2")
            .current_dir(&fixture)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout)?)
            .stderr(fs::File::create(&stderr)?);
        #[cfg(target_os = "linux")]
        command
            .arg("--ignored")
            .env(marker, &fixture)
            .env("PATH", "/opt/offline/usr/bin:/usr/bin:/bin")
            .env("LD_LIBRARY_PATH", "/opt/offline/usr/lib/aarch64-linux-gnu");
        #[cfg(target_os = "macos")]
        let _ = marker;
        let started = Instant::now();
        #[cfg(target_os = "linux")]
        let status = boundary::OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(90))?;
        #[cfg(target_os = "macos")]
        let status = {
            use airship_engine::host::process::{NativeProcessInspector, ProcessInspector};
            let mut child = command.spawn()?;
            let birth = NativeProcessInspector
                .inspect(child.id())
                .ok()
                .map(|snapshot| snapshot.identity);
            loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if started.elapsed() >= Duration::from_secs(90) {
                    require(
                        Some(NativeProcessInspector.inspect(child.id())?.identity) == birth,
                        "hook test child identity changed; signal refused",
                    )?;
                    child.kill()?;
                    child.wait()?;
                    return Err(io::Error::other(format!(
                        "hook suite timeout; evidence {}",
                        root.display()
                    )));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let output = fs::read_to_string(stdout)?;
        print!("{output}");
        eprint!("{}", fs::read_to_string(stderr)?);
        require(
            status.success() && output.contains("1 passed; 0 failed"),
            &format!("hook suite failed; evidence {}", root.display()),
        )?;
        #[cfg(target_os = "linux")]
        require(fixture.join(receipt).is_file(), "hook case receipt missing")?;
        println!("{case} PASS {:.3}s", started.elapsed().as_secs_f64());
    }
    let current = root.symlink_metadata()?;
    require(
        current.is_dir()
            && !current.file_type().is_symlink()
            && root.canonicalize()? == root
            && (current.dev(), current.ino()) == (metadata.dev(), metadata.ino()),
        "hook fixture root identity changed",
    )?;
    fs::remove_dir_all(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn hook_binary_uses_newest_executable_among_retained_builds() -> io::Result<()> {
        let token = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("as-hook-binaries-{}-{token}", std::process::id()));
        fs::create_dir(&directory)?;
        let result = (|| {
            require(
                newest_binary(&directory, "engine-").is_err(),
                "missing executable accepted",
            )?;
            for (name, seconds, executable) in [
                ("engine-old", 1, true),
                ("engine-current", 2, true),
                ("engine-current.d", 3, true),
                ("engine-object", 4, false),
                ("other-current", 5, true),
            ] {
                let path = directory.join(name);
                let file = fs::File::create(&path)?;
                file.set_times(
                    fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(seconds)),
                )?;
                fs::set_permissions(
                    &path,
                    fs::Permissions::from_mode(if executable { 0o700 } else { 0o600 }),
                )?;
            }
            assert_eq!(
                newest_binary(&directory, "engine-")?,
                directory.join("engine-current")
            );
            Ok(())
        })();
        fs::remove_dir_all(&directory)?;
        result
    }
}
