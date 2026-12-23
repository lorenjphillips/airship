use super::*;
use crate::host::{
    process::{NativeProcessInspector, ProcessInspector},
    tmux::{Client, Hosting, Socket},
};
use std::{
    collections::BTreeMap,
    os::unix::fs::{MetadataExt, PermissionsExt},
};

const MISSING: &str = "the tmux program is missing";

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    root: PathBuf,
    paths: Paths,
    server: ManagedServer,
}
impl Fixture {
    fn new() -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let name = format!("airship-record-{}", crate::operations::random_hex(6)?);
        let root = std::env::temp_dir().join(name);
        fs::create_dir(&root)?;
        let paths = Paths::resolve(&root.join("home"), fs::metadata(&root)?.uid())?;
        let tmux = root.join("tmux");
        fs::write(&tmux, "#!/bin/sh\ncat \"$0.says\" >&2\nexit 1\n")?;
        fs::set_permissions(&tmux, fs::Permissions::from_mode(0o700))?;
        let socket = Socket::Path(root.join("tmux.sock"));
        let environment = BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]);
        let server = Client::new(tmux, socket, environment)?
            .managed(Hosting::Unregistered)
            .with_supervisors(paths.clone());
        Ok(Self {
            root,
            paths,
            server,
        })
    }
    fn record(&self, text: &str) -> io::Result<PathBuf> {
        let socket = self.paths.home().join("run/0123456789abcdef01234567");
        fs::write(&socket, "")?;
        fs::write(socket.with_extension(RECORD), text)?;
        Ok(socket)
    }
    fn clean(&self) -> io::Result<Option<String>> {
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        runtime.block_on(remove_abandoned(&self.server, &self.paths));
        Ok(cleanup_failure(&self.server))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_record_is_kept_until_its_terminal_server_is_known_to_be_gone() -> TestResult {
    let fixture = Fixture::new()?;
    let alive = NativeProcessInspector
        .inspect_metadata(std::process::id())?
        .identity;
    let mut dead = alive.clone();
    dead.boot_id = "earlier-boot".into();
    let launch = r#"{"session":"probe-fixture","launch":"fixture"}"#;
    for (says, process, kept) in [
        (
            "error connecting to /s (Connection reset by peer)",
            Some(&dead),
            true,
        ),
        ("no server running on /s", Some(&alive), true),
        ("no server running on /s", Some(&dead), false),
        (
            "error connecting to /s (No such file or directory)",
            Some(&dead),
            false,
        ),
        (
            "error connecting to /s (No such file or directory)",
            None,
            true,
        ),
        ("no server running on /s", None, false),
        (MISSING, Some(&dead), true),
        (MISSING, None, true),
    ] {
        if says == MISSING {
            absent(&fixture.root.join("tmux"))?;
        }
        fs::write(fixture.root.join("tmux.says"), says)?;
        let mut text = format!("{launch}\n");
        if let Some(process) = process {
            text += &format!("{}\n", serde_json::to_string(process)?);
        }
        let socket = fixture.record(&text)?;
        let failure = fixture.clean()?;
        assert_eq!(failure.is_some(), kept, "{says}: {failure:?}");
        assert_eq!(socket.with_extension(RECORD).exists(), kept, "{says}");
        assert_eq!(socket.exists(), kept, "{says}");
    }
    Ok(())
}

#[test]
fn a_record_that_cannot_be_read_is_removed_and_reported_once() -> TestResult {
    let fixture = Fixture::new()?;
    for (text, reported) in [
        ("", false),
        (r#"{"session":"probe-fix"#, false),
        ("{\"session\":7}\n", true),
    ] {
        let socket = fixture.record(text)?;
        assert_eq!(fixture.clean()?.is_some(), reported, "{text}");
        assert!(!socket.exists() && !socket.with_extension(RECORD).exists());
        assert_eq!(fixture.clean()?, None);
    }
    Ok(())
}
