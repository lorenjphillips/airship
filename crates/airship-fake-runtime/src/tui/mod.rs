#[cfg(test)]
pub(crate) use render::folder_trust_frame;
mod prepare;
mod render;
mod session;
mod steer;
mod turn;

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
    name: Option<String>,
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
    composer_rows: usize,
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
                            let first = self.state["received"].as_u64().unwrap_or(0) == 0;
                            if duration.is_zero() || (first && !busy) {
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
                if !pasted {
                    self.state["draft"] = json!(String::from_utf8_lossy(&pending));
                    self.draw(output)?;
                }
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
    if args
        .windows(2)
        .any(|pair| pair == ["--emulate", "antigravity"])
    {
        return crate::antigravity::run(
            args,
            &directory,
            &mut io::stdin().lock(),
            &mut io::stdout().lock(),
            &mut io::stderr().lock(),
        );
    }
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
    if args == ["update"] {
        writeln!(io::stdout().lock(), "Synthetic runtime is up to date")?;
        return Ok(0);
    }
    if args.iter().any(|arg| arg == "--print") && args.iter().any(|arg| arg == "--input-format") {
        writeln!(
            io::stdout().lock(),
            "{}",
            serde_json::json!({"type":"control_response","response":{"subtype":"success","request_id":"commands","response":{
                "commands":[],"models":[{"value":"synthetic-latest","resolvedModel":"synthetic-9","displayName":"Synthetic",
                    "supportedEffortLevels":["low","medium","high","xhigh","max"]}]}}})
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
