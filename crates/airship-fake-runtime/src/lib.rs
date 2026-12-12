pub mod antigravity;
pub mod tui;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

type Result<T> = io::Result<T>;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Runtime {
    Claude,
    Codex,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub fixture_root: PathBuf,
    pub runtime: Runtime,
    pub session_id: String,
    pub receipt: PathBuf,
    pub transcript: PathBuf,
    pub clock: Vec<String>,
    pub steps: Vec<Step>,
    #[serde(default)]
    pub hooks: BTreeMap<String, Vec<String>>,
    #[serde(default = "deadline")]
    pub deadline_ms: u64,
}

fn deadline() -> u64 {
    30_000
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Screen { screen: Screen },
    Input,
    Assistant { text: String },
    Hook { event: Event },
    Crash { code: u8 },
    Hang,
    Partial { text: String, bytes: usize },
    Rotate,
    Truncate,
    Sleep { ms: u64 },
    Exit { code: u8, delay_ms: u64 },
    IgnoreSigterm { ms: u64 },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Screen {
    Ready,
    Busy,
    Dialog { text: String, options: Vec<String> },
    LoginRequired,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub enum Event {
    SessionStart,
    UserPromptSubmit,
    Stop,
    SessionEnd,
}

impl Event {
    fn name(self) -> &'static str {
        match self {
            Self::SessionStart => "SessionStart",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::Stop => "Stop",
            Self::SessionEnd => "SessionEnd",
        }
    }
}

impl Scenario {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let scenario: Self = serde_json::from_slice(bytes)?;
        if scenario.session_id.is_empty()
            || scenario.session_id.contains(['/', '\\', '\0'])
            || scenario.clock.is_empty()
            || scenario.clock.iter().any(String::is_empty)
            || scenario.deadline_ms == 0
            || scenario.deadline_ms > 60_000
        {
            return Err(io::Error::other("invalid session, clock or deadline"));
        }
        relative(&scenario.receipt)?;
        relative(&scenario.transcript)?;
        if scenario.hooks.values().any(|argv| argv.is_empty()) {
            return Err(io::Error::other("empty hook argv"));
        }
        Ok(scenario)
    }
}

fn relative(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(io::Error::other("expected fixture-relative path"));
    }
    Ok(())
}

fn inside(root: &Path, path: &Path) -> Result<PathBuf> {
    let suffix = path.strip_prefix(root).map_err(io::Error::other)?;
    relative(suffix)?;
    let mut ancestor = root.to_path_buf();
    for component in suffix.components() {
        ancestor.push(component);
        match fs::symlink_metadata(&ancestor) {
            Ok(_) => {
                if !ancestor.canonicalize()?.starts_with(root) {
                    return Err(io::Error::other("path escaped fixture root"));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(path.to_owned())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Launch {
    pub session: Option<String>,
    pub resume: bool,
    pub settings: Option<PathBuf>,
}

pub fn launch_args(argv: &[OsString]) -> Result<(PathBuf, Launch)> {
    let mut scenario = None;
    let mut launch = Launch::default();
    let mut resume_session = false;
    let mut args = argv.iter().skip(1);
    while let Some(arg) = args.next() {
        let text = arg.to_str().unwrap_or_default();
        match text {
            "--scenario" => {
                scenario = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| io::Error::other("missing scenario path"))?,
                ));
            }
            "--session-id" | "--resume" => {
                let value = args
                    .next()
                    .ok_or_else(|| io::Error::other("missing session id"))?;
                if value.as_bytes().starts_with(b"-") {
                    return Err(io::Error::other("missing session id"));
                }
                launch.session = Some(
                    value
                        .to_str()
                        .ok_or_else(|| io::Error::other("session id must be UTF-8"))?
                        .into(),
                );
                launch.resume = text == "--resume";
            }
            "resume" if launch.session.is_none() && !launch.resume => {
                launch.resume = true;
                resume_session = true;
            }
            "--settings" => {
                launch.settings = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| io::Error::other("missing settings path"))?,
                ));
            }
            "--model"
            | "-m"
            | "--effort"
            | "--permission-mode"
            | "--permission-prompts"
            | "--allowedTools"
            | "--disallowedTools"
            | "--append-system-prompt-file"
            | "--add-dir"
            | "--plugin-dir"
            | "-n"
            | "-c"
            | "--config"
            | "-s"
            | "-a"
            | "-C"
            | "-o"
            | "--output-format" => {
                args.next()
                    .ok_or_else(|| io::Error::other("missing launch flag value"))?;
            }
            _ if resume_session && !text.starts_with('-') => {
                launch.session = Some(
                    arg.to_str()
                        .ok_or_else(|| io::Error::other("session id must be UTF-8"))?
                        .into(),
                );
                resume_session = false;
            }
            _ => {}
        }
    }
    if resume_session {
        return Err(io::Error::other("missing resume session id"));
    }
    Ok((
        scenario.ok_or_else(|| io::Error::other("--scenario PATH required"))?,
        launch,
    ))
}

#[derive(Serialize)]
struct Receipt {
    argv: Vec<String>,
    env: BTreeMap<String, String>,
    argv_bytes: Vec<Vec<u8>>,
    env_bytes: Vec<(Vec<u8>, Vec<u8>)>,
    pid: u32,
    cwd: PathBuf,
    session_id: String,
    resumed: bool,
}

#[derive(Clone)]
pub struct SignalWindow {
    start: Instant,
    ignore_until: Arc<AtomicU64>,
}

impl Default for SignalWindow {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            ignore_until: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl SignalWindow {
    pub fn is_ignored(&self) -> bool {
        self.start.elapsed().as_millis() < u128::from(self.ignore_until.load(Ordering::SeqCst))
    }

    pub fn ignore(&self, ms: u64) {
        let elapsed = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.ignore_until
            .store(elapsed.saturating_add(ms), Ordering::SeqCst);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Exit(u8),
    Hang,
}

pub struct Session<'a> {
    scenario: &'a Scenario,
    root: PathBuf,
    home: PathBuf,
    transcript: PathBuf,
    launch: Launch,
    next_id: usize,
    clock_index: usize,
    last_user: String,
    last_assistant: String,
    stop_blocked: bool,
}

impl<'a> Session<'a> {
    pub fn open(scenario: &'a Scenario, launch: Launch, argv: &[OsString]) -> Result<Self> {
        let root = scenario.fixture_root.canonicalize()?;
        let home = root.join("home").canonicalize()?;
        if std::env::var_os("HOME")
            .map(PathBuf::from)
            .and_then(|p| p.canonicalize().ok())
            != Some(home.clone())
            || !home.starts_with(&root)
            || root.parent().is_none()
        {
            return Err(io::Error::other("HOME must be the fixture home"));
        }
        if launch
            .session
            .as_deref()
            .is_some_and(|id| id != scenario.session_id)
        {
            return Err(io::Error::other("launch session differs from scenario"));
        }
        let transcript = inside(&home, &home.join(&scenario.transcript))?;
        let receipt = inside(&root, &root.join(&scenario.receipt))?;
        let env = std::env::vars_os().collect::<Vec<_>>();
        let receipt_data = Receipt {
            argv: argv
                .iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect(),
            env: env
                .iter()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
                .collect(),
            argv_bytes: argv.iter().map(|s| s.as_bytes().to_vec()).collect(),
            env_bytes: env
                .iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
                .collect(),
            pid: std::process::id(),
            cwd: std::env::current_dir()?,
            session_id: scenario.session_id.clone(),
            resumed: launch.resume,
        };
        fs::create_dir_all(
            receipt
                .parent()
                .ok_or_else(|| io::Error::other("receipt parent"))?,
        )?;
        fs::write(receipt, serde_json::to_vec(&receipt_data)?)?;
        fs::create_dir_all(
            transcript
                .parent()
                .ok_or_else(|| io::Error::other("transcript parent"))?,
        )?;
        let mut session = Self {
            scenario,
            root,
            home,
            transcript,
            launch,
            next_id: 0,
            clock_index: 0,
            last_user: String::new(),
            last_assistant: String::new(),
            stop_blocked: false,
        };
        if session.transcript.exists() {
            let data = fs::read_to_string(&session.transcript)?;
            for line in data.lines() {
                if let Ok(value) = serde_json::from_str::<Value>(line)
                    && let Some(n) = value.get("fake_sequence").and_then(Value::as_u64)
                {
                    let next = usize::try_from(n).map_err(io::Error::other)?;
                    session.next_id = session.next_id.max(next);
                }
            }
            session.clock_index = data.lines().count();
        } else if scenario.runtime == Runtime::Codex {
            let timestamp = session.timestamp()?;
            session.append(&json!({"type":"session_meta", "timestamp":timestamp,
                "payload":{"id":scenario.session_id,"cwd":std::env::current_dir()?,"source":"cli"}}))?;
        }
        Ok(session)
    }

    fn timestamp(&mut self) -> Result<String> {
        let timestamp = self
            .scenario
            .clock
            .get(self.clock_index)
            .ok_or_else(|| io::Error::other("injected clock exhausted"))?
            .clone();
        self.clock_index += 1;
        Ok(timestamp)
    }

    fn append(&self, value: &Value) -> Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.transcript)?;
        serde_json::to_writer(&mut file, value)?;
        file.write_all(b"\n")?;
        file.flush()
    }

    fn message(&mut self, role: &str, text: &str) -> Result<Value> {
        let timestamp = self.timestamp()?;
        self.next_id += 1;
        let id = format!("{}-{:06}", self.scenario.session_id, self.next_id);
        Ok(match self.scenario.runtime {
            Runtime::Claude => json!({"type":role, "uuid":id, "sessionId":self.scenario.session_id,
                "timestamp":timestamp,"fake_sequence":self.next_id,"isSidechain":false,
                "message":{"id":id,"role":role,"content":[{"type":"text","text":text}]}}),
            Runtime::Codex => {
                json!({"type":"response_item","timestamp":timestamp,"fake_sequence":self.next_id,
                "payload":{"type":"message","id":id,"role":role,"content":[{
                    "type":if role == "user" { "input_text" } else { "output_text" },"text":text}]}})
            }
        })
    }

    fn record(&mut self, role: &str, text: &str) -> Result<()> {
        let value = self.message(role, text)?;
        self.append(&value)
    }

    fn lifecycle(&mut self, kind: &str) -> Result<()> {
        if self.scenario.runtime == Runtime::Codex {
            let timestamp = self.timestamp()?;
            self.append(
                &json!({"type":"event_msg","timestamp":timestamp,"payload":{"type":kind}}),
            )?;
        }
        Ok(())
    }

    fn hook_commands(&self, event: Event) -> Result<Vec<Vec<String>>> {
        if let Some(argv) = self.scenario.hooks.get(event.name()) {
            let executable = Path::new(&argv[0]);
            if !executable.is_absolute() {
                return Err(io::Error::other("hook executable must be absolute"));
            }
            return Ok(vec![argv.clone()]);
        }
        let Some(path) = &self.launch.settings else {
            return Ok(Vec::new());
        };
        let path = if path.is_absolute() {
            path.clone()
        } else {
            self.root.join(path)
        };
        let path = inside(&self.root, &path)?;
        let settings: Value = serde_json::from_slice(&fs::read(path)?)?;
        let mut commands = Vec::new();
        if let Some(groups) = settings["hooks"][event.name()].as_array() {
            for group in groups {
                if let Some(hooks) = group["hooks"].as_array() {
                    for hook in hooks {
                        if hook["type"] == "command" {
                            let command = hook["command"]
                                .as_str()
                                .ok_or_else(|| io::Error::other("invalid settings hook command"))?;
                            commands.push(vec!["/bin/sh".into(), "-c".into(), command.into()]);
                        }
                    }
                }
            }
        }
        Ok(commands)
    }

    fn hook(&mut self, event: Event, output: &mut impl Write) -> Result<()> {
        let payload = json!({"hook_event_name":event.name(),"session_id":self.scenario.session_id,
            "transcript_path":self.transcript,"cwd":std::env::current_dir()?,
            "source":if self.launch.resume {"resume"} else {"startup"},
            "prompt":self.last_user,"last_assistant_message":self.last_assistant,
            "stop_hook_active":self.stop_blocked,"reason":"prompt_input_exit"});
        for argv in self.hook_commands(event)? {
            let mut child = Command::new(&argv[0])
                .args(&argv[1..])
                .env("AIRSHIP_TEST_NO_SERVICES", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()?;
            child
                .stdin
                .take()
                .ok_or_else(|| io::Error::other("missing hook stdin"))?
                .write_all(&serde_json::to_vec(&payload)?)?;
            let response = child.wait_with_output()?;
            if !response.status.success() || response.stdout.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_slice::<Value>(&response.stdout) else {
                continue;
            };
            let response_path = inside(&self.root, &self.root.join("hook-responses.jsonl"))?;
            let mut receipt = OpenOptions::new()
                .create(true)
                .append(true)
                .open(response_path)?;
            serde_json::to_writer(&mut receipt, &json!({"event":event,"response":value}))?;
            receipt.write_all(b"\n")?;
            if let Some(context) = value["hookSpecificOutput"]["additionalContext"].as_str() {
                self.record("user", context)?;
                writeln!(output, "{context}")?;
            }
            if value["decision"] == "block" {
                self.stop_blocked = true;
                if let Some(reason) = value["reason"].as_str() {
                    self.record("user", reason)?;
                    self.lifecycle("task_started")?;
                    writeln!(output, "{reason}\n• Working (esc to interrupt)")?;
                }
            }
        }
        output.flush()
    }

    pub fn run(
        &mut self,
        input: &mut impl BufRead,
        output: &mut impl Write,
        signals: &SignalWindow,
    ) -> Result<Outcome> {
        for step in &self.scenario.steps {
            match step {
                Step::Screen { screen } => {
                    let screen = render(screen, self.scenario.runtime);
                    output.write_all(screen.as_bytes())?;
                    output.flush()?;
                }
                Step::Input => {
                    let text = read_input_observed(input, |draft| {
                        let marker = if self.scenario.runtime == Runtime::Codex {
                            "›"
                        } else {
                            "❯"
                        };
                        write!(
                            output,
                            "\x1b[2J\x1b[H{marker} {}\r\n",
                            draft.replace('\n', "\r\n  ")
                        )?;
                        output.flush()
                    })?;
                    self.stop_blocked = false;
                    self.last_user = text.clone();
                    self.record("user", &text)?;
                    self.lifecycle("task_started")?;
                }
                Step::Assistant { text } => {
                    self.last_assistant = text.clone();
                    self.record("assistant", text)?;
                    self.lifecycle("task_complete")?;
                }
                Step::Hook { event } => self.hook(*event, output)?,
                Step::Crash { code } => return Ok(Outcome::Exit(*code)),
                Step::Hang => return Ok(Outcome::Hang),
                Step::Partial { text, bytes } => {
                    let record = serde_json::to_vec(&self.message("assistant", text)?)?;
                    if *bytes >= record.len() {
                        return Err(io::Error::other(
                            "partial length must be shorter than a record",
                        ));
                    }
                    OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&self.transcript)?
                        .write_all(&record[..*bytes])?;
                }
                Step::Rotate => {
                    inside(&self.home, &self.transcript.with_extension("jsonl.rotated"))?;
                    fs::rename(
                        &self.transcript,
                        self.transcript.with_extension("jsonl.rotated"),
                    )?;
                    fs::write(&self.transcript, [])?;
                }
                Step::Truncate => {
                    fs::write(&self.transcript, [])?;
                }
                Step::Sleep { ms } => std::thread::sleep(Duration::from_millis(*ms)),
                Step::Exit { code, delay_ms } => {
                    std::thread::sleep(Duration::from_millis(*delay_ms));
                    return Ok(Outcome::Exit(*code));
                }
                Step::IgnoreSigterm { ms } => signals.ignore(*ms),
            }
        }
        Ok(Outcome::Exit(0))
    }
}

#[cfg(test)]
fn read_input(input: &mut impl BufRead) -> Result<String> {
    read_input_observed(input, |_| Ok(()))
}

fn read_input_observed(
    input: &mut impl BufRead,
    mut observed: impl FnMut(&str) -> Result<()>,
) -> Result<String> {
    let mut bytes = Vec::new();
    let mut escape = Vec::new();
    let mut pasted = false;
    loop {
        let mut byte = [0];
        input.read_exact(&mut byte)?;
        let byte = byte[0];
        if byte == 27 || !escape.is_empty() {
            escape.push(byte);
            match escape.as_slice() {
                b"\x1b[200~" => {
                    pasted = true;
                    escape.clear();
                }
                b"\x1b[201~" => {
                    pasted = false;
                    observed(std::str::from_utf8(&bytes).map_err(io::Error::other)?)?;
                    escape.clear();
                }
                _ if [b"\x1b[200~", b"\x1b[201~"]
                    .iter()
                    .any(|sequence| sequence.starts_with(&escape)) => {}
                _ => bytes.append(&mut escape),
            }
        } else if byte == b'\n' && !pasted {
            if bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
            return String::from_utf8(bytes).map_err(io::Error::other);
        } else {
            bytes.push(byte);
        }
        if bytes.len() > 16 * 1024 * 1024 {
            return Err(io::Error::other("fixture input exceeds content bound"));
        }
    }
}

pub fn render(screen: &Screen, runtime: Runtime) -> String {
    let body = match screen {
        Screen::Ready => match runtime {
            Runtime::Claude => "Claude synthetic session\n❯ \x1b[2mTry a synthetic prompt\x1b[0m\n────────────\n? for shortcuts\n".into(),
            Runtime::Codex => "Codex synthetic session\n› \x1b[2mAsk Codex to do anything\x1b[0m\n\n  fixture-model xhigh · /fixture/workspace\n  ? for shortcuts\n".into(),
        },
        Screen::Busy => "• Working (esc to interrupt)\n".into(),
        Screen::LoginRequired => match runtime {
            Runtime::Claude => "Login expired · Please run /login\n".into(),
            Runtime::Codex => "Sign in with ChatGPT\nSign in with a device code\n".into(),
        },
        Screen::Dialog { text, options } => {
            let encoded = json!([text, options]).to_string();
            let bytes = encoded.as_bytes();
            let hash = bytes.iter().fold(0xcbf29ce484222325_u64, |h, b| {
                (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
            });
            let mut body = format!("dialog fingerprint: {hash:016x}\n{text}\n");
            for (i, option) in options.iter().enumerate() {
                body.push_str(&format!(
                    "{} {}. {option}\n",
                    if i == 0 { "❯" } else { " " },
                    i + 1
                ));
            }
            body.push_str("Enter to select · Esc to cancel\n");
            body
        }
    };
    format!("\u{1b}[?2004h\u{1b}[2J\u{1b}[H{body}")
}

pub struct Prepared {
    scenario: Scenario,
    launch: Launch,
    argv: Vec<OsString>,
}

impl Prepared {
    pub fn deadline_ms(&self) -> u64 {
        self.scenario.deadline_ms
    }

    pub fn run(
        self,
        input: &mut impl BufRead,
        output: &mut impl Write,
        signals: &SignalWindow,
    ) -> Result<Outcome> {
        use nix::sys::termios::{self, LocalFlags, SetArg, Termios};
        use std::io::IsTerminal;
        struct Restore(Option<Termios>);
        impl Drop for Restore {
            fn drop(&mut self) {
                if let Some(mode) = &self.0 {
                    let _ = termios::tcsetattr(io::stdin(), SetArg::TCSADRAIN, mode);
                }
            }
        }
        let saved = if io::stdin().is_terminal() {
            Some(termios::tcgetattr(io::stdin()).map_err(io::Error::other)?)
        } else {
            None
        };
        let _restore = Restore(saved.clone());
        if let Some(mut mode) = saved {
            mode.local_flags
                .remove(LocalFlags::ICANON | LocalFlags::ECHO);
            termios::tcsetattr(io::stdin(), SetArg::TCSADRAIN, &mode).map_err(io::Error::other)?;
        }
        Session::open(&self.scenario, self.launch, &self.argv)?.run(input, output, signals)
    }
}

pub fn prepare(argv: Vec<OsString>) -> Result<Prepared> {
    if std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return Err(io::Error::other("AIRSHIP_TEST_NO_SERVICES=1 required"));
    }
    let (path, launch) = launch_args(&argv)?;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(1_048_577)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 1_048_576 {
        return Err(io::Error::other("scenario exceeds 1 MiB"));
    }
    Ok(Prepared {
        scenario: Scenario::parse(&bytes)?,
        launch,
        argv,
    })
}

#[cfg(test)]
mod tests;
