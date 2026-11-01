use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::safety::{Fixture, OwnedChild};

use airship_engine::host::process;
use process::{NativeProcessInspector, NativeStartIdentity, ProcessInspector, ProcessSnapshot};

#[cfg(target_os = "macos")]
#[path = "identity_forged.rs"]
mod forged;
#[path = "identity_replaced.rs"]
mod replaced;

fn require(condition: bool, message: &str) -> io::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}

fn start_key(start: &NativeStartIdentity) -> String {
    match start {
        NativeStartIdentity::LinuxTicks(ticks) => format!("ticks:{ticks}"),
        NativeStartIdentity::MacOs {
            seconds,
            microseconds,
        } => format!("time:{seconds}:{microseconds}"),
    }
}

fn guarded() -> io::Result<()> {
    require(
        std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() == Some(OsStr::new("1")),
        "identity probe missing service guard",
    )?;
    let mut input = String::new();
    require(
        io::stdin().read_to_string(&mut input)? == 0,
        "identity probe requires closed stdin",
    )?;
    #[cfg(target_os = "linux")]
    crate::safety::container::verify_boundary()?;
    Ok(())
}

pub fn run_suite() -> io::Result<()> {
    guarded()?;
    #[cfg(target_os = "macos")]
    forged::run()?;
    if std::env::var("AIRSHIP_IDENTITY_CASE").as_deref() == Ok("forged") {
        #[cfg(not(target_os = "macos"))]
        return Err(io::Error::other(
            "PENDING: executable string overwrite requires macOS",
        ));
        #[cfg(target_os = "macos")]
        return Ok(());
    }
    replaced::run()?;
    if std::env::var("AIRSHIP_IDENTITY_CASE").as_deref() == Ok("replaced") {
        return Ok(());
    }
    let executable = std::env::current_exe()?.canonicalize()?;
    let fixture = Fixture::new(&[])?;
    let receipt = fixture.root().join("home/.airship/identity.receipt");
    let status = fixture.run(
        executable.as_os_str(),
        &["identity-parent".into(), receipt.as_os_str().to_owned()],
        Duration::from_secs(30),
    )?;
    if status.success() {
        require(
            fs::read_to_string(&receipt)? == "kernel identity verified",
            "identity receipt missing",
        )?;
        fixture.cleanup()?;
        println!(
            "caller-platform native self/parent and PID 1 passed ({})",
            std::env::consts::OS
        );
    } else {
        for entry in fs::read_dir(fixture.root())? {
            let entry = entry?;
            if entry.file_name().to_str().is_some_and(|name| {
                (name.starts_with("stderr-") || name.starts_with("stdout-"))
                    && name.ends_with(".log")
            }) {
                eprint!("{}", fs::read_to_string(entry.path())?);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        socket_admission()?;
        crate::safety::container::run_identity()?;
    }
    require(
        status.success(),
        "native identity fixture failed; inspect retained evidence",
    )?;
    Ok(())
}

pub fn parent(receipt: &str) -> io::Result<()> {
    guarded()?;
    let own = NativeProcessInspector.inspect(std::process::id())?;
    let executable = std::env::current_exe()?.canonicalize()?;
    let mut command = Command::new(executable);
    command
        .env_clear()
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    for key in [
        "HOME",
        "AIRSHIP_HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_DIRS",
        "XDG_DATA_DIRS",
        "TMUX_TMPDIR",
        "TMPDIR",
        "TMP",
        "TEMP",
        "PATH",
        "LANG",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command.args([
        "identity-probe",
        receipt,
        &own.identity.pid.to_string(),
        &own.identity.boot_id,
        &start_key(&own.identity.start),
        &own.identity.uid.to_string(),
    ]);
    let mut child = OwnedChild::spawn(&mut command)?;
    require(
        child.wait(Duration::from_secs(20))?.success(),
        "native identity child failed",
    )
}

pub fn probe(args: &[String]) -> io::Result<()> {
    guarded()?;
    #[cfg(target_os = "macos")]
    if args.first().is_some_and(|arg| arg == "--forged") {
        return forged::probe(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "--replaced") {
        return replaced::probe(&args[1..]);
    }
    if args.first().is_some_and(|arg| arg == "--replaced-child") {
        return replaced::child(&args[1..]);
    }
    require(args.len() == 5, "invalid identity probe arguments")?;
    let expected_parent: u32 = args[1].parse().map_err(io::Error::other)?;
    let inspector = NativeProcessInspector;
    let own = inspector.inspect(std::process::id())?;
    let parent = inspector.inspect(expected_parent)?;
    require(
        own.parent_pid == expected_parent,
        "kernel parent PID mismatch",
    )?;
    require(
        parent.identity.boot_id == args[2]
            && start_key(&parent.identity.start) == args[3]
            && parent.identity.uid.to_string() == args[4],
        "kernel parent start/boot/UID mismatch",
    )?;
    require(
        own.identity.boot_id == parent.identity.boot_id,
        "kernel boot identity mismatch",
    )?;
    require(
        own.executable == Some(std::env::current_exe()?.canonicalize()?),
        "kernel self executable mismatch",
    )?;
    for snapshot in [&own, &parent] {
        kernel_values(snapshot)?;
        require(
            inspector.inspect(snapshot.identity.pid)? == *snapshot,
            "native identity changed",
        )?;
    }
    println!("caller-platform contained self/parent kernel values passed");
    #[cfg(target_os = "macos")]
    {
        use airship_engine::identity::{Coverage, PeerCredentials, inspect_ancestry};
        let evidence = inspect_ancestry(
            PeerCredentials {
                uid: own.identity.uid,
                gid: own.gid,
                pid: Some(own.identity.pid),
            },
            &inspector,
        );
        if evidence.coverage != Coverage::Complete {
            if let Some(last) = evidence.ancestry.last() {
                match inspector.inspect_boundary(last.parent_pid) {
                    Ok(boundary) => eprintln!(
                        "next boundary record pid={} uid={} parent={}",
                        boundary.identity.pid, boundary.identity.uid, boundary.parent_pid
                    ),
                    Err(error) => eprintln!("next boundary record unavailable: {error}"),
                }
            }
            return Err(io::Error::other("native ancestry through PID 1 incomplete"));
        }
        let boundary = evidence
            .boundary
            .as_ref()
            .ok_or_else(|| io::Error::other("native PID 1 missing"))?;
        require(
            boundary.identity.pid == 1,
            "native ancestry did not reach PID 1",
        )?;
        require(
            inspector.inspect_boundary(boundary.identity.pid)? == *boundary,
            "native boundary changed",
        )?;
        for record in evidence
            .other_accounts
            .iter()
            .chain(evidence.boundary.iter())
        {
            let path = libproc::proc_pid::pidpath(record.identity.pid as i32).map_err(|error| {
                io::Error::other(format!(
                    "public ancestor pidpath denied for {}: {error}",
                    record.identity.pid
                ))
            })?;
            require(
                record.executable.as_deref() == Some(Path::new(&path)),
                "public ancestor executable changed",
            )?;
            require(
                inspector.inspect_boundary(record.identity.pid)? == *record,
                "public ancestor record changed",
            )?;
        }
        require(
            evidence.ancestry.len() >= 3 && evidence.ancestry.get(1) == Some(&parent),
            "macOS native ancestry lost parent",
        )?;
        for snapshot in &evidence.ancestry {
            kernel_values(snapshot)?;
        }
        println!("caller-platform macOS complete kernel ancestry through PID 1 passed");
    }
    #[cfg(target_os = "linux")]
    {
        let boundary = inspector.inspect_boundary(parent.parent_pid)?;
        require(
            boundary.identity.pid == 1,
            "Linux fixture did not reach PID 1",
        )?;
        kernel_boundary_values(&boundary)?;
        require(
            inspector.inspect_boundary(boundary.identity.pid)? == boundary,
            "Linux boundary changed",
        )?;
        println!("caller-platform Linux kernel PID 1 passed");
    }
    let receipt = Path::new(&args[0]);
    let home = std::env::var_os("AIRSHIP_HOME")
        .ok_or_else(|| io::Error::other("identity fixture home missing"))?;
    require(
        receipt.parent() == Some(Path::new(&home)),
        "identity receipt escaped fixture",
    )?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(receipt)?
        .write_all(b"kernel identity verified")
}

#[cfg(target_os = "macos")]
fn kernel_values(snapshot: &ProcessSnapshot) -> io::Result<()> {
    use libproc::{
        bsd_info::BSDInfo,
        proc_pid::{pidinfo, pidpath},
    };
    let pid = i32::try_from(snapshot.identity.pid).map_err(io::Error::other)?;
    let native = pidinfo::<BSDInfo>(pid, 0).map_err(io::Error::other)?;
    let boundary = NativeProcessInspector.inspect_boundary(snapshot.identity.pid)?;
    let command: Vec<u8> = native
        .pbi_comm
        .iter()
        .map(|byte| *byte as u8)
        .take_while(|byte| *byte != 0)
        .collect();
    require(
        boundary.identity == process::PublicProcessIdentity::from(&snapshot.identity)
            && boundary.parent_pid == snapshot.parent_pid
            && boundary.command.as_bytes().get(..command.len()) == Some(command.as_slice())
            && (command.len() == 15 || command.len() == boundary.command.len())
            && boundary.command.len() <= 16,
        "kinfo_proc ABI does not match libproc",
    )?;
    require(
        snapshot.identity.uid == native.pbi_uid
            && snapshot.gid == native.pbi_gid
            && snapshot.parent_pid == native.pbi_ppid
            && snapshot.identity.start
                == NativeStartIdentity::MacOs {
                    seconds: native.pbi_start_tvsec,
                    microseconds: native.pbi_start_tvusec,
                }
            && snapshot.executable.as_deref()
                == Some(Path::new(&pidpath(pid).map_err(io::Error::other)?)),
        "libproc kernel values mismatch",
    )
}

#[cfg(target_os = "linux")]
fn kernel_values(snapshot: &ProcessSnapshot) -> io::Result<()> {
    let boundary = NativeProcessInspector.inspect_boundary(snapshot.identity.pid)?;
    let start_ticks = kernel_boundary_values(&boundary)?;
    let base = format!("/proc/{}", snapshot.identity.pid);
    let status = fs::read_to_string(format!("{base}/status"))?;
    let gid: u32 = status
        .lines()
        .find_map(|line| line.strip_prefix("Gid:"))
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or_else(|| io::Error::other("missing kernel group field"))?
        .parse()
        .map_err(io::Error::other)?;
    require(
        boundary.identity == process::PublicProcessIdentity::from(&snapshot.identity)
            && boundary.parent_pid == snapshot.parent_pid
            && snapshot.identity.start == NativeStartIdentity::LinuxTicks(start_ticks)
            && snapshot.gid == gid
            && snapshot.executable == Some(fs::read_link(format!("{base}/exe"))?),
        "proc kernel values mismatch",
    )
}

#[cfg(target_os = "linux")]
fn kernel_boundary_values(boundary: &process::BoundaryProcess) -> io::Result<u64> {
    let base = format!("/proc/{}", boundary.identity.pid);
    let stat = fs::read_to_string(format!("{base}/stat"))?;
    let fields: Vec<_> = stat
        .rsplit_once(')')
        .ok_or_else(|| io::Error::other("invalid kernel stat"))?
        .1
        .split_whitespace()
        .collect();
    let number = |index: usize| -> io::Result<u64> {
        fields
            .get(index)
            .ok_or_else(|| io::Error::other("missing kernel stat field"))?
            .parse()
            .map_err(io::Error::other)
    };
    let status = fs::read_to_string(format!("{base}/status"))?;
    let uid: u32 = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or_else(|| io::Error::other("missing kernel account field"))?
        .parse()
        .map_err(io::Error::other)?;
    let command = fs::read_to_string(format!("{base}/comm"))?;
    require(
        boundary.parent_pid as u64 == number(1)?
            && boundary.identity.uid == uid
            && Some(boundary.command.as_str()) == command.strip_suffix('\n')
            && boundary.identity.boot_id
                == fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim(),
        "proc boundary values mismatch",
    )?;
    number(19)
}

#[cfg(target_os = "macos")]
fn socket_admission() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let executable = std::env::current_exe()?.canonicalize()?;
    let directory = executable
        .parent()
        .ok_or_else(|| io::Error::other("missing target directory"))?
        .join("deps");
    let mut candidates = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("airship_engine-") && !name.contains('.'))
            && path.is_file()
            && path.metadata()?.permissions().mode() & 0o111 != 0
        {
            candidates.push((path.metadata()?.modified()?, path));
        }
    }
    candidates.sort();
    let (_, binary) = candidates.last().ok_or_else(|| io::Error::other(
        "PENDING: build engine tests with cargo test --locked --workspace --no-run before test-identity",
    ))?;
    let fixture = Fixture::new(std::slice::from_ref(binary))?;
    fs::write(
        fixture.root().join("home/.airship/identity-contained"),
        b"socket admission",
    )?;
    let status = fixture.run(
        binary.as_os_str(),
        &[
            "--ignored".into(),
            "--exact".into(),
            "identity::tests::native_socket_admission".into(),
            "--nocapture".into(),
        ],
        Duration::from_secs(20),
    )?;
    for entry in fs::read_dir(fixture.root())? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(|name| {
            (name.starts_with("stdout-") || name.starts_with("stderr-")) && name.ends_with(".log")
        }) {
            print!("{}", fs::read_to_string(entry.path())?);
        }
    }
    require(
        status.success(),
        "native socket admission failed; fixture retained",
    )?;
    require(
        fs::read(fixture.root().join("home/.airship/peer.receipt"))?
            == b"kernel peer admission verified",
        "native socket admission receipt missing",
    )?;
    fixture.cleanup()?;
    println!(
        "caller-platform native socket peer PID/UID/GID/start and managed/external admission passed"
    );
    Ok(())
}
