use super::*;

impl Tui {
    pub(super) fn turn(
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
        let deadline = Instant::now() + Duration::from_secs(60);
        while self.directory.join("hold-prompt-hook").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.hook("UserPromptSubmit", json!({"prompt":prompt}))?;
        let write_handoff = self.directory.join("write-handoff");
        if prompt.contains("handoff.md") && write_handoff.is_file() {
            fs::remove_file(write_handoff)?;
            fs::write(self.directory.join("handoff.md"), "Continue the task.")?;
        }
        if self.emulation == Emulation::Codex {
            self.event("event_msg", json!({"type":"task_started"}))?;
        }
        self.draw(output)?;
        if prompt == "/compact" {
            self.hook("PreCompact", json!({"trigger":"manual"}))?;
            self.state["tokens"] = json!(0);
        }
        let mut lost_end = false;
        let mut unread = Vec::new();
        for line in prompt.lines() {
            let (directive, arg) = line.split_once(' ').unwrap_or((line, ""));
            match directive {
                "@lose-end" => lost_end = true,
                "@work" => unread = self.work(arg, input, output)?,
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
                "@usage" => {
                    let (percent, seconds) = arg
                        .split_once(' ')
                        .and_then(|(percent, seconds)| {
                            Some((percent.parse::<f64>().ok()?, seconds.parse::<u64>().ok()?))
                        })
                        .filter(|(percent, _)| (0.0..=100.0).contains(percent))
                        .ok_or_else(|| io::Error::other("invalid usage directive"))?;
                    let resets_at = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs()
                        .saturating_add(seconds);
                    if self.emulation == Emulation::Codex {
                        let reached = (percent >= 100.0).then_some("primary_rate_limit_reached");
                        self.event("event_msg", json!({"type":"token_count","info":null,"rate_limits":{"limit_id":"codex","plan_type":"synthetic","rate_limit_reached_type":reached,"primary":{"used_percent":percent,"window_minutes":300,"resets_at":resets_at}}}))?;
                    } else {
                        self.hook("StatusLine", json!({"subscription_type":"synthetic","rate_limits":{"five_hour":{"used_percentage":percent,"resets_at":resets_at}}}))?;
                    }
                }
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
                    json!({"type":"result","session_id":self.session,"subtype":"success","is_error":false,"result":last,"usage":{"input_tokens":self.state["tokens"]}}),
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
        for text in unread {
            self.turn_once(&text, input, output, false)?;
        }
        Ok(())
    }

    pub(super) fn trust_header(&mut self) -> io::Result<()> {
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
}
