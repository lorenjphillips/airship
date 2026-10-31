use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const PLATFORMS: &[(&str, &[&str])] = &[
    ("macos-arm64", &["aarch64-apple-darwin"]),
    ("macos-x86_64", &["x86_64-apple-darwin"]),
    (
        "macos-universal",
        &["aarch64-apple-darwin", "x86_64-apple-darwin"],
    ),
    ("linux-x86_64", &["x86_64-unknown-linux-gnu"]),
    ("linux-aarch64", &["aarch64-unknown-linux-gnu"]),
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn version(source: &str) -> io::Result<String> {
    let mut workspace = false;
    for line in source.lines().map(str::trim) {
        if line.starts_with('[') {
            workspace = line == "[workspace.package]";
        } else if workspace
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "version"
        {
            let value = value.trim().trim_matches('"');
            if valid_version(value) {
                return Ok(value.into());
            }
            return Err(io::Error::other("invalid workspace release version"));
        }
    }
    Err(io::Error::other("workspace.package.version is required"))
}

fn valid_version(value: &str) -> bool {
    value.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
}

fn repository(value: &str) -> io::Result<()> {
    let parts: Vec<_> = value.split('/').collect();
    if parts.len() == 2
        && parts.iter().all(|part| {
            part.as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    {
        Ok(())
    } else {
        Err(io::Error::other("expected GitHub owner/name"))
    }
}

fn checked(command: &mut Command) -> io::Result<()> {
    let status = command.stdin(Stdio::null()).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("release tool failed: {status}")))
    }
}

fn digest(path: &Path) -> io::Result<String> {
    let mut command = if cfg!(target_os = "macos") {
        let mut command = Command::new("/usr/bin/shasum");
        command.args(["-a", "256"]);
        command
    } else {
        Command::new("sha256sum")
    };
    let output = command.arg(path).stdin(Stdio::null()).output()?;
    let text = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    let hash = text.split_whitespace().next().unwrap_or_default();
    if !output.status.success() || hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(io::Error::other("SHA256 calculation failed"));
    }
    Ok(hash.to_ascii_lowercase())
}

fn checksums(directory: &Path) -> io::Result<()> {
    let mut paths = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.sort();
    let mut text = String::new();
    for path in paths {
        if path.is_file() && path.file_name().is_some_and(|name| name != "SHA256SUMS") {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| io::Error::other("non-UTF8 release filename"))?;
            if name.contains(['\n', '\r', '\\']) {
                return Err(io::Error::other("invalid release filename"));
            }
            text.push_str(&format!("{}  {name}\n", digest(&path)?));
        }
    }
    fs::write(directory.join("SHA256SUMS"), text)
}

fn release_rustflags(
    encoded: Option<&str>,
    plain: Option<&str>,
    paths: &[(PathBuf, &str)],
) -> String {
    let mut flags: Vec<String> = match encoded {
        Some(value) => value
            .split('\u{1f}')
            .filter(|flag| !flag.is_empty())
            .map(str::to_owned)
            .collect(),
        None => plain
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect(),
    };
    flags.extend(
        paths
            .iter()
            .map(|(path, label)| format!("--remap-path-prefix={}={label}", path.display())),
    );
    flags.join("\u{1f}")
}

fn build(platform: &str, out: &Path) -> io::Result<()> {
    let targets = PLATFORMS
        .iter()
        .find(|(name, _)| *name == platform)
        .map(|(_, targets)| *targets)
        .ok_or_else(|| io::Error::other("unsupported release platform"))?;
    if platform.starts_with("macos-") != cfg!(target_os = "macos") {
        return Err(io::Error::other(
            "release must be built on its target operating system",
        ));
    }
    let mut paths = Vec::new();
    for (key, label) in [("HOME", "/build/home"), ("CARGO_HOME", "/build/cargo")] {
        if let Some(path) = std::env::var_os(key) {
            paths.push((fs::canonicalize(path)?, label));
        }
    }
    paths.push((fs::canonicalize(root())?, "/build/airship"));
    let encoded = std::env::var("CARGO_ENCODED_RUSTFLAGS").ok();
    let plain = std::env::var("RUSTFLAGS").ok();
    let flags = release_rustflags(encoded.as_deref(), plain.as_deref(), &paths);
    let target_dir = root().join("target/release-artifacts");
    for target in targets {
        checked(
            Command::new("cargo")
                .current_dir(root())
                .env("CARGO_ENCODED_RUSTFLAGS", &flags)
                .args([
                    "build",
                    "--locked",
                    "--release",
                    "--package",
                    "airship",
                    "--bin",
                    "airship",
                    "--target",
                    target,
                    "--target-dir",
                ])
                .arg(&target_dir),
        )?;
    }
    fs::create_dir_all(out)?;
    let binary = out.join(format!("airship-{platform}"));
    if targets.len() == 1 {
        fs::copy(target_dir.join(targets[0]).join("release/airship"), &binary)?;
    } else {
        let mut command = Command::new("/usr/bin/lipo");
        command.arg("-create");
        for target in targets {
            command.arg(target_dir.join(target).join("release/airship"));
        }
        checked(command.arg("-output").arg(&binary))?;
    }
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))?;
    fs::copy(root().join("packaging/install.sh"), out.join("install.sh"))?;
    checksums(out)
}

fn stage(platform: &str, source: &Path, destination: &Path) -> io::Result<()> {
    if !PLATFORMS.iter().any(|(name, _)| *name == platform) {
        return Err(io::Error::other("unsupported release platform"));
    }
    let name = format!("airship-{platform}");
    let sums = fs::read_to_string(source.join("SHA256SUMS"))?;
    for name in [name.as_str(), "install.sh"] {
        let expected = sums
            .lines()
            .filter_map(|line| line.split_once("  "))
            .filter(|(_, filename)| *filename == name)
            .map(|(hash, _)| hash)
            .collect::<Vec<_>>();
        if expected.len() != 1 || expected[0] != digest(&source.join(name))? {
            return Err(io::Error::other(format!(
                "release checksum mismatch: {name}"
            )));
        }
    }
    fs::create_dir_all(destination)?;
    fs::copy(source.join(name), destination.join("airship"))?;
    fs::set_permissions(
        destination.join("airship"),
        fs::Permissions::from_mode(0o755),
    )?;
    fs::copy(source.join("install.sh"), destination.join("install.sh"))?;
    checksums(destination)
}

fn render(template: &str, values: &BTreeMap<String, String>) -> io::Result<String> {
    let mut text = template.to_owned();
    for (key, value) in values {
        text = text.replace(&format!("@{key}@"), value);
    }
    if text.contains('@') {
        return Err(io::Error::other("unrendered Homebrew placeholder"));
    }
    Ok(text)
}

fn homebrew(repo: &str, source: &Path, out: &Path, version: &str, cask: bool) -> io::Result<()> {
    repository(repo)?;
    let mut values = BTreeMap::from([
        ("VERSION".into(), version.into()),
        ("HOMEPAGE".into(), "https://airship.party".into()),
        ("REPO".into(), repo.into()),
        (
            "RELEASE_URL".into(),
            format!("https://github.com/{repo}/releases/download/v{version}"),
        ),
    ]);
    let template = if cask {
        let name = format!("Airship-{version}.dmg");
        values.insert("DMG_SHA256".into(), digest(&source.join(name))?);
        "airship.rb"
    } else {
        for (platform, _) in PLATFORMS
            .iter()
            .filter(|(platform, _)| *platform != "macos-universal")
        {
            values.insert(
                format!("SHA_{}", platform.replace('-', "_").to_uppercase()),
                digest(&source.join(format!("airship-{platform}")))?,
            );
        }
        "agentairship.rb"
    };
    let text = render(
        &fs::read_to_string(
            root()
                .join("packaging/homebrew")
                .join(format!("{template}.in")),
        )?,
        &values,
    )?;
    fs::create_dir_all(out)?;
    fs::write(out.join(template), text)
}

fn sync_version(version: &str, check: bool) -> io::Result<()> {
    let path = root().join("integrations/claude-plugin/.claude-plugin/plugin.json");
    let mut manifest: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    if manifest["version"] != version {
        if check {
            return Err(io::Error::other(
                "Claude plugin version differs from workspace",
            ));
        }
        manifest["version"] = version.into();
        fs::write(
            path,
            format!("{}\n", serde_json::to_string_pretty(&manifest)?),
        )?;
    }
    Ok(())
}

fn plugin(binary: &Path, check: bool) -> io::Result<()> {
    let binary = binary.canonicalize()?;
    let fixture = xtask::safety::Fixture::new(std::slice::from_ref(&binary))?;
    let status = fixture.run(
        binary.as_os_str(),
        &["guide".into(), "--format".into(), "skill".into()],
        Duration::from_secs(30),
    )?;
    if !status.success() {
        return Err(io::Error::other(
            "native skill generation failed; fixture retained",
        ));
    }
    let mut outputs = fs::read_dir(fixture.root())?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("stdout-"))
        })
        .collect::<Vec<_>>();
    outputs.sort();
    if outputs.len() != 1 {
        return Err(io::Error::other("skill generator output is ambiguous"));
    }
    let text = format!("{}\n", fs::read_to_string(&outputs[0])?.trim_end());
    if !text.starts_with("---\n") || !text.contains("name: airship\n") {
        return Err(io::Error::other("guide did not produce skill frontmatter"));
    }
    let path = root().join("integrations/claude-plugin/skills/airship/SKILL.md");
    if check {
        if fs::read_to_string(path)? != text {
            return Err(io::Error::other("Claude plugin skill is stale"));
        }
    } else {
        fs::write(path, text)?;
    }
    fixture.cleanup()
}

pub fn run(args: &[String]) -> io::Result<()> {
    let version = version(&fs::read_to_string(root().join("Cargo.toml"))?)?;
    let words = args.iter().map(String::as_str).collect::<Vec<_>>();
    match words.as_slice() {
        ["version"] => {
            println!("{version}");
            Ok(())
        }
        ["version", "--check", tag] if *tag == format!("v{version}") => {
            sync_version(&version, true)
        }
        ["version", "--sync"] => sync_version(&version, false),
        ["build", platform, out] => build(platform, Path::new(out)),
        ["stage", platform, source, out] => stage(platform, Path::new(source), Path::new(out)),
        ["checksums", out] => checksums(Path::new(out)),
        ["homebrew", repo, source, out] => {
            homebrew(repo, Path::new(source), Path::new(out), &version, false)
        }
        ["cask", repo, source, out] => {
            homebrew(repo, Path::new(source), Path::new(out), &version, true)
        }
        ["plugin", binary] => plugin(Path::new(binary), false),
        ["plugin", "--check", binary] => plugin(Path::new(binary), true),
        ["brand"] => brand(),
        ["test-install"] => test_install(),
        _ => Err(io::Error::other(
            "expected release version [--check TAG|--sync], build PLATFORM OUT, stage PLATFORM SOURCE OUT, checksums DIR, homebrew|cask REPO SOURCE OUT, plugin [--check] BINARY, or brand",
        )),
    }
}

fn test_install() -> io::Result<()> {
    let hash_program = if cfg!(target_os = "macos") {
        "/usr/bin/shasum"
    } else {
        "/usr/bin/sha256sum"
    };
    let mut executables = [
        "/bin/sh",
        "/usr/bin/uname",
        "/usr/bin/mktemp",
        "/bin/cp",
        "/bin/chmod",
        "/bin/mv",
        "/bin/mkdir",
        "/bin/rm",
        "/usr/bin/awk",
        hash_program,
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect::<Vec<_>>();
    if cfg!(target_os = "macos") {
        executables.push(PathBuf::from("/usr/bin/perl"));
    }
    let fixture = xtask::safety::Fixture::new(&executables)?;
    for executable in &executables {
        let name = executable
            .file_name()
            .ok_or_else(|| io::Error::other("missing tool name"))?;
        std::os::unix::fs::symlink(executable, fixture.root().join("bin").join(name))?;
    }
    let source = fixture.root().join("release");
    fs::create_dir(&source)?;
    let bytes = b"synthetic native artifact bytes\n";
    fs::write(source.join("airship"), bytes)?;
    checksums(&source)?;
    let installer = fixture.root().join("install.sh");
    fs::write(&installer, include_bytes!("../../packaging/install.sh"))?;
    let arguments = [
        installer.clone().into_os_string(),
        "--from".into(),
        source.clone().into_os_string(),
        "--no-init".into(),
    ];
    if !fixture
        .run(
            Path::new("/bin/sh").as_os_str(),
            &arguments,
            Duration::from_secs(15),
        )?
        .success()
    {
        return Err(io::Error::other("contained native installer failed"));
    }
    let installed = fixture.root().join("home/.airship/bin/airship");
    if fs::read(&installed)? != bytes
        || fs::metadata(&installed)?.permissions().mode() & 0o777 != 0o755
    {
        return Err(io::Error::other(
            "installer changed native bytes or executable mode",
        ));
    }
    let valid = fs::read_to_string(source.join("SHA256SUMS"))?;
    for invalid in [
        format!("{valid}{valid}"),
        format!("{}  airship\n", "0".repeat(64)),
        "invalid  airship\n".into(),
    ] {
        fs::write(source.join("SHA256SUMS"), invalid)?;
        if fixture
            .run(
                Path::new("/bin/sh").as_os_str(),
                &arguments,
                Duration::from_secs(15),
            )?
            .success()
            || fs::read(&installed)? != bytes
        {
            return Err(io::Error::other(
                "invalid checksum replaced the installed binary",
            ));
        }
    }
    for arguments in [
        vec![
            installer.clone().into_os_string(),
            "--from".into(),
            "http://example.invalid".into(),
            "--no-init".into(),
        ],
        vec![
            installer.into_os_string(),
            "--from".into(),
            source.into_os_string(),
        ],
    ] {
        if fixture
            .run(
                Path::new("/bin/sh").as_os_str(),
                &arguments,
                Duration::from_secs(15),
            )?
            .success()
            || fs::read(&installed)? != bytes
        {
            return Err(io::Error::other(
                "HTTP or service-guard refusal changed installation",
            ));
        }
    }
    fixture.cleanup()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

fn brand() -> io::Result<()> {
    let directory = root().join("brand");
    let mut icon = Vec::from([0, 0, 1, 0, 4, 0]);
    let mut payload = Vec::new();
    for size in [16u8, 32, 48, 64] {
        let data = fs::read(directory.join(format!("icon-{size}.png")))?;
        icon.extend([size, size, 0, 0, 1, 0, 32, 0]);
        icon.extend(
            u32::try_from(data.len())
                .map_err(io::Error::other)?
                .to_le_bytes(),
        );
        icon.extend(
            u32::try_from(70 + payload.len())
                .map_err(io::Error::other)?
                .to_le_bytes(),
        );
        payload.extend(data);
    }
    icon.extend(payload);
    fs::write(directory.join("favicon.ico"), icon)?;
    let mut paths = fs::read_dir(&directory)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.sort();
    let mut archive = Vec::new();
    let mut central = Vec::new();
    let mut count = 0u16;
    for path in paths {
        if !path.is_file()
            || !(path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ["svg", "png", "ico", "txt"].contains(&ext))
                || path.file_name().is_some_and(|name| name == "README.md"))
        {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| io::Error::other("invalid brand filename"))?
            .as_bytes();
        let data = fs::read(&path)?;
        let size = u32::try_from(data.len()).map_err(io::Error::other)?;
        let crc = crc32(&data);
        let offset = u32::try_from(archive.len()).map_err(io::Error::other)?;
        let length = u16::try_from(name.len()).map_err(io::Error::other)?;
        archive.extend(0x04034b50u32.to_le_bytes());
        for word in [20u16, 0, 0, 0, 33] {
            archive.extend(word.to_le_bytes());
        }
        for word in [crc, size, size] {
            archive.extend(word.to_le_bytes());
        }
        archive.extend(length.to_le_bytes());
        archive.extend(0u16.to_le_bytes());
        archive.extend(name);
        archive.extend(data);
        central.extend(0x02014b50u32.to_le_bytes());
        for word in [0x0314u16, 20, 0, 0, 0, 33] {
            central.extend(word.to_le_bytes());
        }
        for word in [crc, size, size] {
            central.extend(word.to_le_bytes());
        }
        for word in [length, 0, 0, 0, 0] {
            central.extend(word.to_le_bytes());
        }
        central.extend((0o100644u32 << 16).to_le_bytes());
        central.extend(offset.to_le_bytes());
        central.extend(name);
        count = count
            .checked_add(1)
            .ok_or_else(|| io::Error::other("too many brand assets"))?;
    }
    let offset = u32::try_from(archive.len()).map_err(io::Error::other)?;
    let size = u32::try_from(central.len()).map_err(io::Error::other)?;
    archive.extend(central);
    archive.extend(0x06054b50u32.to_le_bytes());
    for word in [0u16, 0, count, count] {
        archive.extend(word.to_le_bytes());
    }
    archive.extend(size.to_le_bytes());
    archive.extend(offset.to_le_bytes());
    archive.extend(0u16.to_le_bytes());
    fs::write(directory.join("airship-brand-kit.zip"), archive)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_flags_preserve_arguments_and_remap_build_paths() {
        let paths = [(PathBuf::from("/build fixture/source"), "/build/airship")];
        assert_eq!(
            release_rustflags(
                Some("-C\u{1f}link-arg=with spaces"),
                Some("ignored"),
                &paths
            ),
            "-C\u{1f}link-arg=with spaces\u{1f}--remap-path-prefix=/build fixture/source=/build/airship"
        );
        assert_eq!(
            release_rustflags(None, Some("-C debuginfo=0"), &paths),
            "-C\u{1f}debuginfo=0\u{1f}--remap-path-prefix=/build fixture/source=/build/airship"
        );
        assert_eq!(
            release_rustflags(Some(""), Some("ignored"), &paths),
            "--remap-path-prefix=/build fixture/source=/build/airship"
        );
    }

    #[test]
    fn workspace_version_is_authoritative() -> io::Result<()> {
        assert_eq!(
            version(
                "[package]\nversion = \"9.0.0\"\n[workspace.package]\nversion = \"1.2.3-rc.1\"\n"
            )?,
            "1.2.3-rc.1"
        );
        assert!(version("[package]\nversion = \"1.0.0\"").is_err());
        assert!(version("[workspace.package]\nversion = \"bad/path\"").is_err());
        Ok(())
    }

    #[test]
    fn release_values_cannot_inject_ruby() -> io::Result<()> {
        for value in ["", "owner", "owner/repo/extra", "owner/repo\"", "../repo"] {
            assert!(repository(value).is_err());
        }
        repository("airship-project/agentairship")?;
        assert!(render("@MISSING@", &BTreeMap::new()).is_err());
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
        Ok(())
    }

    #[test]
    fn formula_uses_native_platforms() -> io::Result<()> {
        let values = [
            ("VERSION".into(), "1.0.0".into()),
            ("HOMEPAGE".into(), "https://example.invalid".into()),
            (
                "RELEASE_URL".into(),
                "https://example.invalid/v1.0.0".into(),
            ),
        ]
        .into_iter()
        .chain(PLATFORMS.iter().map(|(name, _)| {
            (
                format!("SHA_{}", name.replace('-', "_").to_uppercase()),
                "a".repeat(64),
            )
        }))
        .collect::<BTreeMap<_, _>>();
        let formula = render(
            include_str!("../../packaging/homebrew/agentairship.rb.in"),
            &values,
        )?;
        assert!(!formula.contains("python"));
        assert!(formula.contains("bin.install"));
        for (name, _) in PLATFORMS
            .iter()
            .filter(|(name, _)| *name != "macos-universal")
        {
            assert!(formula.contains(&format!("airship-{name}")));
        }
        Ok(())
    }
}
