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
        run_linux(binary)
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
        if !output.contains("test result: ok. 7 passed;") {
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
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn run_linux(binary: &std::path::Path) -> io::Result<()> {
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
        "transport::tests::",
        "--ignored",
        "--test-threads=2",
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
    if !status.success() || !output.contains("test result: ok. 7 passed;") {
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
