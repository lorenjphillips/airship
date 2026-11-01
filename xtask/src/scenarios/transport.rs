#[cfg(target_os = "macos")]
use crate::safety::Fixture;
use std::{fs, io, os::unix::fs::PermissionsExt, time::Duration};

pub fn run_suite() -> io::Result<()> {
    let directory = std::env::current_exe()?
        .parent()
        .ok_or_else(|| io::Error::other("missing target directory"))?
        .join("deps");
    let mut binaries = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("airship_engine-"))
            && path.extension().is_none()
            && entry.metadata()?.permissions().mode() & 0o111 != 0
        {
            binaries.push((entry.metadata()?.modified()?, path.canonicalize()?));
        }
    }
    binaries.sort();
    let (_, binary) = binaries.last().ok_or_else(|| io::Error::other("build engine library tests with cargo test --locked -p airship-engine --lib --no-run before test-transport"))?;
    #[cfg(target_os = "linux")]
    {
        run_linux(binary, "transport::tests::", 9, false)?;
        service_suite("service::bridge::tests::", 2)?;
        service_suite("service::moves::reservation_tests::", 1)
    }
    #[cfg(target_os = "macos")]
    {
        let fixture = Fixture::new(std::slice::from_ref(binary))?;
        let status = fixture.run(
            binary.as_os_str(),
            &[
                "transport::tests::".into(),
                "--ignored".into(),
                "--test-threads=2".into(),
                "--nocapture".into(),
            ],
            Duration::from_secs(90),
        )?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "contained transport tests failed; evidence {}",
                fixture.root().display()
            )));
        }
        let mut output = String::new();
        for entry in fs::read_dir(fixture.root())? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with("stdout-") {
                output.push_str(&fs::read_to_string(entry.path())?);
            }
        }
        if !output.contains("test result: ok. 9 passed;") {
            return Err(io::Error::other(format!(
                "transport test count is incomplete; evidence {}",
                fixture.root().display()
            )));
        }
        fixture.cleanup()?;
        println!(
            "transport core contained acceptance passed ({})",
            std::env::consts::OS
        );
        service_suite("service::bridge::tests::", 2)?;
        service_suite("service::moves::reservation_tests::", 1)
    }
}

fn service_suite(filter: &str, count: usize) -> io::Result<()> {
    let xtask = std::env::current_exe()?.canonicalize()?;
    let debug = xtask
        .parent()
        .ok_or_else(|| io::Error::other("debug directory"))?;
    let mut tests = Vec::new();
    for entry in fs::read_dir(debug.join("deps"))? {
        let entry = entry?;
        let path = entry.path();
        if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("airship-"))
            && path.extension().is_none()
            && entry.metadata()?.permissions().mode() & 0o111 != 0
            && fs::read_to_string(path.with_extension("d"))
                .is_ok_and(|source| source.contains("crates/airship/src/lib.rs"))
        {
            tests.push((entry.metadata()?.modified()?, path.canonicalize()?));
        }
    }
    tests.sort();
    let binary = &tests
        .last()
        .ok_or_else(|| io::Error::other("build airship library tests before test-transport"))?
        .1;
    #[cfg(target_os = "linux")]
    {
        run_linux(binary, filter, count, true)
    }
    #[cfg(target_os = "macos")]
    {
        let mut fixture = Fixture::new(&[binary.clone(), debug.join("airship"), xtask.clone()])?;
        fs::copy(&xtask, fixture.root().join("bin/ssh"))?;
        fixture.allow_fixture_executable(&fixture.root().join("bin/ssh"))?;
        let measured = fixture.run_measured(
            binary.as_os_str(),
            &[
                filter.into(),
                "--ignored".into(),
                "--test-threads=1".into(),
                "--nocapture".into(),
            ],
            Duration::from_secs(90),
        )?;
        let status = measured.status;
        let output = String::from_utf8_lossy(&measured.stdout);
        if !status.success() {
            eprint!("{}", String::from_utf8_lossy(&measured.stderr));
        }
        if !status.success() || !output.contains(&format!("test result: ok. {count} passed;")) {
            return Err(io::Error::other(format!(
                "{output} service transport failed; evidence {}",
                fixture.root().display()
            )));
        }
        fixture.cleanup()?;
        println!(
            "contained CLI service transport passed ({})",
            std::env::consts::OS
        );
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn run_linux(
    binary: &std::path::Path,
    filter: &str,
    count: usize,
    helpers: bool,
) -> io::Result<()> {
    use crate::safety::{OwnedChild, container};
    use std::{
        io::Read,
        os::unix::fs::DirBuilderExt,
        process::{Command, Stdio},
    };
    container::verify_boundary()?;
    let mut random = [0; 8];
    fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let root = std::path::Path::new("/tmp").join(format!("as-safe-{token}"));
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let mut command = Command::new(std::env::current_exe()?.canonicalize()?);
    command.env_clear().arg("safety-launch").arg(binary).args([
        filter,
        "--ignored",
        if helpers {
            "--test-threads=1"
        } else {
            "--test-threads=2"
        },
        "--nocapture",
    ]);
    for (key, name) in [
        ("HOME", "home"),
        ("AIRSHIP_HOME", "home/.airship"),
        ("TMPDIR", "tmp"),
        ("TMP", "tmp"),
        ("TEMP", "tmp"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_RUNTIME_DIR", "run"),
    ] {
        let path = root.join(name);
        fs::create_dir_all(&path)?;
        command.env(key, path);
    }
    fs::create_dir(root.join("bin"))?;
    if helpers {
        std::os::unix::fs::symlink(
            std::env::current_exe()?.canonicalize()?,
            root.join("bin/ssh"),
        )?;
    }
    command
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .env("PATH", root.join("bin"))
        .env("LANG", "C");
    command
        .current_dir(&root)
        .stdin(Stdio::null())
        .stdout(fs::File::create(root.join("stdout.log"))?)
        .stderr(fs::File::create(root.join("stderr.log"))?);
    let status = OwnedChild::spawn(&mut command)?.wait(Duration::from_secs(90))?;
    let output = fs::read_to_string(root.join("stdout.log"))?;
    if !status.success() || !output.contains(&format!("test result: ok. {count} passed;")) {
        return Err(io::Error::other(format!(
            "contained Linux transport failed; {}; {}; evidence {}",
            output,
            fs::read_to_string(root.join("stderr.log"))?,
            root.display()
        )));
    }
    fs::remove_dir_all(root)?;
    println!("transport core contained acceptance passed (linux)");
    Ok(())
}
