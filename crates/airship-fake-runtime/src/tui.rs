use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Emulation {
    Stub,
    Claude,
    Codex,
}

pub struct Tui {
    directory: PathBuf,
    transcript: PathBuf,
    session: String,
    cwd: PathBuf,
    emulation: Emulation,
    settings: Value,
    state: Value,
    dialog: Option<String>,
    selected: usize,
    nosubmit: bool,
    exit: Option<u8>,
    held: Vec<File>,
    children: Vec<Child>,
    queued: std::collections::VecDeque<u8>,
    initial: Option<String>,
    headless: bool,
    record: Option<PathBuf>,
    resume: bool,
    last_output: Option<PathBuf>,
    startup_trust: bool,
    workspace_trust: bool,
    trust_path: Option<String>,
    trust_after_accept: bool,
    trust_draw_delay: Duration,
    header_on_trust: bool,
    header_on_navigation: bool,
    startup_login: bool,
    startup_source: Option<String>,
    session_on_input: bool,
    delayed_start: bool,
    missing_start: bool,
    crash_on_input: bool,
    crash_before_input: bool,
    edit_on_paste: bool,
    collapse_paste: bool,
    paste_render_delay: Duration,
    columns: usize,
    render_prefix: Option<usize>,
    render_pending: bool,
    paste_busy: Duration,
    paste_busy_hook: bool,
    source_conflict_on_paste: bool,
    source_loss_on_paste: bool,
    header_on_paste: bool,
    paste_torn: Duration,
    render_busy: bool,
    render_torn: bool,
    never_render_paste: bool,
    placeholder_version: u8,
    hold_receipt: bool,
    receipt_case: Option<String>,
    resume_context: bool,
}

fn composer_rows(text: &str, columns: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for line in text.replace('\t', "        ").split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for character in line.chars() {
            let width = if ('\u{300}'..='\u{36f}').contains(&character) {
                0
            } else if ('\u{2e80}'..='\u{a4cf}').contains(&character)
                || ('\u{1f300}'..='\u{1faff}').contains(&character)
            {
                2
            } else {
                1
            };
            if used + width > columns.saturating_sub(2) {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push(character);
            used += width;
        }
        rows.push(row);
    }
    rows
}

pub(crate) fn folder_trust_frame(path: &str, selected: usize) -> String {
    let mut frame = "\x1b[1m  Folder access\x1b[0m\n".to_owned();
    for row in composer_rows(path, 78) {
        frame.push_str(&format!("  \x1b[2m{row:76}\x1b[0m\n"));
    }
    frame.push_str("\n  Trust this folder? Codex can read, edit, and run files here, subject to your\n  permission settings. Folder settings can run code automatically, even\n  without a model request. Continue only if you trust these files. Your trust\n  decision will be saved.\n\n");
    for (index, label) in ["Trust and continue", "Quit"].into_iter().enumerate() {
        if selected == index + 1 {
            frame.push_str(&format!("\x1b[1;7m› {}. {label}\n", index + 1));
        } else {
            frame.push_str(&format!("\x1b[0m  {}. {label}\n", index + 1));
        }
    }
    frame.push_str("\n  \x1b[1menter\x1b[0;2m continue · \x1b[0;1mesc\x1b[0;2m quit\x1b[0m\n");
    frame
}

fn append(path: &Path, value: &Value) -> io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")
}

fn new_session() -> String {
    let number = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        ^ (u128::from(std::process::id()) << 64);
    let hex = format!("{number:032x}");
    format!(
        "{}-{}-4{}-8{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..]
    )
}

fn timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = seconds / 86400 + 719468;
    let era = days / 146097;
    let day = days % 146097;
    let year = (day - day / 1460 + day / 36524 - day / 146096) / 365;
    let ordinal = day - (365 * year + year / 4 - year / 100);
    let month = (5 * ordinal + 2) / 153;
    let date = ordinal - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{date:02}T{:02}:{:02}:{:02}.000Z",
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn words(text: &str) -> io::Result<Vec<String>> {
    let mut result = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut present = false;
    for c in text.chars() {
        if escaped {
            current.push(c);
            escaped = false;
        } else if c == '\\' && quote != Some('\'') {
            escaped = true;
            present = true;
        } else if quote == Some(c) {
            quote = None;
        } else if quote.is_none() && matches!(c, '\'' | '"') {
            quote = Some(c);
            present = true;
        } else if quote.is_none() && c.is_whitespace() {
            if present {
                result.push(std::mem::take(&mut current));
                present = false;
            }
        } else {
            current.push(c);
            present = true;
        }
    }
    if quote.is_some() || escaped {
        return Err(io::Error::other("unterminated directive argument"));
    }
    if present {
        result.push(current);
    }
    Ok(result)
}

impl Tui {
    pub fn prepare(args: &[String], directory: PathBuf) -> io::Result<Self> {
        let mut emulation = Emulation::Stub;
        let mut session = None;
        let mut settings = Value::Null;
        let mut cwd = std::env::current_dir()?.canonicalize()?;
        let mut initial = None;
        let mut headless = false;
        let mut last_output = None;
        let mut resume = false;
        let mut startup_trust = false;
        let mut workspace_trust = false;
        let mut trust_path = None;
        let mut trust_after_accept = false;
        let mut header_on_trust = false;
        let mut resume_context = false;
        let mut trust_draw_delay = Duration::ZERO;
        let mut header_on_navigation = false;
        let mut startup_login = false;
        let mut startup_source = None;
        let mut session_on_input = false;
        let mut hooks_disabled = false;
        let mut delayed_start = false;
        let mut missing_start = false;
        let mut session_record_disabled = false;
        let mut crash_on_input = false;
        let mut edit_on_paste = false;
        let mut collapse_paste = false;
        let mut paste_render_delay = Duration::ZERO;
        let mut paste_busy = Duration::ZERO;
        let mut paste_busy_hook = false;
        let mut source_conflict_on_paste = false;
        let mut source_loss_on_paste = false;
        let mut header_on_paste = false;
        let mut paste_torn = Duration::ZERO;
        let mut columns = 80;
        let mut never_render_paste = false;
        let mut crash_before_input = false;
        let mut hold_receipt = false;
        let mut receipt_case = None;
        let expanded: Vec<String> = args
            .iter()
            .flat_map(|arg| {
                if arg.starts_with("--") {
                    arg.split_once('=')
                        .map(|(key, value)| vec![key.to_owned(), value.to_owned()])
                        .unwrap_or_else(|| vec![arg.clone()])
                } else {
                    vec![arg.clone()]
                }
            })
            .collect();
        let mut args_iter = expanded.iter();
        while let Some(arg) = args_iter.next() {
            let mut value = || {
                args_iter
                    .next()
                    .ok_or_else(|| io::Error::other("missing TUI flag value"))
            };
            match arg.as_str() {
                "--emulate" => {
                    emulation = match value()?.as_str() {
                        "claude" => Emulation::Claude,
                        "codex" => Emulation::Codex,
                        _ => return Err(io::Error::other("invalid emulation")),
                    }
                }
                "--startup-trust" => startup_trust = true,
                "--workspace-trust" => workspace_trust = true,
                "--resume-context" => resume_context = true,
                "--trust-path" => trust_path = Some(value()?.clone()),
                "--trust-after-accept" => trust_after_accept = true,
                "--trust-draw-delay-ms" => {
                    trust_draw_delay =
                        Duration::from_millis(value()?.parse().map_err(io::Error::other)?)
                }
                "-c" | "--config" => {
                    let _ = value()?;
                }
                "--header-on-trust" => header_on_trust = true,
                "--header-on-navigation" => header_on_navigation = true,
                "--startup-login" => startup_login = true,
                "--startup-source" => startup_source = Some(value()?.clone()),
                "--session-on-input" => session_on_input = true,
                "--hooks-disabled" => hooks_disabled = true,
                "--startup-hook-delayed" => delayed_start = true,
                "--startup-hook-missing" => missing_start = true,
                "--session-record-disabled" => session_record_disabled = true,
                "--crash-on-input" => crash_on_input = true,
                "--edit-on-paste" => edit_on_paste = true,
                "--collapse-paste" => collapse_paste = true,
                "--never-render-paste" => never_render_paste = true,
                "--columns" => {
                    columns = value()?.parse::<usize>().map_err(io::Error::other)?;
                    if !(20..=240).contains(&columns) {
                        return Err(io::Error::other("columns out of bounds"));
                    }
                }
                "--paste-busy-hook" => paste_busy_hook = true,
                "--source-conflict-on-paste" => source_conflict_on_paste = true,
                "--source-loss-on-paste" => source_loss_on_paste = true,
                "--header-on-paste" => header_on_paste = true,
                "--paste-busy-ms" | "--paste-torn-ms" => {
                    let millis = value()?.parse::<u64>().map_err(io::Error::other)?;
                    if millis > 15_000 {
                        return Err(io::Error::other("paste transition delay out of bounds"));
                    }
                    if arg == "--paste-busy-ms" {
                        paste_busy = Duration::from_millis(millis);
                    } else {
                        paste_torn = Duration::from_millis(millis);
                    }
                }
                "--paste-render-delay-ms" => {
                    let millis = value()?.parse::<u64>().map_err(io::Error::other)?;
                    if millis > 15_000 {
                        return Err(io::Error::other("paste render delay exceeds bound"));
                    }
                    paste_render_delay = Duration::from_millis(millis);
                }
                "--crash-before-input" => crash_before_input = true,
                "--hold-receipt" => hold_receipt = true,
                "--receipt-case" => receipt_case = Some(value()?.clone()),
                "--session-id" => session = Some(value()?.clone()),
                "--resume" | "resume" => {
                    session = Some(value()?.clone());
                    resume = true;
                }
                "--settings" => settings = serde_json::from_slice(&fs::read(value()?)?)?,
                "-C" | "--cd" => cwd = value()?.into(),
                "-o" | "--output-last-message" => last_output = Some(value()?.into()),
                "-p" | "exec" => headless = true,
                "--model"
                | "-m"
                | "--effort"
                | "--permission-mode"
                | "--permission-prompts"
                | "--append-system-prompt-file"
                | "--add-dir"
                | "--plugin-dir"
                | "-n"
                | "-s"
                | "--sandbox"
                | "-a"
                | "--ask-for-approval"
                | "--output-format" => {
                    value()?;
                }
                "--allowedTools" | "--disallowedTools" => {
                    value()?;
                }
                "--" => {
                    initial = args_iter.last().cloned();
                    break;
                }
                value if !value.starts_with('-') => initial = Some(value.into()),
                _ => {}
            }
        }
        cwd = cwd.canonicalize()?;
        if hooks_disabled {
            settings = Value::Null;
        }
        if session_on_input && emulation == Emulation::Stub {
            return Err(io::Error::other(
                "deferred transcript requires a native runtime",
            ));
        }
        session_on_input &= !resume;
        let session = session.unwrap_or_else(|| {
            if session_on_input {
                String::new()
            } else {
                new_session()
            }
        });
        if session.is_empty() && !session_on_input
            || matches!(session.as_str(), "." | "..")
            || session.contains(['/', '\\', '\0'])
        {
            return Err(io::Error::other("invalid TUI session id"));
        }
        fs::create_dir_all(&directory)?;
        let home = PathBuf::from(
            std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is required"))?,
        );
        if workspace_trust {
            let trusted = match emulation {
                Emulation::Claude => {
                    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
                        .map(|path| PathBuf::from(path).join(".claude.json"))
                        .unwrap_or_else(|| home.join(".claude.json"));
                    let value: Value = fs::read(config)
                        .ok()
                        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                        .unwrap_or(Value::Null);
                    value["projects"][cwd.to_string_lossy().as_ref()]["hasTrustDialogAccepted"]
                        == true
                }
                Emulation::Codex => {
                    let config = std::env::var_os("CODEX_HOME")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| home.join(".codex"))
                        .join("config.toml");
                    let expected = format!(
                        "[projects.{}]\ntrust_level = \"trusted\"",
                        serde_json::to_string(&cwd.to_string_lossy())?
                    );
                    fs::read_to_string(config)
                        .unwrap_or_default()
                        .contains(&expected)
                }
                Emulation::Stub => true,
            };
            startup_trust |= !trusted;
        }
        let mut record = None;
        let transcript = match emulation {
            Emulation::Stub => directory.join(format!("stub-session-{session}.jsonl")),
            Emulation::Claude => {
                let root = std::env::var_os("CLAUDE_CONFIG_DIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".claude"));
                let sessions = root.join("sessions");
                fs::create_dir_all(&sessions)?;
                if !session_record_disabled {
                    record = Some(sessions.join(format!("{}.json", std::process::id())));
                }
                let key: String = cwd
                    .to_string_lossy()
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                    .collect();
                root.join("projects")
                    .join(key)
                    .join(format!("{session}.jsonl"))
            }
            Emulation::Codex => {
                let root = std::env::var_os("CODEX_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".codex"));
                root.join("sessions")
                    .join(format!("rollout-{session}.jsonl"))
            }
        };
        if let Some(parent) = transcript.parent() {
            fs::create_dir_all(parent)?;
        }
        if emulation != Emulation::Codex && !startup_trust && !session_on_input {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&transcript)?;
        }
        fs::write(directory.join("stub-argv.json"), serde_json::to_vec(args)?)?;
        if emulation != Emulation::Stub {
            let receipts = home.join(".stub-cli");
            fs::create_dir_all(&receipts)?;
            append(
                &receipts.join("argv.jsonl"),
                &json!({"argv":args,"cwd":cwd,"pid":std::process::id(),"env_subset":std::env::vars().filter(|(key,_)|key.starts_with("AIRSHIP_")||key=="HOME"||key=="CODEX_HOME"||key=="CLAUDE_CONFIG_DIR").collect::<std::collections::BTreeMap<_,_>>() }),
            )?;
        }
        let mut state = if resume {
            fs::read(directory.join("stub-state.json")).ok().and_then(|bytes|serde_json::from_slice::<Value>(&bytes).ok()).filter(|state|state["session_id"]==session)
        } else { None }.unwrap_or_else(|| json!({"status":"idle","received":0,"session_id":session,"tokens":0,"last_message":"","draft":""}));
        if session.is_empty() {
            state["session_id"] = Value::Null;
        }
        let mut tui = Self {
            directory,
            transcript,
            session,
            cwd,
            emulation,
            settings,
            state,
            dialog: None,
            selected: if header_on_navigation && emulation == Emulation::Codex {
                2
            } else {
                1
            },
            nosubmit: false,
            exit: None,
            held: Vec::new(),
            children: Vec::new(),
            queued: std::collections::VecDeque::new(),
            initial,
            headless,
            last_output,
            startup_trust,
            workspace_trust,
            trust_path,
            trust_after_accept,
            trust_draw_delay,
            header_on_trust,
            resume_context,
            header_on_navigation,
            startup_login,
            startup_source: startup_source.filter(|_| !resume),
            session_on_input,
            delayed_start,
            missing_start,
            crash_on_input,
            crash_before_input,
            edit_on_paste,
            collapse_paste,
            paste_render_delay,
            columns,
            render_prefix: None,
            render_pending: false,
            paste_busy,
            paste_busy_hook,
            source_conflict_on_paste,
            source_loss_on_paste,
            header_on_paste,
            paste_torn,
            render_busy: false,
            render_torn: false,
            never_render_paste,
            placeholder_version: 0,
            hold_receipt,
            receipt_case,
            record,
            resume,
        };
        if !startup_trust && !session_on_input {
            tui.activate()?;
        }
        Ok(tui)
    }

    fn activate(&mut self) -> io::Result<()> {
        if self.session.is_empty() {
            self.session = new_session();
            self.transcript
                .set_file_name(format!("rollout-{}.jsonl", self.session));
            self.state["session_id"] = json!(self.session);
        }
        if self.emulation == Emulation::Codex && (!self.resume || !self.transcript.exists()) {
            self.event(
                "session_meta",
                json!({"id":self.session,"cwd":self.cwd,"timestamp":timestamp()}),
            )?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.transcript)?;
        if self.emulation == Emulation::Codex {
            self.held.push(file);
        } else if self.emulation == Emulation::Claude && !self.resume {
            for record in [
                json!({"type":"custom-title","sessionId":self.session,"customTitle":"synthetic title"}),
                json!({"type":"agent-name","sessionId":self.session,"agentName":"synthetic agent"}),
                json!({"type":"mode","sessionId":self.session,"mode":"synthetic"}),
                json!({"type":"permission-mode","sessionId":self.session,"permissionMode":"synthetic"}),
                json!({"type":"atis-latch","sessionId":self.session,"atis":"synthetic-latch"}),
                json!({"type":"bridge-session","sessionId":self.session,"bridgeSessionId":"synthetic-bridge","lastSequenceNum":0,"ownerAccountUuid":"synthetic-account","ownerOrganizationUuid":"synthetic-organization"}),
                json!({"type":"file-history-snapshot","messageId":"synthetic-snapshot","snapshot":{},"isSnapshotUpdate":false}),
                json!({"type":"api-request-blob","sessionId":self.session,"hash":"synthetic-context","message":{"role":"user","content":"synthetic bootstrap snapshot"}}),
                json!({"type":"future-setting","sessionId":self.session,"enabled":true}),
            ] {
                append(&self.transcript, &record)?;
            }
        }
        self.save()
    }

    fn save(&self) -> io::Result<()> {
        let temporary = self.directory.join("stub-state.json.tmp");
        fs::write(&temporary, serde_json::to_vec(&self.state)?)?;
        fs::rename(temporary, self.directory.join("stub-state.json"))?;
        if let Some(path) = &self.record {
            let mut record = json!({"pid":std::process::id(),"sessionId":self.session,"cwd":self.cwd,"status":self.state["status"],"statusUpdatedAt":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64});
            if let Ok(pane) = std::env::var("TMUX_PANE") {
                record["tmux"] = json!({"pane":pane});
            }
            if let Some(dialog) = &self.dialog {
                record["waitingFor"] = json!(dialog);
            }
            fs::write(path, serde_json::to_vec(&record)?)?;
        }
        Ok(())
    }

    fn event(&mut self, kind: &str, payload: Value) -> io::Result<()> {
        append(
            &self.transcript,
            &json!({"type":kind,"timestamp":timestamp(),"payload":payload}),
        )
    }

    fn message(&mut self, role: &str, text: &str) -> io::Result<()> {
        if self.emulation == Emulation::Codex {
            if role != "user" {
                return self.event("response_item", json!({"type":"message","role":role,"content":[{"type":"output_text","text":text}]}));
            }
            let id = format!(
                "fixture-message-{}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            );
            let turn = format!("fixture-turn-{}", self.state["received"]);
            append(
                &self.transcript,
                &json!({"type":"response_item","timestamp":timestamp(),"payload":{"type":"message","id":id,"role":"user","content":[{"type":"input_text","text":text}],"internal_chat_message_metadata_passthrough":{"turn_id":turn,"content_item_kinds":["user.text"]}},"metadata":{"user_input_order":self.state["received"],"retained_source":{"complete":true,"id":{"message_id":id,"turn_id":turn,"role":"user"}}}}),
            )?;
            self.event("event_msg", json!({"type":"item_completed","turn_id":turn,"item":{"type":"UserMessage","content":[{"type":"text","text":text}]}}))
        } else {
            let content = if role == "user" && self.emulation == Emulation::Claude {
                json!(text)
            } else {
                json!([{"type":"text","text":text}])
            };
            append(
                &self.transcript,
                &json!({"type":role,"sessionId":self.session,"timestamp":timestamp(),"uuid":format!("{}-{}-{role}",self.session,SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()),"isSidechain":false,"parentUuid":null,"promptId":"synthetic-prompt","promptSource":"synthetic","turnOrigin":"synthetic","turnPosition":self.state["received"],"message":{"role":role,"content":content,"usage":{"input_tokens":self.state["tokens"]}}}),
            )?;
            if role == "user" && self.emulation == Emulation::Claude {
                append(
                    &self.transcript,
                    &json!({"type":"api-request-blob","sessionId":self.session,"hash":"synthetic-context-after","message":{"role":"user","content":"synthetic context snapshot"}}),
                )?;
                append(
                    &self.transcript,
                    &json!({"type":"attachment","sessionId":self.session,"uuid":"synthetic-context","attachment":{},"renderedRole":"user"}),
                )?;
            }
            Ok(())
        }
    }

    fn hook(&mut self, event: &str, extra: Value) -> io::Result<Option<Value>> {
        let mut payload = json!({"session_id":self.session,"cwd":self.cwd,"transcript_path":self.transcript,"hook_event_name":event});
        if let Some(extra) = extra.as_object() {
            for (key, value) in extra {
                payload[key] = value.clone();
            }
        }
        let input_path = self.directory.join("stub-hook-input.json");
        let output_path = self.directory.join("stub-hook-output.json");
        fs::write(&input_path, serde_json::to_vec(&payload)?)?;
        let mut response = None;
        let mut successful = 0u64;
        for command in self.settings["hooks"][event]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|group| group["hooks"].as_array().into_iter().flatten())
            .filter(|hook| hook["type"] == "command")
            .filter_map(|hook| hook["command"].as_str())
        {
            let output = File::create(&output_path)?;
            let Ok(mut child) = Command::new("/bin/sh")
                .args(["-c", command])
                .stdin(File::open(&input_path)?)
                .stdout(output)
                .stderr(Stdio::null())
                .spawn()
            else {
                continue;
            };
            let deadline = Instant::now() + Duration::from_secs(10);
            let success = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status.success(),
                    Err(_) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break false;
                    }
                    Ok(None) if Instant::now() >= deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break false;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                }
            };
            if success {
                successful += 1;
                let mut bytes = Vec::new();
                File::open(&output_path)?
                    .take(1_048_577)
                    .read_to_end(&mut bytes)?;
                if bytes.len() <= 1_048_576 {
                    response = serde_json::from_slice(&bytes).ok();
                }
            }
        }
        self.state["hook_successes"][event] =
            json!(self.state["hook_successes"][event].as_u64().unwrap_or(0) + successful);
        Ok(response)
    }

    fn draw(&self, output: &mut impl Write) -> io::Result<()> {
        if self.headless {
            return Ok(());
        }
        write!(output, "\x1b[?2004h\x1b[2J\x1b[H")?;
        if let Some(kind) = &self.dialog {
            if kind == "trust" && self.emulation == Emulation::Codex && self.workspace_trust {
                let path = self
                    .trust_path
                    .clone()
                    .unwrap_or_else(|| self.cwd.display().to_string());
                output.write_all(
                    folder_trust_frame(&path, self.selected)
                        .replace('\n', "\r\n")
                        .as_bytes(),
                )?;
                return output.flush();
            }
            let title = match kind.as_str() {
                "permission" => "Do you want to proceed?",
                "question" => "Which option should I use?",
                "trust" if self.startup_trust && self.emulation == Emulation::Claude => {
                    "Quick safety check: Is this a project you created or one you trust?"
                }
                "trust" => "Trust this folder?",
                "login" if self.emulation == Emulation::Codex => "Sign in with ChatGPT",
                "login" => "Not logged in · /login",
                "bypass_confirm" => "Enable bypass permissions?",
                _ => kind,
            };
            writeln!(output, "{title}\r")?;
            let labels = if self.startup_trust && self.emulation == Emulation::Claude {
                ["No, exit", "Yes, I trust this folder"]
            } else if self.emulation == Emulation::Codex && kind == "trust" {
                ["Trust and continue", "Quit"]
            } else {
                ["Yes, proceed", "No, cancel"]
            };
            for (index, label) in labels.iter().enumerate() {
                if self.startup_trust && self.emulation == Emulation::Claude {
                    writeln!(
                        output,
                        "{} {label}\r",
                        if self.selected == index + 1 {
                            "❯"
                        } else {
                            " "
                        }
                    )?;
                    continue;
                }
                writeln!(
                    output,
                    "{} {}. {label}\r",
                    if self.selected == index + 1 {
                        if self.emulation == Emulation::Codex {
                            "›"
                        } else {
                            "❯"
                        }
                    } else {
                        " "
                    },
                    index + 1
                )?;
            }
            writeln!(
                output,
                "{}\r",
                if self.emulation == Emulation::Codex {
                    "enter continue · esc quit"
                } else {
                    "Enter to confirm · Esc to cancel"
                }
            )?;
            if kind == "question" {
                writeln!(output, "↑/↓ to navigate questions · Type your answer\r")?;
            }
        } else if self.state["status"] == "busy" && !self.render_busy {
            writeln!(output, "• Working (esc to interrupt)\r")?;
        } else {
            if let Some(last) = self.state["last_message"]
                .as_str()
                .filter(|text| !text.is_empty())
            {
                writeln!(
                    output,
                    "{} {last}\r",
                    if self.emulation == Emulation::Codex {
                        "•"
                    } else {
                        "●"
                    }
                )?;
            }
            if self.render_busy && self.emulation != Emulation::Codex {
                writeln!(output, "• Working (esc to interrupt)\r")?;
            }
            let draft: String = if self.render_torn {
                "transitional frame".into()
            } else if self.render_pending {
                String::new()
            } else {
                let text = self.state["draft"].as_str().unwrap_or("");
                text.chars()
                    .take(self.render_prefix.unwrap_or(usize::MAX))
                    .collect()
            };
            if self.placeholder_version > 0 {
                writeln!(output, "Startup notice {}\r", self.placeholder_version)?;
            }
            let marker = if self.emulation == Emulation::Codex {
                "›"
            } else {
                "❯"
            };
            let separator = if self.emulation == Emulation::Claude {
                '\u{a0}'
            } else {
                ' '
            };
            let marker = if self.emulation == Emulation::Codex {
                format!("\x1b[1m{marker}\x1b[0m")
            } else {
                marker.to_string()
            };
            if self.collapse_paste && !draft.is_empty() && self.render_prefix.is_none() {
                let summary = if self.emulation == Emulation::Codex {
                    format!("[Pasted Content {} chars]", draft.chars().count())
                } else {
                    let breaks = draft.bytes().filter(|byte| *byte == b'\n').count();
                    if breaks == 0 {
                        "[Pasted text #1]".into()
                    } else {
                        format!("[Pasted text #1 +{breaks} lines]")
                    }
                };
                write!(output, "{marker}{separator}{summary}\r\n")?;
            } else if draft.is_empty() {
                let placeholder = match self.placeholder_version {
                    1 => "Try a suggested task",
                    2 => "Ask about this workspace",
                    _ if self.emulation == Emulation::Codex => "Ask Codex to do anything",
                    _ => "Try a synthetic prompt",
                };
                write!(
                    output,
                    "{marker}{separator}\x1b[2;38;5;244m{placeholder}\x1b[0m\r\n"
                )?;
            } else {
                for (index, row) in composer_rows(&draft, self.columns).iter().enumerate() {
                    if index == 0 {
                        write!(output, "{marker}{separator}{row}\r\n")?;
                    } else {
                        write!(output, "  {row}\r\n")?;
                    }
                }
            }
            if self.emulation == Emulation::Codex {
                if self.render_busy {
                    write!(
                        output,
                        "\r\n  fixture-model high · /fixture/workspace\r\n  tab to queue message\r\n"
                    )?;
                } else if self.state["received"].as_u64().unwrap_or(0) > 0 && self.columns >= 60 {
                    write!(
                        output,
                        "\r\n  \x1b[38;5;223mfixture-model xhigh\x1b[39m · \x1b[38;5;151m~/workspace\x1b[39m · \x1b[38;5;225mReturn FIXTURE…\r\n\x1b[39m  \x1b[1m?\x1b[0m for shortcuts     ⚠ \x1b[38;5;179m3 warnings\x1b[39m · \x1b[1mf2\x1b[0m to view\r\n"
                    )?;
                } else if draft.is_empty() {
                    write!(
                        output,
                        "\r\n  fixture-model xhigh · /fixture/workspace\r\n  ? for shortcuts\r\n"
                    )?;
                } else {
                    let status = if self.columns < 60 {
                        "fixture · /work"
                    } else {
                        "fixture-model high · /fixture/workspace"
                    };
                    write!(
                        output,
                        "\r\n  \x1b[38;5;223m{status}\x1b[39m\r\n{}⚠ \x1b[38;5;179m2 warnings\x1b[39m · \x1b[1mf2\x1b[0m to view\r\n",
                        " ".repeat(self.columns.saturating_sub(25))
                    )?;
                }
            } else if self.emulation == Emulation::Claude {
                let hint = if self.collapse_paste && !draft.is_empty() {
                    "  paste again to expand"
                } else if self.collapse_paste && self.placeholder_version > 0 {
                    "  ● high · /effort"
                } else {
                    "? for shortcuts"
                };
                write!(output, "{}\r\n{hint}\r\n", "─".repeat(self.columns))?;
            }
        }
        output.flush()
    }

    fn turn(
        &mut self,
        prompt: &str,
        input: &Receiver<u8>,
        output: &mut impl Write,
    ) -> io::Result<()> {
        self.turn_once(prompt, input, output, false)
    }

    fn turn_once(
        &mut self,
        prompt: &str,
        input: &Receiver<u8>,
        output: &mut impl Write,
        continuation: bool,
    ) -> io::Result<()> {
        if matches!(self.emulation, Emulation::Claude | Emulation::Codex)
            && (matches!(prompt.trim(), "/clear" | "/new")
                || prompt.trim() == "/reset" && self.emulation == Emulation::Claude)
        {
            let pending_user = self.directory.join("clear-intervening-user");
            let intervening = pending_user.is_file();
            if intervening {
                fs::remove_file(pending_user)?;
                let text = "intervening native input";
                self.state["received"] = json!(self.state["received"].as_u64().unwrap_or(0) + 1);
                append(
                    &self.directory.join("stub-received.jsonl"),
                    &json!({"text":text}),
                )?;
                self.message("user", text)?;
                self.message("assistant", "intervening native reply")?;
            }
            if !intervening {
                self.hook("SessionEnd", json!({"reason":"clear"}))?;
            }
            self.state["clear_count"] = json!(self.state["clear_count"].as_u64().unwrap_or(0) + 1);
            self.state["draft"] = json!("");
            self.state["previous_session_id"] = json!(self.session);
            self.session = new_session();
            self.held.clear();
            self.transcript.set_file_name(match self.emulation {
                Emulation::Codex => format!("rollout-{}.jsonl", self.session),
                Emulation::Claude | Emulation::Stub => format!("{}.jsonl", self.session),
            });
            self.state["bootstrap_written"] = json!(false);
            self.state["session_id"] = json!(self.session);
            self.state["tokens"] = json!(0);
            self.state["last_message"] = json!("");
            self.state["status"] = json!("idle");
            self.session_on_input = true;
            self.resume = false;
            self.save()?;
            self.hook("SessionStart", json!({"source":"clear"}))?;
            self.draw(output)?;
            return Ok(());
        }
        if !continuation {
            self.state["received"] = json!(self.state["received"].as_u64().unwrap_or(0) + 1);
            append(
                &self.directory.join("stub-received.jsonl"),
                &json!({"text":prompt}),
            )?;
        }
        if self.crash_on_input {
            self.exit = Some(17);
            return Ok(());
        }
        if self.hold_receipt {
            self.hold_receipt = false;
            self.state["status"] = json!("busy");
            self.state["draft"] = json!("");
            self.save()?;
            self.draw(output)?;
            let deadline = Instant::now() + Duration::from_secs(60);
            while !self.directory.join("release-receipt").is_file() {
                if Instant::now() >= deadline {
                    return Err(io::Error::other("receipt release deadline"));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if self.session_on_input {
            self.session_on_input = false;
            self.activate()?;
        }
        self.state["status"] = json!("busy");
        self.state["draft"] = json!("");
        if self.emulation == Emulation::Codex {
            let turn = format!("fixture-turn-{}", self.state["received"]);
            self.event("event_msg", json!({"type":"task_started","turn_id":turn}))?;
            if self.resume && self.resume_context {
                append(
                    &self.transcript,
                    &json!({"type":"response_item","timestamp":timestamp(),"payload":{"type":"message","id":"fixture-resume-context","role":"user","content":[{"type":"input_text","text":"synthetic changed project instructions"}],"internal_chat_message_metadata_passthrough":{"turn_id":turn,"content_item_kinds":["agents_md.instructions"]}},"metadata":{"client_authored":false,"mcp_attribution":{"status":"none"}}}),
                )?;
                self.event("response_item", json!({"type":"message","id":"fixture-resume-environment","role":"user","content":[{"type":"input_text","text":"synthetic changed environment context"}],"internal_chat_message_metadata_passthrough":{"turn_id":turn,"content_item_kinds":["environments.environment_context"]}}))?;
            } else if self.state["bootstrap_written"] != true {
                self.event("response_item", json!({"type":"message","id":"fixture-bootstrap","role":"user","content":[{"type":"input_text","text":"synthetic project instructions"},{"type":"input_text","text":"synthetic environment context"}],"internal_chat_message_metadata_passthrough":{"turn_id":turn,"content_item_kinds":["agents_md.instructions","environments.environment_context"]}}))?;
                self.state["bootstrap_written"] = json!(true);
            }
            self.event("world_state", json!({"full":true,"state":{}}))?;
            self.event("turn_context", json!({"turn_id":turn,"cwd":self.cwd}))?;
        }
        let mut recorded = false;
        if let Some(case) = self.receipt_case.take() {
            match case.as_str() {
                "mismatch" => {
                    self.message("user", &"different complete native input ".repeat(2048))?
                }
                "multiblock" => {
                    if self.emulation == Emulation::Claude {
                        append(
                            &self.transcript,
                            &json!({"type":"user","sessionId":self.session,"timestamp":timestamp(),"uuid":"unrepresentable-input","message":{"content":[{"type":"text","text":prompt},{"type":"text","text":"different remaining input"}]}}),
                        )?;
                    } else {
                        self.event("response_item", json!({"type":"message","role":"user","content":[{"type":"input_text","text":prompt},{"type":"input_text","text":"different remaining input"}]}))?;
                    }
                }
                "limit" => {
                    for _ in 0..1025 {
                        if self.emulation == Emulation::Claude {
                            append(
                                &self.transcript,
                                &json!({"type":"system","subtype":"session_start","sessionId":self.session,"timestamp":timestamp()}),
                            )?;
                        } else {
                            self.event("event_msg", json!({"type":"task_started"}))?;
                        }
                    }
                }
                "oversize" => self.message("user", &"x".repeat(524_288))?,
                "unbound" => {
                    for index in 0..1025 {
                        self.message("assistant", &format!("synthetic history event {index}"))?;
                    }
                }
                "partial" => {
                    let record = if self.emulation == Emulation::Claude {
                        json!({"type":"user","sessionId":self.session,"timestamp":timestamp(),"uuid":format!("partial-{}", self.state["received"]),"message":{"content":[{"type":"text","text":prompt}]}})
                    } else {
                        json!({"type":"response_item","timestamp":timestamp(),"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":prompt}]}})
                    };
                    let mut file = OpenOptions::new().append(true).open(&self.transcript)?;
                    serde_json::to_writer(&mut file, &record)?;
                    file.flush()?;
                    self.state["receipt_partial"] = json!(true);
                    self.save()?;
                    let deadline = Instant::now() + Duration::from_secs(60);
                    while !self.directory.join("release-partial").is_file() {
                        if Instant::now() >= deadline {
                            return Err(io::Error::other("partial receipt release deadline"));
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    file.write_all(b"\n")?;
                    recorded = true;
                }
                _ => return Err(io::Error::other("unknown native receipt fixture")),
            }
        }
        let native = if self.collapse_paste {
            if self.emulation == Emulation::Claude {
                format!(
                    "\n\n<pasted_content id=\"{}\">\n{}\n</pasted_content id=\"{}\">\n",
                    self.state["received"],
                    prompt.replace('\t', "    "),
                    self.state["received"]
                )
            } else {
                prompt
                    .replace("\r\n", "\n")
                    .replace('\t', "    ")
                    .trim()
                    .to_owned()
            }
        } else {
            prompt.to_owned()
        };
        if !recorded {
            self.message("user", &native)?;
        }
        self.save()?;
        if self.delayed_start {
            self.delayed_start = false;
            self.hook("SessionStart", json!({"source":"startup"}))?;
        }
        self.hook("UserPromptSubmit", json!({"prompt":prompt}))?;
        if self.emulation == Emulation::Codex {
            self.event("event_msg", json!({"type":"task_started"}))?;
        }
        self.draw(output)?;
        if prompt == "/compact" {
            self.hook("PreCompact", json!({"trigger":"manual"}))?;
            self.state["tokens"] = json!(0);
        }
        let mut lost_end = false;
        for line in prompt.lines() {
            let (directive, arg) = line.split_once(' ').unwrap_or((line, ""));
            match directive {
                "@lose-end" => lost_end = true,
                "@await-end" => {
                    if arg.is_empty()
                        || !arg
                            .bytes()
                            .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
                    {
                        return Err(io::Error::other("invalid turn release marker"));
                    }
                    self.state["await_end"] = json!(arg);
                    self.render_busy = true;
                    self.save()?;
                    self.draw(output)?;
                    let deadline = Instant::now() + Duration::from_secs(120);
                    while !self.directory.join(arg).is_file() {
                        if Instant::now() >= deadline {
                            return Err(io::Error::other("turn release deadline"));
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    fs::remove_file(self.directory.join(arg))?;
                    self.state["await_end"] = Value::Null;
                    self.render_busy = false;
                }
                "@busy" => {
                    let duration = arg
                        .parse::<f64>()
                        .ok()
                        .and_then(|number| Duration::try_from_secs_f64(number).ok())
                        .ok_or_else(|| io::Error::other("invalid busy duration"))?;
                    let began = Instant::now();
                    while began.elapsed() < duration {
                        match input.recv_timeout(
                            Duration::from_millis(50).min(duration.saturating_sub(began.elapsed())),
                        ) {
                            Ok(27 | 3) => break,
                            Ok(byte) => {
                                if self.queued.len() >= 16 * 1024 * 1024 {
                                    return Err(io::Error::other("TUI queued input exceeds bound"));
                                }
                                self.queued.push_back(byte);
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                            Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(
                                Duration::from_millis(50)
                                    .min(duration.saturating_sub(began.elapsed())),
                            ),
                        }
                    }
                }
                "@reply" => self.state["last_message"] = json!(arg),
                "@tokens" => {
                    self.state["tokens"] = json!(arg.parse::<u64>().map_err(io::Error::other)?)
                }
                "@handoff" => fs::write(
                    self.directory.join("handoff.md"),
                    self.state["last_message"]
                        .as_str()
                        .filter(|text| !text.is_empty())
                        .unwrap_or("Continue the current task."),
                )?,
                "@draft" => self.state["draft"] = json!(arg),
                "@nosubmit" => self.nosubmit = true,
                "@dialog" => {
                    if !["permission", "question", "trust", "login", "bypass_confirm"]
                        .contains(&arg)
                    {
                        return Err(io::Error::other("invalid dialog kind"));
                    }
                    self.dialog = Some(arg.into());
                    self.selected = 1;
                    self.state["status"] = json!("waiting");
                    self.hook("Notification",json!({"notification_type":if arg=="permission" {"permission_prompt"} else {arg},"message":format!("Waiting for {arg}")}))?;
                }
                "@hold" => self.held.push(
                    OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&self.transcript)?,
                ),
                "@spawn" => {
                    let argv = words(arg)?;
                    if let Some(first) = argv.first() {
                        self.children.push(
                            Command::new(first)
                                .args(&argv[1..])
                                .stdin(Stdio::null())
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .spawn()?,
                        );
                    }
                }
                "@ask" | "@lane" => {
                    let binary = std::env::var_os("AIRSHIP_BIN")
                        .map(PathBuf::from)
                        .unwrap_or(std::env::current_exe()?);
                    let argv = if directive == "@ask" {
                        let (question, rec) = arg.split_once('|').unwrap_or((arg, ""));
                        vec![
                            "ask".into(),
                            "--question".into(),
                            question.trim().into(),
                            "--rec".into(),
                            rec.trim().into(),
                        ]
                    } else {
                        let mut argv = vec!["lane".into()];
                        let words = words(arg)?;
                        let framework = std::env::var("AIRSHIP_FRAMEWORK").ok().or_else(|| {
                            let home = std::env::var_os("AIRSHIP_HOME").map(PathBuf::from)?;
                            let path = if home.join("config.json").exists() {
                                home.join("config.json")
                            } else {
                                home.join("host.json")
                            };
                            let value = fs::read(path)
                                .ok()
                                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())?;
                            value["framework"]
                                .as_str()
                                .or_else(|| value["settings"]["framework"].as_str())
                                .map(str::to_owned)
                        });
                        if framework.as_deref() == Some("none")
                            && words.first().is_some_and(|word| word != "run")
                        {
                            argv.push("run".into());
                            argv.push(words[0].clone());
                            argv.push("--".into());
                            argv.extend(words.into_iter().skip(1));
                        } else {
                            argv.extend(words);
                        }
                        argv
                    };
                    let mut child = Command::new(binary)
                        .args(argv)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()?;
                    let began = Instant::now();
                    while child.try_wait()?.is_none() {
                        if began.elapsed() >= Duration::from_secs(15) {
                            child.kill()?;
                            child.wait()?;
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                "@exit" => self.exit = Some(arg.parse::<u8>().map_err(io::Error::other)?),
                _ => {}
            }
        }
        let last = self.state["last_message"].as_str().unwrap_or("").to_owned();
        self.message("assistant", &last)?;
        if self.emulation == Emulation::Codex {
            self.event("token_usage_record", json!({"session_id":self.session,"turn_id":format!("fixture-turn-{}", self.state["received"]),"usage":{}}))?;
            self.event("event_msg",json!({"type":"token_count","info":{"last_token_usage":{"input_tokens":self.state["tokens"]},"total_token_usage":{"input_tokens":self.state["tokens"]}}}))?;
            if !lost_end {
                self.event(
                    "event_msg",
                    json!({"type":"task_complete","last_agent_message":last}),
                )?;
            }
        }
        if self.dialog.is_none() {
            self.state["status"] = json!("idle");
        }
        self.save()?;
        if self.headless {
            let events = if self.emulation == Emulation::Codex {
                vec![
                    json!({"type":"item.completed","item":{"type":"agent_message","text":last}}),
                    json!({"type":"turn.completed","usage":{"input_tokens":self.state["tokens"]}}),
                ]
            } else {
                vec![
                    json!({"type":"assistant","session_id":self.session,"message":{"content":[{"type":"text","text":last}],"usage":{"input_tokens":self.state["tokens"]}}}),
                    json!({"type":"result","session_id":self.session,"result":last,"usage":{"input_tokens":self.state["tokens"]}}),
                ]
            };
            for event in events {
                serde_json::to_writer(&mut *output, &event)?;
                output.write_all(b"\n")?;
            }
        }
        let response = if lost_end {
            self.state["lost_turn_ends"] =
                json!(self.state["lost_turn_ends"].as_u64().unwrap_or(0) + 1);
            self.save()?;
            None
        } else {
            self.hook("Stop", json!({"last_assistant_message":last}))?
        };
        self.draw(output)?;
        if !continuation
            && self.exit.is_none()
            && let Some(reason) = response
                .as_ref()
                .filter(|value| value["decision"] == "block")
                .and_then(|value| value["reason"].as_str())
                .filter(|reason| !reason.is_empty())
        {
            self.turn_once(reason, input, output, true)?;
        }
        Ok(())
    }

    fn trust_header(&mut self) -> io::Result<()> {
        self.activate()?;
        self.state["trust_header"] = json!(true);
        self.save()?;
        let until = Instant::now() + Duration::from_secs(20);
        while !self.directory.join("trust-header-release").exists() {
            if Instant::now() >= until {
                return Err(io::Error::other("trust header release timed out"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    pub fn run(&mut self, input: &Receiver<u8>, output: &mut impl Write) -> io::Result<u8> {
        if let Some(mode) = self.startup_source.take() {
            if self.emulation != Emulation::Codex || !self.session_on_input {
                return Err(io::Error::other(
                    "startup source requires deferred native session",
                ));
            }
            let parent = self
                .transcript
                .parent()
                .ok_or_else(|| io::Error::other("source parent"))?;
            let neighbor = parent.join("rollout-11111111-2222-4333-8444-555555555555.jsonl");
            fs::write(
                &neighbor,
                format!(
                    "{}\n",
                    json!({"type":"session_meta","payload":{"id":"11111111-2222-4333-8444-555555555555","cwd":self.cwd}})
                ),
            )?;
            let neighbor_reader = if mode == "disappear" {
                None
            } else {
                Some(File::open(&neighbor)?)
            };
            let source_id = if mode == "bound-loss" {
                "bbbbbbbb-bbbb-4ccc-8ddd-eeeeeeeeeeee"
            } else {
                "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"
            };
            let partial = parent.join(format!("rollout-{source_id}.jsonl"));
            let mut writer = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&partial)?;
            writer.write_all(b"{\"type\":\"session_meta\",\"payload\":")?;
            if mode == "bound-loss" {
                serde_json::to_writer(&mut writer, &json!({"id":source_id,"cwd":self.cwd}))?;
                writer.write_all(b"}\n")?;
                self.session = source_id.into();
                self.transcript = partial.clone();
                self.state["session_id"] = json!(self.session);
                self.session_on_input = false;
            }
            self.state["startup_source"] = json!(mode);
            self.save()?;
            self.draw(output)?;
            let until = Instant::now() + Duration::from_secs(30);
            while !self.directory.join("source-release").exists() {
                if Instant::now() >= until {
                    return Err(io::Error::other("startup source release timed out"));
                }
                match input.recv_timeout(Duration::from_millis(20)) {
                    Ok(_) => return Err(io::Error::other("input arrived during partial source")),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(error) => return Err(io::Error::other(error)),
                }
            }
            drop(neighbor_reader);
            if mode == "complete" {
                serde_json::to_writer(&mut writer, &json!({"id":source_id,"cwd":self.cwd}))?;
                writer.write_all(b"}\n")?;
                self.session = source_id.into();
                self.transcript = partial;
                self.state["session_id"] = json!(self.session);
                self.session_on_input = false;
                self.held.push(writer);
            } else if mode == "bound-loss" {
                drop(writer);
                self.state["source_released"] = json!(true);
                self.save()?;
                let until = Instant::now() + Duration::from_secs(30);
                while !self.directory.join("source-restore").exists() {
                    if Instant::now() >= until {
                        return Err(io::Error::other("source restore timed out"));
                    }
                    match input.recv_timeout(Duration::from_millis(20)) {
                        Ok(_) => {
                            return Err(io::Error::other("input arrived after bound source loss"));
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(error) => return Err(io::Error::other(error)),
                    }
                }
                self.held
                    .push(OpenOptions::new().append(true).open(partial)?);
            } else {
                drop(writer);
                fs::remove_file(partial)?;
            }
            self.state["source_released"] = json!(true);
            self.save()?;
        }
        if self.startup_login {
            self.dialog = Some("login".into());
            self.draw(output)?;
            let until = Instant::now() + Duration::from_secs(30);
            while !self.directory.join("login-complete").exists() {
                if Instant::now() >= until {
                    return Err(io::Error::other("synthetic login completion timed out"));
                }
                match input.recv_timeout(Duration::from_millis(20)) {
                    Ok(_) => return Err(io::Error::other("input arrived before login completed")),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(error) => return Err(io::Error::other(error)),
                }
            }
            self.dialog = None;
            self.state["login_complete"] = json!(true);
            self.save()?;
        }
        if self.startup_trust {
            self.dialog = Some("trust".into());
            if !self.trust_draw_delay.is_zero() && self.emulation == Emulation::Codex {
                let original = self.trust_path.take();
                self.trust_path = Some(format!("{}…", self.cwd.display()));
                self.draw(output)?;
                let until = Instant::now() + self.trust_draw_delay;
                while Instant::now() < until {
                    match input.recv_timeout(Duration::from_millis(20)) {
                        Ok(_) => {
                            return Err(io::Error::other(
                                "input arrived before trust path was complete",
                            ));
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                        Err(error) => return Err(io::Error::other(error)),
                    }
                }
                self.trust_path = original;
            }
            self.draw(output)?;
            let mut escape = Vec::new();
            loop {
                let byte = input
                    .recv_timeout(Duration::from_secs(30))
                    .map_err(io::Error::other)?;
                if byte == 27 || !escape.is_empty() {
                    escape.push(byte);
                    if escape == b"\x1b[A" || escape == b"\x1b[B" {
                        append(
                            &self.directory.join("stub-trust-navigation.jsonl"),
                            &json!({"key":if byte==b'A' {"Up"} else {"Down"}}),
                        )?;
                        self.selected = if byte == b'A' { 1 } else { 2 };
                        escape.clear();
                        if self.header_on_navigation {
                            self.header_on_navigation = false;
                            self.trust_header()?;
                        }
                        self.draw(output)?;
                        self.state["trust_navigation_ready"] = json!(true);
                        self.save()?;
                    }
                    if escape.len() > 3 {
                        return Err(io::Error::other("unsupported trust key"));
                    }
                } else if matches!(byte, b'\r' | b'\n') {
                    append(
                        &self.directory.join("stub-trust-keys.jsonl"),
                        &json!({"choice":self.selected}),
                    )?;
                    self.state["choices"] = json!([{"kind":"trust","choice":self.selected}]);
                    let accepted = if self.emulation == Emulation::Claude {
                        2
                    } else {
                        1
                    };
                    if self.selected != accepted {
                        self.save()?;
                        return Ok(0);
                    }
                    if self.workspace_trust && self.emulation == Emulation::Codex {
                        let home = std::env::var_os("HOME")
                            .ok_or_else(|| io::Error::other("HOME unavailable"))?;
                        let directory = std::env::var_os("CODEX_HOME")
                            .map(PathBuf::from)
                            .unwrap_or_else(|| PathBuf::from(home).join(".codex"));
                        fs::create_dir_all(&directory)?;
                        let mut file = OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(directory.join("config.toml"))?;
                        writeln!(
                            file,
                            "\n[projects.{}]\ntrust_level = \"trusted\"",
                            serde_json::to_string(&self.cwd.to_string_lossy())?
                        )?;
                        file.sync_all()?;
                    }
                    if self.header_on_trust {
                        self.trust_header()?;
                    }
                    self.dialog = None;
                    self.startup_trust = false;
                    if self.trust_after_accept {
                        self.dialog = Some("login".into());
                        self.draw(output)?;
                        if input.recv_timeout(Duration::from_secs(30)).is_ok() {
                            return Err(io::Error::other("input arrived at post-trust login"));
                        }
                        return Ok(0);
                    }
                    if !self.session_on_input {
                        self.activate()?;
                    }
                    break;
                } else {
                    return Err(io::Error::other("input arrived before trust confirmation"));
                }
            }
        }
        let start = if self.session.is_empty() || self.delayed_start || self.missing_start {
            None
        } else {
            self.hook(
                "SessionStart",
                json!({"source":if self.resume {"resume"}else{"startup"}}),
            )?
        };
        if let Some(context) = start
            .as_ref()
            .and_then(|value| value["hookSpecificOutput"]["additionalContext"].as_str())
        {
            append(
                &self.directory.join("stub-received.jsonl"),
                &json!({"text":context,"via":"hook_session_start"}),
            )?;
        }
        if self.headless {
            let start = if self.emulation == Emulation::Codex {
                json!({"type":"thread.started","thread_id":self.session})
            } else {
                json!({"type":"system","subtype":"init","session_id":self.session})
            };
            serde_json::to_writer(&mut *output, &start)?;
            output.write_all(b"\n")?;
            if self.initial.is_none() {
                let bytes: Vec<_> = input.iter().take(16 * 1024 * 1024 + 1).collect();
                if bytes.len() > 16 * 1024 * 1024 {
                    return Err(io::Error::other("TUI input exceeds bound"));
                }
                self.initial = Some(String::from_utf8(bytes).map_err(io::Error::other)?);
            }
        }
        if let Some(prompt) = self.initial.take() {
            self.turn(&prompt, input, output)?;
        }
        if self.crash_before_input {
            self.save()?;
            self.draw(output)?;
            return Ok(17);
        }
        if self.headless {
            if let Some(path) = &self.last_output {
                fs::write(path, self.state["last_message"].as_str().unwrap_or(""))?;
            }
            self.hook("SessionEnd", json!({"reason":"exit"}))?;
            return Ok(self.exit.unwrap_or(0));
        }
        self.draw(output)?;
        let mut pending = Vec::new();
        let mut escape = Vec::new();
        let mut pasted = false;
        let mut pending_source = Vec::new();
        while self.exit.is_none() {
            if self.directory.join("prepaste-source").exists()
                && self.state["prepaste_source"].is_null()
            {
                self.activate()?;
                let row = match self.emulation {
                    Emulation::Claude | Emulation::Stub => {
                        json!({"type":"mode","sessionId":self.session,"mode":"synthetic"})
                    }
                    Emulation::Codex => {
                        json!({"type":"session_meta","payload":{"id":self.session,"cwd":self.cwd}})
                    }
                };
                let mut bytes = serde_json::to_vec(&row)?;
                bytes.push(b'\n');
                pending_source = bytes.split_off(bytes.len() / 2);
                fs::OpenOptions::new()
                    .append(true)
                    .open(&self.transcript)?
                    .write_all(&bytes)?;
                self.state["prepaste_source"] = json!(true);
                self.save()?;
            } else if !self.directory.join("prepaste-source").exists() && !pending_source.is_empty()
            {
                fs::OpenOptions::new()
                    .append(true)
                    .open(&self.transcript)?
                    .write_all(&pending_source)?;
                pending_source.clear();
                self.state["prepaste_source"] = json!(false);
                self.save()?;
            }
            let busy = self.directory.join("prepaste-busy").exists();
            if self.render_busy != busy {
                self.render_busy = busy;
                self.state["prepaste_busy"] = json!(busy);
                self.state["status"] = json!(if busy { "busy" } else { "idle" });
                self.save()?;
                self.draw(output)?;
            }
            let byte = match self
                .queued
                .pop_front()
                .map(Ok)
                .unwrap_or_else(|| input.recv_timeout(Duration::from_millis(20)))
            {
                Ok(byte) => byte,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if byte == 27 || !escape.is_empty() {
                escape.push(byte);
                match escape.as_slice() {
                    b"\x1b[200~" => {
                        pasted = true;
                        escape.clear();
                    }
                    b"\x1b[201~" => {
                        pasted = false;
                        self.state["draft"] = json!(String::from_utf8_lossy(&pending));
                        self.save()?;
                        self.state["paste_count"] =
                            json!(self.state["paste_count"].as_u64().unwrap_or(0) + 1);
                        append(&self.directory.join("stub-paste.jsonl"), &json!({}))?;
                        self.save()?;
                        if self.header_on_paste {
                            self.header_on_paste = false;
                            self.activate()?;
                            self.render_busy = true;
                            self.state["header_on_paste"] = json!(true);
                            self.save()?;
                            self.draw(output)?;
                            let until = Instant::now() + Duration::from_secs(12);
                            while !self.directory.join("release-header").exists() {
                                if Instant::now() >= until {
                                    return Err(io::Error::other(
                                        "native header evidence was not released",
                                    ));
                                }
                                std::thread::sleep(Duration::from_millis(20));
                            }
                            self.render_busy = false;
                            self.state["status"] = json!("idle");
                            self.save()?;
                        }
                        if self.source_loss_on_paste {
                            self.source_loss_on_paste = false;
                            self.held.clear();
                            let retained = self.directory.join("lost-source.jsonl");
                            fs::rename(&self.transcript, &retained)?;
                            self.state["source_lost"] = json!(true);
                            self.save()?;
                            let until = Instant::now() + Duration::from_secs(30);
                            while !self.directory.join("source-restore").exists() {
                                if Instant::now() >= until {
                                    return Err(io::Error::other(
                                        "pasted source restore timed out",
                                    ));
                                }
                                match input.recv_timeout(Duration::from_millis(20)) {
                                    Ok(_) => {
                                        return Err(io::Error::other(
                                            "input arrived after pasted source loss",
                                        ));
                                    }
                                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                                    Err(error) => return Err(io::Error::other(error)),
                                }
                            }
                            fs::rename(retained, &self.transcript)?;
                            if self.emulation == Emulation::Codex {
                                self.held
                                    .push(OpenOptions::new().append(true).open(&self.transcript)?);
                            }
                            self.state["source_restored"] = json!(true);
                            self.save()?;
                        }
                        if self.source_conflict_on_paste {
                            self.source_conflict_on_paste = false;
                            self.activate()?;
                            let other = new_session();
                            let record = match self.emulation {
                                Emulation::Claude | Emulation::Stub => {
                                    json!({"type":"mode","sessionId":other,"mode":"synthetic"})
                                }
                                Emulation::Codex => {
                                    json!({"type":"session_meta","payload":{"id":other,"cwd":self.cwd}})
                                }
                            };
                            append(&self.transcript, &record)?;
                            self.state["source_conflict"] = json!(true);
                            self.save()?;
                        }
                        for (duration, busy) in [(self.paste_busy, true), (self.paste_torn, false)]
                        {
                            if duration.is_zero() {
                                continue;
                            }
                            self.render_busy = busy;
                            self.render_torn = !busy;
                            self.state["status"] = json!(if busy { "busy" } else { "idle" });
                            self.state[if busy { "busy_drawn" } else { "torn_drawn" }] =
                                json!(true);
                            self.save()?;
                            self.draw(output)?;
                            if busy && self.paste_busy_hook {
                                self.hook("PreCompact", json!({"trigger":"manual"}))?;
                            }
                            let until = Instant::now() + duration;
                            while Instant::now() < until {
                                while let Ok(byte) = input.try_recv() {
                                    self.state["transition_input_bytes"] = json!(
                                        self.state["transition_input_bytes"].as_u64().unwrap_or(0)
                                            + 1
                                    );
                                    self.queued.push_back(byte);
                                }
                                std::thread::sleep(Duration::from_millis(10));
                            }
                            if busy && self.paste_busy_hook {
                                self.render_busy = false;
                                self.state["status"] = json!("idle");
                                self.draw(output)?;
                                let until = Instant::now() + Duration::from_millis(350);
                                while Instant::now() < until {
                                    while let Ok(byte) = input.try_recv() {
                                        self.state["transition_input_bytes"] = json!(
                                            self.state["transition_input_bytes"]
                                                .as_u64()
                                                .unwrap_or(0)
                                                + 1
                                        );
                                        self.queued.push_back(byte);
                                    }
                                    std::thread::sleep(Duration::from_millis(10));
                                }
                                self.render_busy = true;
                                self.state["status"] = json!("busy");
                                self.draw(output)?;
                                let before =
                                    self.state["hook_successes"]["Stop"].as_u64().unwrap_or(0);
                                self.hook(
                                    "Stop",
                                    json!({"notification_type":"synthetic_render_ready"}),
                                )?;
                                if self.state["hook_successes"]["Stop"].as_u64().unwrap_or(0)
                                    <= before
                                {
                                    return Err(io::Error::other(
                                        "busy readiness hook did not complete",
                                    ));
                                }
                                self.state["busy_hook_completed"] = json!(true);
                                self.save()?;
                                let until = Instant::now() + Duration::from_secs(10);
                                while !self.directory.join("release-ready").exists() {
                                    while let Ok(byte) = input.try_recv() {
                                        self.state["transition_input_bytes"] = json!(
                                            self.state["transition_input_bytes"]
                                                .as_u64()
                                                .unwrap_or(0)
                                                + 1
                                        );
                                        self.queued.push_back(byte);
                                    }
                                    if Instant::now() >= until {
                                        return Err(io::Error::other(
                                            "readiness hook evidence was not released",
                                        ));
                                    }
                                    std::thread::sleep(Duration::from_millis(10));
                                }
                            }
                            self.render_busy = false;
                            self.render_torn = false;
                            self.state["status"] = json!("idle");
                            self.save()?;
                        }
                        if !self.paste_render_delay.is_zero() || self.never_render_paste {
                            let started = Instant::now();
                            self.render_pending = true;
                            self.state["render_pending"] = json!(true);
                            self.save()?;
                            self.placeholder_version = 1;
                            self.draw(output)?;
                            std::thread::sleep(self.paste_render_delay / 3);
                            self.placeholder_version = 2;
                            self.draw(output)?;
                            std::thread::sleep(self.paste_render_delay / 3);
                            self.render_pending = self.never_render_paste;
                            self.render_prefix = Some(
                                self.state["draft"].as_str().unwrap_or("").chars().count() / 2,
                            );
                            self.draw(output)?;
                            self.state["prefix_drawn"] = json!(!self.never_render_paste);
                            std::thread::sleep(self.paste_render_delay / 3);
                            self.render_prefix = None;
                            self.render_pending = self.never_render_paste;
                            self.state["render_pending"] = json!(self.render_pending);
                            self.state["render_delay_ms"] = json!(started.elapsed().as_millis());
                            self.save()?;
                        }
                        if self.edit_on_paste {
                            self.edit_on_paste = false;
                            pending = b"user edited draft".to_vec();
                            self.state["draft"] = json!("user edited draft");
                            self.save()?;
                        }
                        escape.clear();
                        self.draw(output)?;
                    }
                    b"\x1b[A" | b"\x1b[B" => {
                        self.selected = if byte == b'A' { 1 } else { 2 };
                        escape.clear();
                        self.draw(output)?;
                    }
                    _ if ![b"\x1b[200~".as_slice(), b"\x1b[201~", b"\x1b[A", b"\x1b[B"]
                        .iter()
                        .any(|sequence| sequence.starts_with(&escape)) =>
                    {
                        escape.clear();
                    }
                    _ => {}
                }
                continue;
            }
            if !pasted && matches!(byte, b'\r' | b'\n') {
                self.state["enter_count"] =
                    json!(self.state["enter_count"].as_u64().unwrap_or(0) + 1);
                append(&self.directory.join("stub-enter.jsonl"), &json!({}))?;
                self.save()?;
            }
            if self.dialog.is_some()
                && (matches!(byte, b'\n' | b'\r')
                    || self.emulation != Emulation::Codex && matches!(byte, b'1' | b'2'))
            {
                if matches!(byte, b'1' | b'2') {
                    self.selected = usize::from(byte - b'0');
                }
                let mut choices = self.state["choices"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                choices.push(json!({"kind":self.dialog.take(),"choice":self.selected}));
                self.state["choices"] = json!(choices);
                self.state["status"] = json!("idle");
                self.save()?;
                self.hook("Stop", json!({}))?;
                self.draw(output)?;
            } else if !pasted && matches!(byte, b'\r' | b'\n') {
                if self.nosubmit {
                    self.nosubmit = false;
                    self.save()?;
                    self.draw(output)?;
                    continue;
                }
                let prompt =
                    String::from_utf8(std::mem::take(&mut pending)).map_err(io::Error::other)?;
                self.turn(&prompt, input, output)?;
                pending = self.state["draft"]
                    .as_str()
                    .unwrap_or("")
                    .as_bytes()
                    .to_vec();
            } else if !pasted && byte == 3 {
                break;
            } else if !pasted && matches!(byte, 8 | 127) {
                pending.pop();
                while std::str::from_utf8(&pending).is_err() {
                    pending.pop();
                }
                self.state["draft"] = json!(String::from_utf8_lossy(&pending));
                self.draw(output)?;
            } else {
                if pending.len() >= 16 * 1024 * 1024 {
                    return Err(io::Error::other("TUI input exceeds bound"));
                }
                pending.push(byte);
            }
            if !pasted {
                self.state["draft"] = json!(String::from_utf8_lossy(&pending));
                self.save()?;
            }
        }
        self.hook("SessionEnd", json!({"reason":"exit"}))?;
        write!(output, "\x1b[?2004l")?;
        output.flush()?;
        Ok(self.exit.unwrap_or(0))
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        if let Some(record) = &self.record {
            let _ = fs::remove_file(record);
        }
        for child in &mut self.children {
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

pub fn input() -> Receiver<u8> {
    let (sender, receiver) = mpsc::sync_channel(16384);
    std::thread::spawn(move || {
        for byte in io::stdin().lock().bytes() {
            match byte {
                Ok(byte) if sender.send(byte).is_ok() => {}
                _ => break,
            }
        }
    });
    receiver
}

pub fn execute(args: &[String], directory: PathBuf) -> io::Result<u8> {
    if args.starts_with(&["auth".into(), "status".into()]) {
        writeln!(io::stdout().lock(), "{{\"loggedIn\":true}}")?;
        return Ok(0);
    }
    if args.iter().any(|arg| arg == "--version") {
        writeln!(io::stdout().lock(), "1.0.0")?;
        return Ok(0);
    }
    if args.iter().any(|arg| arg == "--help") {
        writeln!(
            io::stdout().lock(),
            "--permission-mode (acceptEdits, dontAsk, auto) --permission-prompts --effort (low, medium, high, xhigh, max) --approve-for-me"
        )?;
        return Ok(0);
    }
    use nix::sys::termios::{self, SetArg, Termios};
    struct TerminalMode(Option<Termios>);
    impl Drop for TerminalMode {
        fn drop(&mut self) {
            if let Some(mode) = &self.0 {
                let _ = termios::tcsetattr(io::stdin(), SetArg::TCSADRAIN, mode);
            }
        }
    }
    let original = if io::stdin().is_terminal() {
        Some(termios::tcgetattr(io::stdin()).map_err(io::Error::other)?)
    } else {
        None
    };
    let _restore = TerminalMode(original.clone());
    if let Some(mut mode) = original {
        termios::cfmakeraw(&mut mode);
        termios::tcsetattr(io::stdin(), SetArg::TCSADRAIN, &mode).map_err(io::Error::other)?;
    }
    Tui::prepare(args, directory)?.run(&input(), &mut io::stdout().lock())
}
