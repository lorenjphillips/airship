#[path = "upgrade/mod.rs"]
pub mod upgrade;

use crate::{config::document::error, operations::hash, transport::ssh::SshRoute};
use airship_protocol::public::ErrorRecord;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const MAX_ARTIFACT: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacArm,
    MacIntel,
    LinuxArm,
    LinuxIntel,
}

impl Platform {
    pub fn parse(os: &str, arch: &str) -> Result<Self, ErrorRecord> {
        match (os, arch) {
            ("Darwin" | "macos", "arm64" | "aarch64") => Ok(Self::MacArm),
            ("Darwin" | "macos", "x86_64") => Ok(Self::MacIntel),
            ("Linux" | "linux", "arm64" | "aarch64") => Ok(Self::LinuxArm),
            ("Linux" | "linux", "x86_64") => Ok(Self::LinuxIntel),
            _ => Err(error(
                "requirement_missing",
                "unsupported deployment platform",
            )),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::MacArm => "macos-arm64",
            Self::MacIntel => "macos-x86_64",
            Self::LinuxArm => "linux-aarch64",
            Self::LinuxIntel => "linux-x86_64",
        }
    }

    fn matches(self, bytes: &[u8]) -> bool {
        let cpu = match self {
            Self::MacArm => 0x0100000cu32,
            Self::MacIntel => 0x01000007,
            Self::LinuxArm | Self::LinuxIntel => {
                let machine = if self == Self::LinuxArm { 183 } else { 62 };
                return bytes.len() >= 20
                    && &bytes[..4] == b"\x7fELF"
                    && bytes[4] == 2
                    && bytes[5] == 1
                    && u16::from_le_bytes([bytes[18], bytes[19]]) == machine;
            }
        };
        if bytes.len() < 8 {
            return false;
        }
        if bytes[..4] == [0xcf, 0xfa, 0xed, 0xfe] {
            return u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) == cpu;
        }
        if bytes[..4] == [0xca, 0xfe, 0xba, 0xbe] {
            let count = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
            return count <= 16
                && (0..count).any(|index| {
                    let offset = 8 + index * 20;
                    bytes
                        .get(offset..offset + 4)
                        .is_some_and(|field| field == cpu.to_be_bytes())
                });
        }
        false
    }
}

pub struct Artifact {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub source: PathBuf,
}

fn read(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    let before = file.metadata()?;
    if !before.is_file() || before.len() > limit {
        return Err(io::Error::other("invalid deployment artifact"));
    }
    let mut bytes = Vec::new();
    (&file).take(limit + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    if bytes.len() as u64 != before.len()
        || before.dev() != after.dev()
        || before.ino() != after.ino()
        || before.len() != after.len()
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
    {
        return Err(io::Error::other(
            "deployment artifact changed during inspection",
        ));
    }
    Ok(bytes)
}

pub fn resolve(platform: Platform, directories: &[PathBuf]) -> Result<Artifact, ErrorRecord> {
    let names = [
        format!("airship-{}", platform.name()),
        "airship-macos-universal".into(),
        "airship".into(),
    ];
    for directory in directories {
        for name in &names {
            if name == "airship-macos-universal"
                && matches!(platform, Platform::LinuxArm | Platform::LinuxIntel)
            {
                continue;
            }
            let path = directory.join(name);
            if !path
                .try_exists()
                .map_err(|_| error("invalid_value", "artifact path cannot be inspected"))?
            {
                continue;
            }
            if name == "airship" && !directory.join("SHA256SUMS").exists() {
                continue;
            }
            let sums = read(&directory.join("SHA256SUMS"), 1024 * 1024)
                .map_err(|_| error("requirement_missing", "native artifacts require SHA256SUMS"))?;
            let sums = std::str::from_utf8(&sums)
                .map_err(|_| error("invalid_value", "invalid artifact checksums"))?;
            let checksums = sums
                .lines()
                .filter_map(|line| line.split_once("  "))
                .filter(|(_, file)| *file == name)
                .map(|(digest, _)| digest)
                .collect::<Vec<_>>();
            let bytes = read(&path, MAX_ARTIFACT)
                .map_err(|_| error("invalid_value", "native artifact cannot be retained"))?;
            let digest = hash(&bytes);
            if checksums.len() != 1 || checksums[0] != digest {
                return Err(error(
                    "requirement_missing",
                    "native artifact SHA256 verification failed",
                ));
            }
            if !platform.matches(&bytes) {
                if name == "airship" {
                    continue;
                }
                return Err(error(
                    "requirement_missing",
                    "native artifact platform mismatch",
                ));
            }
            return Ok(Artifact {
                bytes,
                sha256: digest,
                source: path,
            });
        }
    }
    let mut failure = error(
        "requirement_missing",
        "no checksummed native artifact for the target platform",
    );
    failure.hint = Some("stage xtask release artifacts with SHA256SUMS in the host home artifacts directory or beside the source build output".into());
    Err(failure)
}

pub fn resolve_for_executable(
    platform: Platform,
    directories: &[PathBuf],
    executable: &Path,
) -> Result<Artifact, ErrorRecord> {
    if directories.iter().any(|directory| {
        directory
            .join(format!("airship-{}", platform.name()))
            .exists()
            || directory.join("SHA256SUMS").exists()
    }) {
        return resolve(platform, directories);
    }
    let bytes = read(executable, MAX_ARTIFACT).map_err(|_| {
        error(
            "requirement_missing",
            "local native executable cannot be retained",
        )
    })?;
    if !platform.matches(&bytes) {
        return Err(error(
            "requirement_missing",
            "local native executable does not match the target platform; stage checksummed release artifacts",
        ));
    }
    Ok(Artifact {
        sha256: hash(&bytes),
        bytes,
        source: executable.to_owned(),
    })
}

pub fn artifact_directories(home: &Path, executable: &Path) -> Vec<PathBuf> {
    let mut directories = vec![home.join("artifacts")];
    if let Some(parent) = executable.parent() {
        directories.push(parent.to_owned());
        for ancestor in parent.ancestors() {
            if ancestor.file_name().is_some_and(|name| name == "target") {
                directories.push(ancestor.join("release-artifacts"));
                for platform in [
                    "aarch64-apple-darwin",
                    "x86_64-apple-darwin",
                    "aarch64-unknown-linux-gnu",
                    "x86_64-unknown-linux-gnu",
                ] {
                    directories.push(
                        ancestor
                            .join("release-artifacts")
                            .join(platform)
                            .join("release"),
                    );
                    directories.push(ancestor.join(platform).join("release"));
                }
                break;
            }
        }
    }
    directories
}

pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub trait Runner: Send + Sync {
    fn run(&self, route: &SshRoute, command: &str, input: &[u8]) -> Result<Vec<u8>, ErrorRecord>;
}

pub struct NativeRunner;

impl Runner for NativeRunner {
    fn run(&self, route: &SshRoute, command: &str, input: &[u8]) -> Result<Vec<u8>, ErrorRecord> {
        if std::env::var("AIRSHIP_TEST_NO_SERVICES").as_deref() == Ok("1") {
            return Err(error(
                "invalid_value",
                "deployment tests require an injected SSH runner",
            ));
        }
        if !route.executable.is_absolute() || !crate::doctor::ssh::valid_alias(&route.alias) {
            return Err(error("invalid_value", "invalid deployment SSH route"));
        }
        let mut child = Command::new(&route.executable)
            .args(&route.options)
            .args([
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "ConnectTimeout=10",
                "--",
                &route.alias,
                command,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| error("unreachable", "deployment SSH could not start"))?;
        let result = (|| -> io::Result<Vec<u8>> {
            let mut stdin = child.stdin.take();
            let mut stdout = child
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("missing SSH output"))?;
            for fd in [
                stdin.as_ref().map(std::os::fd::AsFd::as_fd),
                Some(std::os::fd::AsFd::as_fd(&stdout)),
            ]
            .into_iter()
            .flatten()
            {
                let flags = fcntl(fd, FcntlArg::F_GETFL).map_err(io::Error::other)?;
                fcntl(
                    fd,
                    FcntlArg::F_SETFL(OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK),
                )
                .map_err(io::Error::other)?;
            }
            let deadline = Instant::now() + Duration::from_secs(120);
            let mut written = 0;
            let mut output = Vec::new();
            let mut eof = false;
            loop {
                if let Some(pipe) = stdin.as_mut() {
                    if written == input.len() {
                        stdin.take();
                    } else {
                        match pipe.write(&input[written..]) {
                            Ok(0) => return Err(io::Error::other("SSH input closed")),
                            Ok(count) => written += count,
                            Err(failure)
                                if [io::ErrorKind::WouldBlock, io::ErrorKind::Interrupted]
                                    .contains(&failure.kind()) => {}
                            Err(failure) => return Err(failure),
                        }
                    }
                }
                let mut buffer = [0; 8192];
                match stdout.read(&mut buffer) {
                    Ok(0) => eof = true,
                    Ok(count) => output.extend_from_slice(&buffer[..count]),
                    Err(failure)
                        if [io::ErrorKind::WouldBlock, io::ErrorKind::Interrupted]
                            .contains(&failure.kind()) => {}
                    Err(failure) => return Err(failure),
                }
                if output.len() > 1024 * 1024 {
                    return Err(io::Error::other("SSH output exceeds limit"));
                }
                if eof && let Some(status) = child.try_wait()? {
                    return if status.success() && written == input.len() {
                        Ok(output)
                    } else {
                        Err(io::Error::other("SSH deployment failed"))
                    };
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "SSH deployment deadline",
                    ));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        })();
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result.map_err(|_| {
            error(
                "unreachable",
                "SSH deployment failed or exceeded its deadline",
            )
        })
    }
}

pub struct Target {
    pub platform: Platform,
    pub home: String,
}

pub fn discover(
    runner: &dyn Runner,
    route: &SshRoute,
    pinned_home: Option<&str>,
) -> Result<Target, ErrorRecord> {
    let home = pinned_home
        .map(quote)
        .unwrap_or_else(|| "\"$HOME/.airship\"".into());
    let output = runner.run(
        route,
        &format!("printf '%s\\n' \"$(uname -s)\" \"$(uname -m)\" {home}"),
        &[],
    )?;
    let text = std::str::from_utf8(&output)
        .map_err(|_| error("unreachable", "invalid remote platform response"))?;
    let lines = text.lines().collect::<Vec<_>>();
    if lines.len() != 3
        || !Path::new(lines[2]).is_absolute()
        || lines[2].contains(['\0', '\r'])
        || Path::new(lines[2])
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(error("unreachable", "invalid remote home response"));
    }
    Ok(Target {
        platform: Platform::parse(lines[0], lines[1])?,
        home: lines[2].into(),
    })
}

pub fn copy(
    runner: &dyn Runner,
    route: &SshRoute,
    target: &Target,
    artifact: &Artifact,
) -> Result<(), ErrorRecord> {
    if hash(&artifact.bytes) != artifact.sha256 || !target.platform.matches(&artifact.bytes) {
        return Err(error(
            "requirement_missing",
            "retained deployment artifact failed verification",
        ));
    }
    let home = quote(&target.home);
    let nonce = crate::operations::random_hex(12)
        .map_err(|_| error("internal", "deployment nonce failed"))?;
    let command = format!(
        "set -eu; umask 077; h={home}; test ! -L \"$h\"; if [ -e \"$h\" ]; then test -d \"$h\" && test -O \"$h\"; else mkdir -m 700 \"$h\"; fi; test ! -L \"$h/bin\"; mkdir -p \"$h/bin\"; test -O \"$h/bin\"; if [ -f \"$h/bin/airship\" ] && [ ! -L \"$h/bin/airship\" ]; then if command -v shasum >/dev/null 2>&1; then old=$(shasum -a 256 \"$h/bin/airship\"); else old=$(sha256sum \"$h/bin/airship\"); fi; if [ \"${{old%% *}}\" = {expected} ]; then cat >/dev/null; exit 0; fi; fi; test ! -S \"$h/run/service.sock\"; test ! -e \"$h/config.json\"; test ! -e \"$h/host.json\"; test ! -e \"$h/state/control.sqlite3\"; p=\"$h/bin/.deploy-{nonce}\"; trap 'rm -f \"$p\"' EXIT HUP INT TERM; (set -C; cat > \"$p\"); if command -v shasum >/dev/null 2>&1; then sum=$(shasum -a 256 \"$p\"); else sum=$(sha256sum \"$p\"); fi; test \"${{sum%% *}}\" = {}; chmod 700 \"$p\"; mv -f \"$p\" \"$h/bin/airship\"; trap - EXIT HUP INT TERM",
        quote(&artifact.sha256),
        expected = quote(&artifact.sha256)
    );
    runner.run(route, &command, &artifact.bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::Mutex};

    fn elf() -> Vec<u8> {
        let mut bytes = vec![0; 64];
        bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
        bytes[18] = 62;
        bytes
    }

    #[test]
    fn release_resolution_requires_exact_unique_checksum_and_platform()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-artifact-{}",
            crate::operations::random_hex(12)?
        ));
        fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let bytes = elf();
            fs::write(root.join("airship-linux-x86_64"), &bytes)?;
            assert!(resolve(Platform::LinuxIntel, std::slice::from_ref(&root)).is_err());
            fs::write(
                root.join("SHA256SUMS"),
                format!("{}  airship-linux-x86_64\n", hash(&bytes)),
            )?;
            assert_eq!(
                resolve(Platform::LinuxIntel, std::slice::from_ref(&root))
                    .map_err(|e| io::Error::other(e.message))?
                    .bytes,
                bytes
            );
            fs::write(root.join("airship-linux-x86_64"), b"changed")?;
            assert!(resolve(Platform::LinuxIntel, std::slice::from_ref(&root)).is_err());
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }

    struct Fixture(Mutex<Vec<(String, Vec<u8>)>>);
    impl Runner for Fixture {
        fn run(&self, _: &SshRoute, command: &str, input: &[u8]) -> Result<Vec<u8>, ErrorRecord> {
            self.0
                .lock()
                .map_err(|_| error("internal", "fixture lock"))?
                .push((command.into(), input.into()));
            if input.is_empty() {
                Ok(b"Linux\nx86_64\n/fixture/it's home\n".to_vec())
            } else {
                Ok(Vec::new())
            }
        }
    }

    #[test]
    fn injected_copy_uses_retained_bytes_and_quotes_home() -> Result<(), ErrorRecord> {
        let runner = Fixture(Mutex::new(Vec::new()));
        let route = SshRoute {
            executable: "/fixture/ssh".into(),
            alias: "box-b".into(),
            options: Vec::new(),
            binary: "unused".into(),
        };
        let target = discover(&runner, &route, None)?;
        let artifact = Artifact {
            bytes: elf(),
            sha256: hash(&elf()),
            source: "/fixture/artifact".into(),
        };
        copy(&runner, &route, &target, &artifact)?;
        let calls = runner
            .0
            .lock()
            .map_err(|_| error("internal", "fixture lock"))?;
        assert!(calls[1].0.contains("'/fixture/it'\\''s home'"));
        assert_eq!(calls[1].1, artifact.bytes);
        assert!(calls[1].0.contains(&artifact.sha256));
        Ok(())
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bootstrap {
    pub schema: String,
    pub home: String,
    pub document: serde_json::Value,
    pub controller: crate::transport::Enrollment,
    pub peers: Vec<crate::transport::Enrollment>,
}

impl Bootstrap {
    pub fn validate(&self, home: &Path) -> Result<&str, ErrorRecord> {
        let document = &self.document;
        let id = document["self"]
            .as_str()
            .filter(|id| crate::config::valid_id(id))
            .ok_or_else(|| error("config_invalid", "bootstrap target identity is invalid"))?;
        if self.schema != "airship/bootstrap/v1"
            || Path::new(&self.home) != home
            || document["schema"] != "airship/host/v1"
            || document["controller"] != self.controller.endpoint.identity.host
            || id == self.controller.endpoint.identity.host
            || document["publication"]["generation"] != self.controller.endpoint.generation
            || document["publication"]["revision"]
                .as_u64()
                .is_none_or(|revision| revision == 0)
            || document["host"]["permissions"]["mode"]
                .as_str()
                .unwrap_or("ask")
                != "ask"
            || !Path::new(&self.controller.endpoint.identity.home).is_absolute()
            || !crate::config::valid_id(&self.controller.endpoint.identity.host)
            || document["inventory"]
                .get(&self.controller.endpoint.identity.host)
                .is_none()
            || self.peers.iter().any(|peer| {
                !Path::new(&peer.endpoint.identity.home).is_absolute()
                    || peer.endpoint.generation.is_empty()
                    || document["inventory"]
                        .get(&peer.endpoint.identity.host)
                        .is_none()
            })
            || self.peers.len() > 64
            || document["digest"]
                != crate::config::document::digest(
                    &serde_json::json!({"host":document["host"],"inventory":document["inventory"],"settings":document["settings"]}),
                )?
        {
            return Err(error(
                "delegation_invalid",
                "bootstrap identity, publication or permission scope is invalid",
            ));
        }
        let mut resolved = document["settings"].clone();
        if !resolved.is_object()
            || !document["inventory"].is_object()
            || !document["host"].is_object()
        {
            return Err(error(
                "config_invalid",
                "invalid bootstrap document sections",
            ));
        }
        resolved["self"] = document["self"].clone();
        resolved["hosts"] = document["inventory"].clone();
        for host in resolved["hosts"]
            .as_object_mut()
            .into_iter()
            .flat_map(|hosts| hosts.values_mut())
        {
            if let Some(mode) = host.get("permission_mode").cloned() {
                host.as_object_mut()
                    .map(|host| host.remove("permission_mode"));
                host["permissions"] = serde_json::json!({"mode":mode});
            }
        }
        resolved["hosts"][id] = document["host"].clone();
        crate::config::document::validate(&resolved)?;
        if serde_json::to_vec(self)
            .map_err(|_| error("config_invalid", "invalid bootstrap payload"))?
            .len()
            > 1024 * 1024
        {
            return Err(error("invalid_value", "bootstrap payload exceeds limit"));
        }
        Ok(id)
    }
}

pub fn bootstrap(
    runner: &dyn Runner,
    route: &SshRoute,
    target: &Target,
    payload: &Bootstrap,
) -> Result<crate::transport::Enrollment, ErrorRecord> {
    payload.validate(Path::new(&target.home))?;
    let command = format!(
        "PATH=\"$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\"; export PATH; AIRSHIP_HOME={} {} init --host-mode --json",
        quote(&target.home),
        quote(&format!("{}/bin/airship", target.home))
    );
    let output = runner.run(
        route,
        &command,
        &serde_json::to_vec(payload).map_err(|_| error("internal", "bootstrap encoding failed"))?,
    )?;
    let envelope: airship_protocol::public::Envelope = serde_json::from_slice(&output)
        .map_err(|_| error("unreachable", "invalid bootstrap response"))?;
    if !envelope.ok {
        return Err(envelope
            .error
            .unwrap_or_else(|| error("delegation_invalid", "bootstrap omitted its failure")));
    }
    let enrollment: crate::transport::Enrollment =
        serde_json::from_value(envelope.data["enrollment"].clone())
            .map_err(|_| error("delegation_invalid", "bootstrap omitted its identity"))?;
    if enrollment.endpoint.identity.host != payload.document["self"]
        || enrollment.endpoint.identity.home != target.home
        || envelope.command != "init"
        || envelope.schema != airship_protocol::SCHEMA
    {
        return Err(error(
            "delegation_invalid",
            "bootstrap response identity mismatch",
        ));
    }
    Ok(enrollment)
}

pub struct Intent {
    pub authorization: crate::operations::Authorization,
    pub generation: String,
    pub key: crate::operations::RequestKey,
    pub host: String,
    pub alias: String,
    pub artifact: String,
    pub bootstrap: Bootstrap,
    pub proposal: Option<(String, u64)>,
}

pub struct Finished {
    pub authorization: crate::operations::Authorization,
    pub operation: String,
    pub result: serde_json::Value,
    pub succeeded: bool,
}

pub(crate) fn intent(
    connection: &mut rusqlite::Connection,
    request: Intent,
    now: u64,
) -> crate::storage::Result<serde_json::Value> {
    use crate::{
        operations::{InspectionScope, random_hex},
        storage::{self, db, unsigned},
    };
    use rusqlite::{OptionalExtension, TransactionBehavior, params};
    if !matches!(
        request.authorization.inspect,
        InspectionScope::External | InspectionScope::Operator
    ) {
        return Err(storage::Error::Refused);
    }
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (generation, policy): (String, u64) = tx.query_row(
        "SELECT generation,policy_revision FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?)),
    )?;
    if generation != request.generation || policy != request.authorization.policy_revision {
        return Err(storage::Error::RevisionChanged);
    }
    request.key.validate(now)?;
    if let Some((decision, expected)) = &request.proposal {
        let current: Option<(String,u64,String)> = tx.query_row("SELECT d.status,d.revision,json_extract(a.content,'$.host_id') FROM decisions d JOIN decision_actions a ON a.decision=d.id WHERE d.id=?1",[decision],|row|Ok((row.get(0)?,unsigned(row,1)?,row.get(2)?))).optional()?;
        if current.as_ref().is_none_or(|(status, revision, host)| {
            status != "open" || revision != expected || host != &request.host
        }) {
            return Err(storage::Error::RevisionChanged);
        }
    }
    let previous: Option<(String, String, String)> = tx
        .query_row(
            "SELECT alias,home,bootstrap FROM host_deploy_intents WHERE host=?1",
            [&request.host],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let bootstrap = if let Some((alias, home, saved)) = previous {
        if alias != request.alias || home != request.bootstrap.home {
            return Err(storage::Error::Refused);
        }
        serde_json::from_str::<Bootstrap>(&saved)?
    } else {
        request.bootstrap
    };
    let payload = serde_json::to_vec(
        &serde_json::json!({"host":request.host,"alias":request.alias,"artifact":request.artifact,"bootstrap":bootstrap,"proposal":request.proposal}),
    )?;
    let previous: Option<(String,String,String,Option<String>)> = tx.query_row("SELECT id,principal_key,payload_hash,result FROM operations WHERE generation=?1 AND request_key=?2", params![generation,request.key.random], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?;
    if let Some((operation, principal, digest, result)) = previous {
        if principal != request.authorization.principal_key || digest != hash(&payload) {
            return Err(storage::Error::IdempotencyConflict("payload_or_principal"));
        }
        return Ok(
            serde_json::json!({"operation":operation,"bootstrap":bootstrap,"result":result.map(|result|serde_json::from_str::<serde_json::Value>(&result)).transpose()?}),
        );
    }
    let operation = format!("op-{}", random_hex(16)?);
    tx.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES(?1,?2,?3,?4,?5,?6,?7,'host deploy','running','unknown',1,?8,?8,?9)", params![generation,operation,request.key.random,db(request.key.issued_at)?,request.authorization.principal_key,hash(&payload),payload,db(now)?,db(policy)?])?;
    tx.execute("INSERT INTO host_deploy_intents(host,alias,home,bootstrap) VALUES(?1,?2,?3,?4) ON CONFLICT(host) DO NOTHING",params![request.host,request.alias,bootstrap.home,serde_json::to_string(&bootstrap)?])?;
    tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'host.deploy_intent',?2,1,'operator',?3,?4)", params![operation,request.host,serde_json::json!({"artifact":request.artifact}).to_string(),db(now)?])?;
    tx.commit()?;
    Ok(serde_json::json!({"operation":operation,"bootstrap":bootstrap,"result":null}))
}

pub(crate) fn finished(
    connection: &mut rusqlite::Connection,
    request: Finished,
    now: u64,
) -> crate::storage::Result<serde_json::Value> {
    use crate::{
        operations::InspectionScope,
        storage::{self, db, unsigned},
    };
    use rusqlite::{TransactionBehavior, params};
    if !matches!(
        request.authorization.inspect,
        InspectionScope::External | InspectionScope::Operator
    ) {
        return Err(storage::Error::Refused);
    }
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let policy = tx.query_row(
        "SELECT policy_revision FROM meta WHERE singleton=1",
        [],
        |row| unsigned(row, 0),
    )?;
    if policy != request.authorization.policy_revision {
        return Err(storage::Error::RevisionChanged);
    }
    let changed = tx.execute("UPDATE operations SET phase=?2,outcome=CASE WHEN ?2='succeeded' THEN 'confirmed' ELSE 'unknown' END,revision=revision+1,result=?3,updated_at=?4 WHERE id=?1 AND principal_key=?5 AND kind='host deploy' AND phase='running'",params![request.operation,if request.succeeded {"succeeded"} else {"failed"},request.result.to_string(),db(now)?,request.authorization.principal_key])?;
    if changed != 1 {
        return Err(storage::Error::RevisionChanged);
    }
    tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'host.deploy_finished',?1,2,'operator',?2,?3)",params![request.operation,serde_json::json!({"ok":request.succeeded}).to_string(),db(now)?])?;
    tx.commit()?;
    Ok(request.result)
}

#[cfg(test)]
mod enrollment_tests {
    use super::*;
    use crate::{
        config::document::Document,
        decisions::DecisionLimits,
        operations::{Authorization, InspectionScope, RequestKey},
        paths::Paths,
        storage::{Clock, DbReply, DbRequest, SystemClock, Writer},
        transport::{
            Enrollment, ServiceIdentity,
            inventory::{Reply, Request},
        },
    };
    use serde_json::json;
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        sync::Arc,
    };

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct Fixture {
        root: PathBuf,
        paths: Paths,
        payload: Bootstrap,
    }
    impl Fixture {
        fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let root = std::env::temp_dir().join(format!(
                "airship-enroll-{}",
                crate::operations::random_hex(12)?
            ));
            fs::DirBuilder::new().mode(0o700).create(&root)?;
            let uid = fs::metadata(&root)?.uid();
            let paths = Paths::resolve(&root.join("worker"), uid)?;
            let controller = ServiceIdentity::generate(
                &Paths::resolve(&root.join("controller"), uid)?,
                "box-a",
                "generation-a",
            )?;
            let document = Document {
                raw: json!({"self":"box-a","hosts":{"box-a":{},"box-b":{"ssh":"box-b"}}}),
                path: root.join("source.json"),
                controller: true,
                warnings: Vec::new(),
            };
            let mut document = document
                .host_document("box-b", SystemClock.now(), "fixture", paths.home())
                .map_err(|e| io::Error::other(e.message))?;
            document["publication"] = json!({"generation":"generation-a","revision":1});
            let payload = Bootstrap {
                schema: "airship/bootstrap/v1".into(),
                home: paths.home().to_string_lossy().into_owned(),
                document,
                controller: Enrollment {
                    endpoint: controller.endpoint().clone(),
                    certificate: controller.certificate(),
                },
                peers: Vec::new(),
            };
            Ok(Self {
                root,
                paths,
                payload,
            })
        }
        fn writer(&self) -> crate::storage::Result<Writer> {
            Writer::open(
                self.paths.clone(),
                "box-b".into(),
                Arc::new(SystemClock),
                DecisionLimits::default(),
            )
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn bootstrap_pins_exact_identity_and_retries_only_the_saved_document() -> TestResult {
        let fixture = Fixture::new()?;
        let writer = fixture.writer()?;
        let DbReply::Transport(Reply::Bootstrap {
            enrollment,
            authorization,
        }) = writer.submit_blocking(DbRequest::Transport(Request::Bootstrap(
            fixture.payload.clone(),
        )))?
        else {
            return Err("missing enrollment reply".into());
        };
        assert_eq!(enrollment.endpoint.identity.host, "box-b");
        assert_eq!(enrollment.endpoint.identity.home, fixture.payload.home);
        assert!(authorization.principal_key.starts_with("bootstrap:"));
        assert_eq!(
            fs::metadata(fixture.paths.home().join("identity/service.der"))?
                .permissions()
                .mode()
                & 0o077,
            0
        );
        let DbReply::Transport(Reply::Inventory(peers)) =
            writer.submit_blocking(DbRequest::Transport(Request::List))?
        else {
            return Err("missing inventory reply".into());
        };
        assert_eq!(peers.len(), 1);
        assert_eq!(
            peers[0].enrollment.certificate,
            fixture.payload.controller.certificate
        );
        let mut changed = fixture.payload.clone();
        changed.document["publication"]["revision"] = json!(2);
        assert!(
            writer
                .submit_blocking(DbRequest::Transport(Request::Bootstrap(changed)))
                .is_err()
        );
        drop(writer);
        let writer = fixture.writer()?;
        let DbReply::Transport(Reply::Bootstrap {
            enrollment: retried,
            ..
        }) = writer.submit_blocking(DbRequest::Transport(Request::Bootstrap(
            fixture.payload.clone(),
        )))?
        else {
            return Err("missing retried enrollment".into());
        };
        assert_eq!(retried.certificate, enrollment.certificate);
        assert_eq!(retried.endpoint, enrollment.endpoint);
        drop(writer);
        Ok(())
    }

    #[test]
    fn bootstrap_refuses_an_existing_controller_before_publishing_worker_state() -> TestResult {
        let fixture = Fixture::new()?;
        fs::write(
            fixture.paths.home().join("config.json"),
            b"{\"self\":\"box-b\",\"hosts\":{\"box-b\":{}}}",
        )?;
        let writer = fixture.writer()?;
        assert!(
            writer
                .submit_blocking(DbRequest::Transport(Request::Bootstrap(
                    fixture.payload.clone()
                )))
                .is_err()
        );
        assert!(!fixture.paths.home().join("host.json").exists());
        assert!(!fixture.paths.home().join("identity").exists());
        drop(writer);
        Ok(())
    }

    #[test]
    fn deployment_intent_retains_retry_binding_and_failed_external_outcomes() -> TestResult {
        let fixture = Fixture::new()?;
        let writer = fixture.writer()?;
        let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
            return Err("missing status".into());
        };
        let authorization = Authorization {
            principal_key: "external:box-b:fixture".into(),
            asker_key: "fixture".into(),
            policy_revision: 0,
            inspect: InspectionScope::External,
        };
        let key = RequestKey::generate(SystemClock.now())?;
        let make = |alias: &str| Intent {
            authorization: authorization.clone(),
            generation: status.cursor.generation.clone(),
            key: key.clone(),
            host: "box-c".into(),
            alias: alias.into(),
            artifact: "a".repeat(64),
            bootstrap: fixture.payload.clone(),
            proposal: None,
        };
        let mut denied = make("box-c");
        denied.proposal = Some(("missing-proposal".into(), 1));
        assert!(
            writer
                .submit_blocking(DbRequest::Transport(Request::DeployIntent(Box::new(
                    denied
                ))))
                .is_err()
        );
        let DbReply::Status(after) = writer.submit_blocking(DbRequest::ReadStatus)? else {
            return Err("missing status".into());
        };
        assert_eq!(after.cursor, status.cursor);
        let DbReply::Transport(Reply::Deployment(intent)) = writer.submit_blocking(
            DbRequest::Transport(Request::DeployIntent(Box::new(make("box-c")))),
        )?
        else {
            return Err("missing intent".into());
        };
        assert!(
            writer
                .submit_blocking(DbRequest::Transport(Request::DeployIntent(Box::new(make(
                    "other"
                )))))
                .is_err()
        );
        let operation = intent["operation"]
            .as_str()
            .ok_or("operation missing")?
            .to_owned();
        writer.submit_blocking(DbRequest::Transport(Request::DeployFinished(Finished {
            authorization: authorization.clone(),
            operation: operation.clone(),
            result: json!({"ok":false,"error":{"code":"unreachable"}}),
            succeeded: false,
        })))?;
        let DbReply::Transport(Reply::Deployment(retry)) = writer.submit_blocking(
            DbRequest::Transport(Request::DeployIntent(Box::new(make("box-c")))),
        )?
        else {
            return Err("missing retry".into());
        };
        assert_eq!(retry["operation"], operation);
        assert_eq!(retry["result"]["ok"], false);
        let mut operator = authorization;
        operator.inspect = InspectionScope::Operator;
        let DbReply::Operation(operation) = writer.submit_blocking(DbRequest::LookupOperation {
            authorization: operator,
            operation_id: operation,
        })?
        else {
            return Err("missing operation".into());
        };
        assert_eq!(operation.outcome, "unknown");
        drop(writer);
        Ok(())
    }
}

pub fn version(
    runner: &dyn Runner,
    route: &SshRoute,
    target: &Target,
) -> Result<String, ErrorRecord> {
    let command = format!(
        "AIRSHIP_HOME={} {} version --json",
        quote(&target.home),
        quote(&format!("{}/bin/airship", target.home))
    );
    let output = runner.run(route, &command, &[])?;
    let version = native_version_response(&output)?;
    if version != airship_protocol::VERSION {
        return Err(error(
            "version_skew",
            "native bootstrap artifact does not match this controller version",
        ));
    }
    Ok(version)
}

pub fn native_version_response(output: &[u8]) -> Result<String, ErrorRecord> {
    let envelope: airship_protocol::public::Envelope = serde_json::from_slice(output)
        .map_err(|_| error("version_skew", "native version response is invalid"))?;
    let version = envelope.data["version"]
        .as_str()
        .filter(|version| {
            !version.is_empty()
                && version.len() <= 128
                && version.bytes().all(|byte| byte.is_ascii_graphic())
        })
        .ok_or_else(|| {
            error(
                "version_skew",
                "native version response omitted its version",
            )
        })?;
    if !envelope.ok
        || envelope.command != "version"
        || envelope.schema != airship_protocol::SCHEMA
        || !envelope.data["python"].is_null()
        || envelope.data["zipapp"] != false
    {
        return Err(error(
            "version_skew",
            "native version response is incompatible",
        ));
    }
    Ok(version.into())
}

pub fn installed_digest(home: &Path) -> Result<String, ErrorRecord> {
    read(&home.join("bin/airship"), MAX_ARTIFACT)
        .map(|bytes| hash(&bytes))
        .map_err(|_| {
            error(
                "requirement_missing",
                "installed native executable cannot be inspected",
            )
        })
}

#[cfg(test)]
mod response_tests {
    use super::*;
    use airship_protocol::{
        ipc::{Endpoint, HostHome},
        public::Envelope,
    };
    use serde_json::json;

    struct Response(Vec<u8>);
    impl Runner for Response {
        fn run(&self, _: &SshRoute, command: &str, input: &[u8]) -> Result<Vec<u8>, ErrorRecord> {
            assert!(!command.contains("StrictHostKeyChecking=no"));
            if command.contains("init --host-mode") {
                let payload: Bootstrap = serde_json::from_slice(input)
                    .map_err(|_| error("internal", "fixture payload"))?;
                assert_eq!(payload.schema, "airship/bootstrap/v1");
            }
            Ok(self.0.clone())
        }
    }
    fn route() -> SshRoute {
        SshRoute {
            executable: "/fixture/ssh".into(),
            alias: "box-b".into(),
            options: Vec::new(),
            binary: String::new(),
        }
    }

    #[test]
    fn native_version_probe_checks_the_real_report_before_enrollment() -> Result<(), ErrorRecord> {
        let target = Target {
            platform: Platform::LinuxIntel,
            home: "/fixture/worker".into(),
        };
        let mut data = json!({"version":airship_protocol::VERSION,"python":null,"zipapp":false});
        let response = |data| {
            Response(
                serde_json::to_vec(&Envelope::success("version", "box-b", data))
                    .unwrap_or_default(),
            )
        };
        assert_eq!(
            version(&response(data.clone()), &route(), &target)?,
            airship_protocol::VERSION
        );
        data["version"] = json!("0.0.0");
        assert_eq!(
            version(&response(data.clone()), &route(), &target)
                .err()
                .map(|e| e.code),
            Some("version_skew".into())
        );
        data["version"] = json!(airship_protocol::VERSION);
        data["zipapp"] = json!(true);
        assert!(version(&response(data), &route(), &target).is_err());
        Ok(())
    }

    #[test]
    fn native_upgrade_version_accepts_release_changes_and_refuses_schema_changes()
    -> Result<(), ErrorRecord> {
        let mut report = Envelope::success(
            "version",
            "box-b",
            json!({"version":"9.1.0","python":null,"zipapp":false}),
        );
        let encode = |report: &Envelope| {
            serde_json::to_vec(report).map_err(|_| error("internal", "fixture encoding"))
        };
        assert_eq!(native_version_response(&encode(&report)?)?, "9.1.0");
        report.schema = "airship/v2".into();
        assert_eq!(
            native_version_response(&encode(&report)?)
                .err()
                .map(|e| e.code),
            Some("version_skew".into())
        );
        report.schema = airship_protocol::SCHEMA.into();
        report.data["python"] = json!("3");
        assert!(native_version_response(&encode(&report)?).is_err());
        Ok(())
    }

    #[test]
    fn bootstrap_response_must_bind_the_exact_target_home() -> Result<(), ErrorRecord> {
        let source = crate::config::document::Document {
            raw: json!({"self":"box-a","hosts":{"box-a":{},"box-b":{}}}),
            path: "/fixture/source.json".into(),
            controller: true,
            warnings: Vec::new(),
        };
        let mut document =
            source.host_document("box-b", 1, "fixture", Path::new("/fixture/worker"))?;
        document["publication"] = json!({"generation":"generation-a","revision":1});
        let payload = Bootstrap {
            schema: "airship/bootstrap/v1".into(),
            home: "/fixture/worker".into(),
            document,
            controller: crate::transport::Enrollment {
                endpoint: Endpoint {
                    identity: HostHome {
                        host: "box-a".into(),
                        home: "/fixture/controller".into(),
                    },
                    generation: "generation-a".into(),
                },
                certificate: vec![1],
            },
            peers: Vec::new(),
        };
        let peer = crate::transport::Enrollment {
            endpoint: Endpoint {
                identity: HostHome {
                    host: "box-b".into(),
                    home: "/fixture/wrong".into(),
                },
                generation: "generation-b".into(),
            },
            certificate: vec![2],
        };
        let output = serde_json::to_vec(&Envelope::success(
            "init",
            "box-b",
            json!({"enrollment":peer}),
        ))
        .map_err(|_| error("internal", "fixture response"))?;
        let failure = bootstrap(
            &Response(output),
            &route(),
            &Target {
                platform: Platform::LinuxIntel,
                home: payload.home.clone(),
            },
            &payload,
        )
        .err()
        .ok_or_else(|| error("internal", "unexpected bootstrap success"))?;
        assert_eq!(failure.code, "delegation_invalid");
        Ok(())
    }
}
