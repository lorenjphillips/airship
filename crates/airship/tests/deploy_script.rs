use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

type Outcome = Result<(), Box<dyn std::error::Error>>;

const SIGNED_HOST: bool = cfg!(all(target_os = "macos", target_arch = "aarch64"));

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/deploy.sh")
}

fn deploy(arguments: &[&str], environment: &[(&str, &str)]) -> std::io::Result<Output> {
    Command::new("/bin/sh")
        .arg(script())
        .args(arguments)
        .envs(environment.iter().copied())
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .output()
}

fn scratch(name: &str) -> std::io::Result<PathBuf> {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("deploy-script-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root)?;
    Ok(root)
}

fn candidate(
    root: &Path,
    name: &str,
    sign: bool,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let home = root.join(name);
    let binary = home.join("bin/airship");
    fs::create_dir_all(home.join("bin"))?;
    fs::write(
        &binary,
        format!("#!/bin/sh\nprintf '{{\"ready\": true, \"build\": \"{name}\"}}\\n'\n"),
    )?;
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))?;
    if sign && SIGNED_HOST {
        let signed = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&binary)
            .stdin(Stdio::null())
            .output()?;
        assert!(
            signed.status.success(),
            "{}",
            String::from_utf8_lossy(&signed.stderr)
        );
    }
    let home = home.to_str().ok_or("temporary path is not text")?;
    let digest = deploy(&["--digest", home], &[])?;
    let digest = String::from_utf8(digest.stdout)?.trim().to_owned();
    assert_eq!(digest.len(), 64, "{digest}");
    Ok((
        binary
            .to_str()
            .ok_or("temporary path is not text")?
            .to_owned(),
        digest,
    ))
}

fn install(source: &str, digest: &str, home: &str) -> std::io::Result<Output> {
    deploy(&["--install", source, digest, home, "0", "5", "1"], &[])
}

#[test]
fn dry_run_describes_signature_check_and_fresh_registration() -> Outcome {
    let output = deploy(
        &[],
        &[("DEPLOY_DRY_RUN", "1"), ("DEPLOY_HOSTS", "builder.example")],
    )?;
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout)?;
    let hosts: Vec<_> = text.lines().skip(1).collect();
    assert_eq!(hosts.len(), 2, "{text}");
    assert!(hosts[0].starts_with("local: dry run;"), "{text}");
    assert!(hosts[1].starts_with("builder.example: dry run;"), "{text}");
    for line in hosts {
        assert!(
            line.contains("/usr/bin/codesign --verify --strict"),
            "{line}"
        );
        assert!(line.contains("save airship.prev and atomic mv"), "{line}");
        assert!(
            line.contains("/bin/launchctl bootout gui/<uid>/party.airship.service"),
            "{line}"
        );
        assert!(line.contains("bootstrap gui/<uid>"), "{line}");
        assert!(!line.contains("kickstart -k"), "{line}");
    }
    Ok(())
}

#[test]
fn install_replaces_binary_and_keeps_previous() -> Outcome {
    let root = scratch("replace")?;
    let home = root.join("home");
    let installed = home.join("bin/airship");
    let home = home.to_str().ok_or("temporary path is not text")?;
    let (first, first_digest) = candidate(&root, "first", true)?;
    let (second, second_digest) = candidate(&root, "second", true)?;

    let output = install(&first, &first_digest, home)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("installed (restart disabled); sha256={first_digest}; ready\n")
    );
    assert!(!installed.with_extension("prev").exists());

    let output = install(&second, &second_digest, home)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&installed)?, fs::read(&second)?);
    assert_eq!(
        fs::read(installed.with_extension("prev"))?,
        fs::read(&first)?
    );

    let output = install(&second, &second_digest, home)?;
    assert_eq!(
        String::from_utf8(output.stdout)?,
        format!("unchanged; sha256={second_digest}; ready\n")
    );
    assert_eq!(
        fs::read(installed.with_extension("prev"))?,
        fs::read(&first)?
    );
    let leftovers: Vec<_> = fs::read_dir(home.to_owned() + "/bin")?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(".deploy."))
        .collect();
    assert!(leftovers.is_empty());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn install_refuses_binary_without_valid_signature() -> Outcome {
    if !SIGNED_HOST {
        return Ok(());
    }
    let root = scratch("unsigned")?;
    let home = root.join("home");
    let installed = home.join("bin/airship");
    let home = home.to_str().ok_or("temporary path is not text")?;
    let (first, first_digest) = candidate(&root, "first", true)?;
    let (unsigned, unsigned_digest) = candidate(&root, "unsigned", false)?;
    assert!(install(&first, &first_digest, home)?.status.success());

    let output = install(&unsigned, &unsigned_digest, home)?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(
        stderr.contains("no valid code signature; installed binary left in place"),
        "{stderr}"
    );
    assert_eq!(fs::read(&installed)?, fs::read(&first)?);
    assert!(!installed.with_extension("prev").exists());
    fs::remove_dir_all(root)?;
    Ok(())
}
