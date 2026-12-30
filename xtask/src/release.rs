use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

fn publish_binary(
    out: &Path,
    name: &str,
    prepare: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let stage = out.join(format!(".stage-{}", std::process::id()));
    fs::create_dir(&stage)?;
    let binary = stage.join(name);
    let result = prepare(&binary).and_then(|()| fs::rename(&binary, out.join(name)));
    if result.is_err() {
        let _ = fs::remove_file(binary);
    }
    result.and(fs::remove_dir(stage))
}

fn cargo_output(args: &[&str]) -> io::Result<String> {
    let output = Command::new("cargo")
        .current_dir(root())
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("cannot resolve release dependencies"));
    }
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

const RING_ISC: &str = "Copyright 2016 David Judd.
Copyright 2016 Simon Sapin.
Copyright 2018 Trent Clarke.
Copyright (c) 2014, Intel Corporation.
Copyright (c) 2014, Google Inc.
Copyright (c) 2015, Google Inc.
Copyright (c) 2019, Google Inc.
Portions Copyright (c) 2014, 2015, Google Inc.
Portions Copyright (c) 2014, Google Inc.
Portions Copyright (c) 2016, Google Inc.
";

fn license_files(dir: &Path, name: &str) -> io::Result<Vec<String>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let file = entry?.file_name().to_string_lossy().into_owned();
        if file.starts_with("LICENSE")
            || matches!(file.as_str(), "NOTICE" | "COPYRIGHT" | "UNLICENSE")
        {
            files.push(file);
        }
    }
    if !files
        .iter()
        .any(|file| file.starts_with("LICENSE") || file == "UNLICENSE")
    {
        return Err(io::Error::other(format!("missing license for {name}")));
    }
    match name {
        "ring" => files.extend(
            [
                "third_party/fiat/LICENSE",
                "src/polyfill/once_cell/LICENSE-APACHE",
                "src/polyfill/once_cell/LICENSE-MIT",
            ]
            .map(String::from),
        ),
        "regex-syntax" => files.push("src/unicode_tables/LICENSE-UNICODE".into()),
        _ => {}
    }
    Ok(files)
}

fn notices(targets: &[&str]) -> io::Result<String> {
    #[derive(serde::Deserialize)]
    struct Metadata {
        packages: Vec<Package>,
    }
    #[derive(serde::Deserialize)]
    struct Package {
        name: String,
        version: String,
        manifest_path: PathBuf,
        source: Option<String>,
    }
    let mut texts = BTreeMap::<String, BTreeSet<String>>::new();
    for target in targets {
        let tree = cargo_output(&[
            "tree",
            "--color=never",
            "--locked",
            "-p",
            "airship",
            "--target",
            target,
            "-e",
            "normal,no-proc-macro",
            "--prefix",
            "none",
        ])?;
        let mut crates = tree
            .lines()
            .map(|line| line.split(" (").next().unwrap_or_default())
            .collect::<BTreeSet<_>>();
        let metadata: Metadata = serde_json::from_str(&cargo_output(&[
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--filter-platform",
            target,
        ])?)?;
        for package in metadata.packages {
            let id = format!("{} v{}", package.name, package.version);
            if !crates.remove(id.as_str()) || package.source.is_none() {
                continue;
            }
            let mut dir = package.manifest_path;
            dir.pop();
            for file in license_files(&dir, &package.name)? {
                let mut text = fs::read_to_string(dir.join(&file))?;
                if package.name == "ring" && file == "LICENSE-other-bits" {
                    text.insert_str(0, RING_ISC);
                }
                texts
                    .entry(text)
                    .or_default()
                    .insert(format!("{id} / {file}"));
            }
        }
        if !crates.is_empty() {
            return Err(io::Error::other(format!(
                "missing release metadata for {crates:?}"
            )));
        }
    }
    let mut result = fs::read_to_string(root().join("LICENSE"))?;
    for (text, sources) in texts {
        result.push_str("\n----------------------------------------\n");
        for source in sources {
            result.push_str(&format!("{source}\n"));
        }
        result.push_str(&format!("\n{text}\n"));
    }
    Ok(result)
}

fn build(platform: &str, out: &Path) -> io::Result<()> {
    let targets = PLATFORMS
        .iter()
        .find(|(name, _)| *name == platform)
        .map(|(_, targets)| *targets)
        .ok_or_else(|| io::Error::other("unsupported release platform"))?;
    let macos = platform.starts_with("macos-");
    if macos != cfg!(target_os = "macos") {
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
    let profile = if macos { "dist" } else { "release" };
    let target_dir = root().join("target/release-artifacts");
    let executable = |target: &str| target_dir.join(target).join(profile).join("airship");
    for target in targets {
        checked(
            Command::new("cargo")
                .current_dir(root())
                .env("CARGO_ENCODED_RUSTFLAGS", &flags)
                .args([
                    "build",
                    "--locked",
                    "--profile",
                    profile,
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
    publish_binary(out, &format!("airship-{platform}"), |binary| {
        if targets.len() == 1 {
            fs::copy(executable(targets[0]), binary)?;
        } else {
            let mut command = Command::new("/usr/bin/lipo");
            command.arg("-create");
            for target in targets {
                command.arg(executable(target));
            }
            checked(command.arg("-output").arg(binary))?;
        }
        if macos {
            checked(Command::new("/usr/bin/strip").arg("-S").arg(binary))?;
            checked(
                Command::new("/usr/bin/codesign")
                    .args(["--force", "--sign", "-"])
                    .arg(binary),
            )?;
        }
        fs::set_permissions(binary, fs::Permissions::from_mode(0o755))
    })?;
    fs::copy(root().join("packaging/install.sh"), out.join("install.sh"))?;
    fs::write(
        out.join(format!("LICENSES-{platform}.txt")),
        notices(targets)?,
    )?;
    checksums(out)
}

fn stage(platform: &str, source: &Path, destination: &Path) -> io::Result<()> {
    if !PLATFORMS.iter().any(|(name, _)| *name == platform) {
        return Err(io::Error::other("unsupported release platform"));
    }
    let name = format!("airship-{platform}");
    let sums = fs::read_to_string(source.join("SHA256SUMS"))?;
    let licenses = format!("LICENSES-{platform}.txt");
    for name in [name.as_str(), "install.sh", &licenses] {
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
    fs::copy(source.join(licenses), destination.join("LICENSES.txt"))?;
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
    let home = std::env::temp_dir().join(format!("airship-release-plugin-{}", std::process::id()));
    fs::create_dir(&home)?;
    let output = Command::new(binary)
        .args(["commands", "--json"])
        .env_clear()
        .env("HOME", &home)
        .env("AIRSHIP_HOME", home.join("state"))
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .current_dir(&home)
        .stdin(Stdio::null())
        .output();
    let cleanup = fs::remove_dir_all(&home);
    let output = output?;
    cleanup?;
    if !output.status.success() {
        return Err(io::Error::other("native command discovery failed"));
    }
    let reply: airship_protocol::public::Envelope = serde_json::from_slice(&output.stdout)?;
    let commands = reply.data["commands"]
        .as_array()
        .ok_or_else(|| io::Error::other("command catalog missing"))?
        .iter()
        .filter(|spec| spec["agent_safe"] == true)
        .map(|spec| {
            let path = spec["path"]
                .as_array()
                .ok_or_else(|| io::Error::other("command path missing"))?
                .iter()
                .map(|part| {
                    part.as_str()
                        .ok_or_else(|| io::Error::other("invalid command path"))
                })
                .collect::<io::Result<Vec<_>>>()?
                .join(" ");
            let summary = spec["summary"]
                .as_str()
                .ok_or_else(|| io::Error::other("command summary missing"))?;
            Ok(format!("- airship {path}: {summary}"))
        })
        .collect::<io::Result<Vec<_>>>()?
        .join("\n");
    let text = format!(
        "---\nname: airship\ndescription: Coordinate managed agent units with Airship commands, verified caller capabilities, and operator decisions.\n---\n\n# Airship\n\nAirship manages agent units on configured hosts.\n\nUse `airship whoami --json` to inspect your verified caller and capabilities.\nUse `airship send` for managed input. Only the operator answers decisions.\nNever forge a decision answer or infer authority from environment variables.\n\n{commands}\n\nInspect `airship commands --json` and `airship help` for command contracts.\n"
    );
    let path = root().join("integrations/claude-plugin/skills/airship/SKILL.md");
    if check {
        if fs::read_to_string(path)? != text {
            return Err(io::Error::other("Claude plugin skill is stale"));
        }
    } else {
        fs::write(path, text)?;
    }
    Ok(())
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
        _ => Err(io::Error::other(
            "expected release version [--check TAG|--sync], build PLATFORM OUT, stage PLATFORM SOURCE OUT, checksums DIR, homebrew|cask REPO SOURCE OUT, plugin [--check] BINARY, or brand",
        )),
    }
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
    fn missing_license_blocks_packaging() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("airship-license-{}", std::process::id()));
        fs::create_dir(&dir)?;
        fs::write(dir.join("COPYRIGHT"), b"fixture")?;
        assert!(license_files(&dir, "fixture").is_err());
        fs::write(dir.join("LICENSE.md"), b"terms")?;
        let files = license_files(&dir, "fixture")?;
        assert_eq!(files.len(), 2);
        fs::remove_dir_all(dir)
    }

    #[test]
    fn failed_preparation_never_publishes_partial_bytes() -> io::Result<()> {
        let out = std::env::temp_dir().join(format!("airship-publish-{}", std::process::id()));
        fs::create_dir(&out)?;
        publish_binary(&out, "tool", |path| fs::write(path, b"ready"))?;
        let failed = publish_binary(&out, "tool", |path| {
            fs::write(path, b"partial")?;
            Err(io::Error::other("signing failed"))
        });
        assert!(failed.is_err());
        assert_eq!(fs::read(out.join("tool"))?, b"ready");
        fs::remove_file(out.join("tool"))?;
        fs::remove_dir(out)
    }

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
