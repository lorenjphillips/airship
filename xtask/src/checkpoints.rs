use serde_json::Value;
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs, io,
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};
use xtask::{process_ownership::OwnedChild, safety::Fixture};

fn library_tests(output: &str, name: &str) -> io::Result<String> {
    let mut paths = BTreeSet::new();
    for line in output.lines() {
        let Ok(artifact) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if artifact["reason"] == "compiler-artifact"
            && artifact["profile"]["test"] == true
            && artifact["target"]["name"] == name
            && artifact["target"]["kind"] == serde_json::json!(["lib"])
            && let Some(path) = artifact["executable"].as_str()
        {
            paths.insert(path.to_owned());
        }
    }
    if paths.len() != 1 {
        return Err(io::Error::other(format!(
            "expected one {name} library test executable, found {}",
            paths.len()
        )));
    }
    paths
        .pop_first()
        .ok_or_else(|| io::Error::other("library test executable missing"))
}

fn build_tests() -> io::Result<Vec<String>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let output = std::env::temp_dir().join(format!(
        "airship-checkpoint-build-{}.jsonl",
        airship_engine::operations::random_hex(12).map_err(io::Error::other)?
    ));
    let mut command = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command
        .args([
            "test",
            "-p",
            "airship-engine",
            "-p",
            "airship",
            "--lib",
            "--no-run",
            "--message-format=json",
        ])
        .current_dir(root)
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .stdout(fs::File::create(&output)?)
        .stderr(Stdio::inherit());
    if !OwnedChild::spawn(&mut command)?
        .wait(Duration::from_secs(600))?
        .success()
    {
        return Err(io::Error::other(format!(
            "checkpoint test build failed; evidence {}",
            output.display()
        )));
    }
    let artifacts = fs::read_to_string(&output)?;
    let args = vec![
        "--engine-tests".into(),
        library_tests(&artifacts, "airship_engine")?,
        "--service-tests".into(),
        library_tests(&artifacts, "airship")?,
    ];
    fs::remove_file(output)?;
    Ok(args)
}

pub fn run(args: &[String]) -> io::Result<()> {
    if args.is_empty() {
        return run(&build_tests()?);
    }
    let (binary, service_binary) = match args {
        [option, binary] if option == "--engine-tests" => (binary, None),
        [option, binary, service, service_binary]
            if option == "--engine-tests" && service == "--service-tests" =>
        {
            (binary, Some(service_binary))
        }
        _ => {
            return Err(io::Error::other(
                "expected test-checkpoints --engine-tests PATH [--service-tests PATH]",
            ));
        }
    };
    let binary = PathBuf::from(binary).canonicalize()?;
    if !binary
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("airship_engine-"))
    {
        return Err(io::Error::other("engine library test executable required"));
    }
    let mut executables = vec![binary.clone(), PathBuf::from("/usr/bin/git")];
    #[cfg(target_os = "macos")]
    {
        let tools = PathBuf::from("/Library/Developer/CommandLineTools/usr");
        executables.push(tools.join("bin/git"));
        for name in [
            "git",
            "git-pack-objects",
            "git-index-pack",
            "git-fetch-pack",
            "git-unpack-objects",
            "git-rev-list",
        ] {
            executables.push(tools.join("libexec/git-core").join(name));
        }
    }
    let fixture = Fixture::new(&executables)?;
    let status = fixture.run(
        binary.as_os_str(),
        &[
            OsString::from("checkpoints::tests::"),
            "--ignored".into(),
            "--test-threads=1".into(),
            "--nocapture".into(),
        ],
        Duration::from_secs(180),
    )?;
    let mut output = String::new();
    for entry in fs::read_dir(fixture.root())? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with("stdout-")
            || entry.file_name().to_string_lossy().starts_with("stderr-")
        {
            let text = fs::read_to_string(entry.path())?;
            print!("{text}");
            output.push_str(&text);
        }
    }
    if !status.success() || !output.contains("test result: ok. 7 passed; 0 failed; 0 ignored;") {
        return Err(io::Error::other(format!(
            "contained checkpoint checks failed; evidence {}",
            fixture.root().display()
        )));
    }
    fixture.cleanup()?;
    if let Some(service_binary) = service_binary {
        let service_binary = PathBuf::from(service_binary).canonicalize()?;
        if !service_binary
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("airship-"))
        {
            return Err(io::Error::other("service library test executable required"));
        }
        executables.push(service_binary.clone());
        let fixture = Fixture::new(&executables)?;
        let status = fixture.run(
            service_binary.as_os_str(),
            &[
                "service::checkpoints::tests::".into(),
                "--ignored".into(),
                "--test-threads=1".into(),
                "--nocapture".into(),
            ],
            Duration::from_secs(90),
        )?;
        let mut output = String::new();
        for entry in fs::read_dir(fixture.root())? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with("stdout-")
                || entry.file_name().to_string_lossy().starts_with("stderr-")
            {
                let text = fs::read_to_string(entry.path())?;
                print!("{text}");
                output.push_str(&text);
            }
        }
        if !status.success() || !output.contains("test result: ok. 1 passed; 0 failed; 0 ignored;")
        {
            return Err(io::Error::other(format!(
                "contained checkpoint service check failed; evidence {}",
                fixture.root().display()
            )));
        }
        fixture.cleanup()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_only_unambiguous_library_test_artifacts() -> io::Result<()> {
        let artifact = serde_json::json!({
            "reason":"compiler-artifact", "profile":{"test":true},
            "target":{"name":"airship", "kind":["lib"]},
            "executable":"/fixture/airship-candidate"
        });
        let mut binary = artifact.clone();
        binary["target"]["kind"] = serde_json::json!(["bin"]);
        binary["executable"] = "/fixture/airship-binary".into();
        let mut non_test = artifact.clone();
        non_test["profile"]["test"] = false.into();
        let output = format!("{binary}\n{non_test}\n{artifact}\n{artifact}\n");
        assert_eq!(
            library_tests(&output, "airship")?,
            "/fixture/airship-candidate"
        );
        assert!(library_tests(&output, "airship_engine").is_err());
        let mut other = artifact.clone();
        other["executable"] = "/fixture/airship-other".into();
        assert!(library_tests(&format!("{output}{other}\n"), "airship").is_err());
        assert!(library_tests("", "airship").is_err());
        Ok(())
    }
}
