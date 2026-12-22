use super::*;

impl Tui {
    pub fn prepare(args: &[String], directory: PathBuf) -> io::Result<Self> {
        let mut emulation = Emulation::Stub;
        let mut session = None;
        let mut name = None;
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
        let mut composer_rows = usize::MAX;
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
                "--composer-rows" => {
                    composer_rows = value()?.parse::<usize>().map_err(io::Error::other)?.max(1)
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
                "-n" => name = Some(value()?.clone()),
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
            name,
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
            composer_rows,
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
}
