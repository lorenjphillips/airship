use std::{ffi::OsString, fs, io, path::PathBuf, time::Duration};
use xtask::safety::Fixture;

pub fn run(args: &[String]) -> io::Result<()> {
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
