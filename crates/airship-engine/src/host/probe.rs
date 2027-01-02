mod session;

use super::{
    process::{NativeProcessInspector, ProcessIdentity, ProcessInspector},
    tmux::{ManagedServer, OwnedPane},
};
use crate::paths::Paths;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
pub(super) use session::Cleanup;
use session::Session;
pub use session::{abandoned, cleanup_failure, remove_abandoned};
use std::{
    collections::BTreeMap,
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::mpsc,
};

const FRAME_LIMIT: usize = 128 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub timeout_ms: u64,
    pub byte_limit: usize,
    pub terminal: bool,
    #[serde(default)]
    pub code_pipe: bool,
    #[serde(default)]
    pub read_environment: Vec<String>,
    #[serde(default)]
    pub input: Option<ProbeInput>,
    #[serde(default)]
    pub keep_tail: bool,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeInput {
    pub text: String,
    pub reply_ids: Vec<u64>,
}

struct Replies<W> {
    pipe: Option<W>,
    pending: Vec<u64>,
    line: Vec<u8>,
}

impl<W> Replies<W> {
    fn new(pipe: Option<W>, pending: Vec<u64>) -> Self {
        Self {
            pipe: pipe.filter(|_| !pending.is_empty()),
            pending,
            line: Vec::new(),
        }
    }

    fn observe(&mut self, stdout: &[u8]) {
        for part in stdout.split_inclusive(|byte| *byte == b'\n') {
            if self.pipe.is_none() {
                break;
            }
            self.line.extend_from_slice(part);
            if part.ends_with(b"\n") {
                if let Ok(frame) = serde_json::from_slice::<serde_json::Value>(&self.line)
                    && frame.get("method").is_none()
                    && (frame.get("result").is_some() || frame.get("error").is_some())
                    && let Some(id) = frame["id"].as_u64()
                {
                    self.pending.retain(|pending| *pending != id);
                    if self.pending.is_empty() {
                        self.pipe = None;
                    }
                }
                self.line.clear();
            }
        }
    }
}

impl Spec {
    pub fn validate(&self) -> io::Result<()> {
        if (self.argv.is_empty() && self.read_environment.is_empty())
            || (self.code_pipe && (self.terminal || self.input.is_some()))
            || self.read_environment.len() > 6
            || self.read_environment.iter().any(|key| {
                ![
                    "HOME",
                    "PATH",
                    "CODEX_HOME",
                    "CLAUDE_CONFIG_DIR",
                    "GEMINI_HOME",
                    "ANTHROPIC_MODEL",
                ]
                .contains(&key.as_str())
            })
            || self.input.as_ref().is_some_and(|input| {
                input.text.len() > 65536
                    || input.text.contains('\0')
                    || input.reply_ids.len() > 64
                    || (!input.reply_ids.is_empty() && self.keep_tail)
            })
            || self.argv.len() > 64
            || self
                .argv
                .iter()
                .any(|arg| arg.len() > 8192 || arg.contains('\0'))
            || !self.cwd.is_absolute()
            || !(1..=600000).contains(&self.timeout_ms)
            || self.byte_limit == 0
            || self.byte_limit > 2 * 1024 * 1024
            || self.environment.iter().any(|(key, value)| {
                ![
                    "BROWSER",
                    "AIRSHIP_TEST_NO_SERVICES",
                    "CODEX_HOME",
                    "CLAUDE_CONFIG_DIR",
                    "GEMINI_HOME",
                    "AGY_CLI_DISABLE_AUTO_UPDATE",
                    "AGY_ACP_FORCE_FILE_STORAGE",
                ]
                .contains(&key.as_str())
                    || value.len() > 4096
                    || value.contains('\0')
            })
        {
            return Err(invalid());
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Output { stdout: Vec<u8>, stderr: Vec<u8> },
    Complete { exit: Option<i32>, timed_out: bool },
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Input {
    Code { text: String },
    Cancel,
}

pub struct Helper {
    stream: UnixStream,
    session: Session,
    owned: OwnedPane,
    received: usize,
    buffer: Vec<u8>,
    limit: Option<usize>,
    deadline: Instant,
}
impl Helper {
    pub async fn open_login(
        server: ManagedServer,
        paths: &Paths,
        executable: &Path,
    ) -> io::Result<Self> {
        static LOGINS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
            std::sync::OnceLock::new();
        let permit = LOGINS
            .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(4)))
            .clone()
            .try_acquire_owned()
            .map_err(|_| invalid())?;
        Self::start(server, paths, executable, permit).await
    }
    pub async fn open(server: ManagedServer, paths: &Paths, executable: &Path) -> io::Result<Self> {
        static HELPERS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
            std::sync::OnceLock::new();
        let permit = HELPERS
            .get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(4)))
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| invalid())?;
        Self::start(server, paths, executable, permit).await
    }
    async fn start(
        server: ManagedServer,
        paths: &Paths,
        executable: &Path,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> io::Result<Self> {
        let socket = paths.helper_socket().map_err(|_| invalid())?;
        let nonce = crate::operations::random_hex(16).map_err(|_| invalid())?;
        let argv = vec![
            executable.display().to_string(),
            "_runtime-helper".into(),
            socket.display().to_string(),
            nonce.clone(),
        ];
        let mut session = Session::prepare(server.clone(), socket.clone(), &nonce, permit)?;
        let listener = UnixListener::bind(&socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        let (listener, session, owned) = server
            .on_blocking_pool(move |_| match session.launch(&argv) {
                Ok(owned) => Ok((listener, session, owned)),
                Err(error) => match session.close() {
                    Ok(()) => Err(error),
                    Err(cleanup) => Err(both(&error, &cleanup).into()),
                },
            })
            .await
            .map_err(|error| both(&invalid(), &error))?;
        let accepted = tokio::time::timeout(Duration::from_secs(5), listener.accept()).await;
        let result = async {
            let (mut stream, _) = accepted.map_err(|_| invalid())??;
            let peer = crate::identity::PeerCredentials::from_stream(&stream)?;
            if peer.pid != Some(owned.process().pid) || peer.uid != owned.process().uid {
                return Err(invalid());
            }
            let supplied: String =
                tokio::time::timeout(Duration::from_secs(2), receive(&mut stream))
                    .await
                    .map_err(|_| invalid())??;
            if supplied != nonce {
                return Err(invalid());
            }
            Ok(stream)
        }
        .await;
        match result {
            Ok(stream) => Ok(Self {
                stream,
                session,
                owned,
                received: 0,
                buffer: Vec::new(),
                limit: Some(1),
                deadline: Instant::now() + Duration::from_secs(5),
            }),
            Err(error) => {
                session
                    .finish()
                    .await
                    .map_err(|cleanup| both(&error, &cleanup))?;
                Err(error)
            }
        }
    }
    pub fn process(&self) -> &ProcessIdentity {
        self.owned.process()
    }
    pub fn pane(&self) -> &str {
        self.owned.pane()
    }
    pub async fn begin(&mut self, spec: &Spec) -> io::Result<()> {
        spec.validate()?;
        self.limit = (!spec.keep_tail).then_some(spec.byte_limit);
        self.deadline =
            Instant::now() + Duration::from_millis(spec.timeout_ms) + Duration::from_secs(2);
        send(&mut self.stream, spec).await
    }
    pub async fn next(&mut self) -> io::Result<Event> {
        loop {
            if self.buffer.len() >= 4 {
                let size = u32::from_be_bytes([
                    self.buffer[0],
                    self.buffer[1],
                    self.buffer[2],
                    self.buffer[3],
                ]) as usize;
                if size == 0 || size > FRAME_LIMIT {
                    return Err(invalid());
                }
                if self.buffer.len() >= size + 4 {
                    let event: Event =
                        serde_json::from_slice(&self.buffer[4..size + 4]).map_err(|_| invalid())?;
                    self.buffer.drain(..size + 4);
                    if let Event::Output { stdout, stderr } = &event {
                        self.received = self
                            .received
                            .saturating_add(stdout.len())
                            .saturating_add(stderr.len());
                        if self.limit.is_some_and(|limit| self.received > limit) {
                            return Err(invalid());
                        }
                    }
                    return Ok(event);
                }
            }
            let mut bytes = [0; 8192];
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            let size = tokio::time::timeout(remaining, self.stream.read(&mut bytes))
                .await
                .map_err(|_| invalid())??;
            if size == 0 {
                return Err(invalid());
            }
            self.buffer.extend_from_slice(&bytes[..size]);
        }
    }
    pub async fn code(&mut self, text: String) -> io::Result<()> {
        if text.is_empty() || text.len() > 8192 || text.chars().any(char::is_control) {
            return Err(invalid());
        }
        send(&mut self.stream, &Input::Code { text }).await
    }
    pub async fn cancel(&mut self) -> io::Result<()> {
        send(&mut self.stream, &Input::Cancel).await
    }
    pub async fn finish(mut self) -> io::Result<()> {
        let _ = self.stream.shutdown().await;
        self.session.finish().await
    }
}

pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit: Option<i32>,
}
impl std::fmt::Display for Output {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("bounded runtime probe output")
    }
}
pub async fn run(
    server: ManagedServer,
    paths: &Paths,
    executable: &Path,
    spec: Spec,
) -> io::Result<Output> {
    let mut helper = Helper::open(server, paths, executable).await?;
    let result = async {
        helper.begin(&spec).await?;
        let mut output = Output {
            stdout: Vec::new(),
            stderr: Vec::new(),
            exit: None,
        };
        loop {
            match helper.next().await? {
                Event::Output { stdout, stderr } => {
                    for (kept, chunk) in
                        [(&mut output.stdout, stdout), (&mut output.stderr, stderr)]
                    {
                        kept.extend(chunk);
                        if spec.keep_tail {
                            kept.drain(..kept.len().saturating_sub(spec.byte_limit));
                        }
                    }
                }
                Event::Complete { exit, timed_out } => {
                    if timed_out {
                        return Err(invalid());
                    }
                    output.exit = exit;
                    return Ok(output);
                }
            }
        }
    }
    .await;
    let cleanup = helper.finish().await;
    match (result, cleanup) {
        (Ok(output), Ok(())) => Ok(output),
        (Ok(_), Err(error)) | (Err(error), Ok(())) => Err(error),
        (Err(error), Err(cleanup)) => Err(both(&error, &cleanup)),
    }
}

fn both(error: &dyn std::fmt::Display, cleanup: &dyn std::fmt::Display) -> io::Error {
    io::Error::other(format!("{error}; {cleanup}"))
}

fn invalid() -> io::Error {
    io::Error::other("managed runtime helper unavailable")
}
async fn send(
    stream: &mut (impl tokio::io::AsyncWrite + Unpin),
    value: &impl Serialize,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(|_| invalid())?;
    if bytes.is_empty() || bytes.len() > FRAME_LIMIT {
        return Err(invalid());
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        stream
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .await?;
        stream.write_all(&bytes).await
    })
    .await
    .map_err(|_| invalid())?
}
async fn receive<T: DeserializeOwned>(
    stream: &mut (impl tokio::io::AsyncRead + Unpin),
) -> io::Result<T> {
    let size = stream.read_u32().await? as usize;
    if size == 0 || size > FRAME_LIMIT {
        return Err(invalid());
    }
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes).await?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}
fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub async fn helper(socket: &Path, nonce: &str) -> io::Result<()> {
    if !socket.is_absolute()
        || nonce.len() != 32
        || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    let mut stream = UnixStream::connect(socket).await?;
    send(&mut stream, &nonce).await?;
    let spec: Spec = tokio::time::timeout(Duration::from_secs(5), receive(&mut stream))
        .await
        .map_err(|_| invalid())??;
    spec.validate()?;
    if !spec.read_environment.is_empty() {
        let values: BTreeMap<String, String> = spec
            .read_environment
            .iter()
            .filter_map(|key| {
                std::env::var(key)
                    .ok()
                    .filter(|value| value.len() <= 8192)
                    .map(|value| (key.clone(), value))
            })
            .collect();
        let bytes = serde_json::to_vec(&values).map_err(|_| invalid())?;
        send(
            &mut stream,
            &Event::Output {
                stdout: bytes,
                stderr: Vec::new(),
            },
        )
        .await?;
        send(
            &mut stream,
            &Event::Complete {
                exit: Some(0),
                timed_out: false,
            },
        )
        .await?;
        let _ = tokio::time::timeout(Duration::from_secs(5), receive::<Input>(&mut stream)).await;
        return Ok(());
    }
    let helper_identity = NativeProcessInspector.inspect(std::process::id())?.identity;
    let mut command = if spec.terminal {
        let line = format!(
            "stty -echo; exec {}",
            spec.argv
                .iter()
                .map(|arg| quoted(arg))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let mut command = tokio::process::Command::new("/usr/bin/script");
        #[cfg(target_os = "macos")]
        command.args(["-q", "/dev/null", "/bin/sh", "-c", &line]);
        #[cfg(target_os = "linux")]
        command.args(["-q", "-e", "-c", &line, "/dev/null"]);
        command
    } else {
        let mut command = tokio::process::Command::new(&spec.argv[0]);
        command.args(&spec.argv[1..]);
        command
    };
    {
        use std::os::unix::process::CommandExt;
        command.as_std_mut().process_group(0);
    }
    command
        .current_dir(&spec.cwd)
        .envs(&spec.environment)
        .stdin(if spec.terminal || spec.code_pipe || spec.input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() == Some(std::ffi::OsStr::new("1")) {
        command.env("AIRSHIP_TEST_NO_SERVICES", "1");
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            send(
                &mut stream,
                &Event::Complete {
                    exit: Some(127),
                    timed_out: false,
                },
            )
            .await?;
            let _ =
                tokio::time::timeout(Duration::from_secs(5), receive::<Input>(&mut stream)).await;
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let mut stdin = child.stdin.take();
    let (tx, mut rx) = mpsc::channel(8);
    for (stdout, pipe) in [
        (
            true,
            child
                .stdout
                .take()
                .map(|pipe| Box::new(pipe) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
        ),
        (
            false,
            child
                .stderr
                .take()
                .map(|pipe| Box::new(pipe) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
        ),
    ] {
        let mut pipe = pipe.ok_or_else(invalid)?;
        let tx = tx.clone();
        tokio::spawn(async move {
            loop {
                let mut bytes = vec![0; 4096];
                let read = pipe.read(&mut bytes).await;
                match read {
                    Ok(0) | Err(_) => {
                        let _ = tx.send((stdout, None)).await;
                        break;
                    }
                    Ok(size) => {
                        bytes.truncate(size);
                        if tx.send((stdout, Some(bytes))).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }
    drop(tx);
    let mut replies = if let Some(input) = spec.input {
        if spec.terminal {
            return Err(invalid());
        }
        let mut pipe = stdin.take().ok_or_else(invalid)?;
        tokio::time::timeout(
            Duration::from_secs(2),
            pipe.write_all(input.text.as_bytes()),
        )
        .await
        .map_err(|_| invalid())??;
        Replies::new(Some(pipe), input.reply_ids)
    } else {
        Replies::new(None, Vec::new())
    };
    let (mut reader, mut writer) = stream.into_split();
    let (input_tx, mut input_rx) = mpsc::channel(2);
    tokio::spawn(async move {
        loop {
            let input = receive::<Input>(&mut reader).await;
            let done = input.is_err();
            if input_tx.send(input).await.is_err() || done {
                break;
            }
        }
    });
    let mut deadline = Instant::now() + Duration::from_millis(spec.timeout_ms);
    let mut bytes = 0usize;
    let mut ended = 0;
    let mut status = None;
    let outcome = loop {
        if Instant::now() >= deadline {
            break (None, true);
        }
        while let Ok(input) = input_rx.try_recv() {
            match input {
                Ok(Input::Cancel) if spec.code_pipe => {
                    stdin.take();
                    deadline = deadline.min(Instant::now() + Duration::from_secs(2));
                }
                Ok(Input::Code { text })
                    if (spec.terminal || spec.code_pipe)
                        && !text.is_empty()
                        && text.len() <= 8192
                        && !text.chars().any(char::is_control) =>
                {
                    if let Some(stdin) = stdin.as_mut()
                        && stdin
                            .write_all(format!("{text}\n").as_bytes())
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                _ => {
                    let own = helper_identity.clone();
                    tokio::task::spawn_blocking(move || super::tmux::stop_helper_children(&own))
                        .await
                        .map_err(|_| invalid())??;
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(invalid());
                }
            }
        }
        if let Ok(Some((stdout, chunk))) =
            tokio::time::timeout(Duration::from_millis(20), rx.recv()).await
        {
            if let Some(chunk) = chunk {
                bytes = bytes.saturating_add(chunk.len());
                if !spec.keep_tail && bytes > spec.byte_limit {
                    break (None, true);
                }
                let event = if stdout {
                    replies.observe(&chunk);
                    Event::Output {
                        stdout: chunk,
                        stderr: Vec::new(),
                    }
                } else {
                    Event::Output {
                        stdout: Vec::new(),
                        stderr: chunk,
                    }
                };
                if send(&mut writer, &event).await.is_err() {
                    break (None, true);
                }
            } else {
                ended += 1;
            }
        }
        if status.is_none() {
            status = child.try_wait()?;
        }
        if ended == 2
            && let Some(status) = status
        {
            break (status.code(), false);
        }
    };
    if outcome.1 {
        let own = helper_identity.clone();
        tokio::task::spawn_blocking(move || super::tmux::stop_helper_children(&own))
            .await
            .map_err(|_| invalid())??;
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    send(
        &mut writer,
        &Event::Complete {
            exit: outcome.0,
            timed_out: outcome.1,
        },
    )
    .await?;
    let _ = tokio::time::timeout(Duration::from_secs(5), input_rx.recv()).await;
    tokio::task::spawn_blocking(move || super::tmux::stop_helper_children(&helper_identity))
        .await
        .map_err(|_| invalid())??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_keeps_stdin_open_until_the_last_reply() -> io::Result<()> {
        use std::{io::Read, os::unix::net::UnixStream};
        let (pipe, mut reader) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        let (_, input) = crate::runtimes::roster::discovery_request(
            crate::runtimes::ReadAdapter::Codex,
            Path::new("/synthetic/project"),
        );
        let mut replies = Replies::new(Some(pipe), input.reply_ids);
        replies.observe(b"{\"id\":1,\"result\":{}}\n{\"id\":3,\"result\":{}}\n");
        replies.observe(b"{\"id\":2,\"method\":\"request\",\"result\":{}}\n{\"id\":2,\"err");
        let mut byte = [0];
        assert!(matches!(reader.read(&mut byte), Err(e) if e.kind() == io::ErrorKind::WouldBlock));
        replies.observe(b"or\":{\"code\":-1}}\n");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match reader.read(&mut byte) {
                Ok(count) => {
                    assert_eq!(
                        count, 0,
                        "expected EOF on discovery stdin after the last reply"
                    );
                    return Ok(());
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "expected EOF on discovery stdin within 3 seconds of the last reply"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(e),
            }
        }
    }

    #[test]
    fn specs_bound_every_helper_input() {
        let mut spec = Spec {
            argv: vec!["synthetic-runtime".into(), "--version".into()],
            cwd: PathBuf::from("/tmp"),
            environment: BTreeMap::new(),
            timeout_ms: 5000,
            byte_limit: 65536,
            terminal: false,
            ..Default::default()
        };
        assert!(spec.validate().is_ok());
        spec.timeout_ms = 600001;
        assert!(spec.validate().is_err());
        spec.timeout_ms = 5000;
        spec.argv.push("x".repeat(8193));
        assert!(spec.validate().is_err());
        spec.argv.pop();
        spec.environment.insert("SECRET".into(), "excluded".into());
        assert!(spec.validate().is_err());
        assert_eq!(quoted("a'b"), "'a'\\''b'");
    }
}
