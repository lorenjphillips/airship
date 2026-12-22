use super::*;

impl Tui {
    pub(super) fn activate(&mut self) -> io::Result<()> {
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
            let named = match &self.name {
                Some(name) => vec![
                    json!({"type":"custom-title","sessionId":self.session,"customTitle":name}),
                    json!({"type":"agent-name","sessionId":self.session,"agentName":name}),
                ],
                None => vec![
                    json!({"type":"ai-title","sessionId":self.session,"aiTitle":"Synthetic generated title"}),
                ],
            };
            for record in named.into_iter().chain([
                json!({"type":"mode","sessionId":self.session,"mode":"synthetic"}),
                json!({"type":"permission-mode","sessionId":self.session,"permissionMode":"synthetic"}),
                json!({"type":"atis-latch","sessionId":self.session,"atis":"synthetic-latch"}),
                json!({"type":"bridge-session","sessionId":self.session,"bridgeSessionId":"synthetic-bridge","lastSequenceNum":0,"ownerAccountUuid":"synthetic-account","ownerOrganizationUuid":"synthetic-organization"}),
                json!({"type":"file-history-snapshot","messageId":"synthetic-snapshot","snapshot":{},"isSnapshotUpdate":false}),
                json!({"type":"api-request-blob","sessionId":self.session,"hash":"synthetic-context","message":{"role":"user","content":"synthetic bootstrap snapshot"}}),
                json!({"type":"future-setting","sessionId":self.session,"enabled":true}),
            ]) {
                append(&self.transcript, &record)?;
            }
        }
        self.save()
    }

    pub(super) fn save(&self) -> io::Result<()> {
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

    pub(super) fn event(&mut self, kind: &str, payload: Value) -> io::Result<()> {
        append(
            &self.transcript,
            &json!({"type":kind,"timestamp":timestamp(),"payload":payload}),
        )
    }

    pub(super) fn message(&mut self, role: &str, text: &str) -> io::Result<()> {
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

    pub(super) fn hook(&mut self, event: &str, extra: Value) -> io::Result<Option<Value>> {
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
        let commands: Vec<String> = if event == "StatusLine" {
            self.settings["statusLine"]["command"]
                .as_str()
                .map(String::from)
                .into_iter()
                .collect()
        } else {
            self.settings["hooks"][event]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|group| group["hooks"].as_array().into_iter().flatten())
                .filter(|hook| hook["type"] == "command")
                .filter_map(|hook| hook["command"].as_str())
                .map(String::from)
                .collect()
        };
        for command in &commands {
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
}
