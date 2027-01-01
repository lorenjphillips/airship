use super::*;

impl Tui {
    fn taken(&self, marker: &str, event: &str) -> bool {
        fs::remove_file(self.directory.join(format!("{marker}-{event}"))).is_ok()
    }

    fn read_held(&mut self, held: &mut Vec<String>) -> io::Result<()> {
        for text in std::mem::take(held) {
            let received = self.directory.join("stub-received.jsonl");
            append(&received, &json!({"text":text,"via":"turn"}))?;
            let id = new_session();
            if self.emulation == Emulation::Claude {
                let prompt = if self.collapse_paste && text.contains('\n') {
                    format!(
                        "<pasted_content id=\"{0}\">\n{text}\n</pasted_content id=\"{0}\">",
                        &id[..4]
                    )
                } else {
                    text
                };
                for record in [
                    json!({"type":"queue-operation","operation":"remove","sessionId":self.session,"timestamp":timestamp()}),
                    json!({"type":"attachment","sessionId":self.session,"timestamp":timestamp(),"uuid":id,"isSidechain":false,"attachment":{"type":"queued_command","prompt":prompt,"commandMode":"prompt","source_uuid":id,"delivery_id":id}}),
                ] {
                    append(&self.transcript, &record)?;
                }
            } else {
                self.message("user", &text)?;
            }
        }
        self.state["held"] = json!([]);
        self.save()
    }

    pub(super) fn work(
        &mut self,
        marker: &str,
        input: &Receiver<u8>,
        output: &mut impl Write,
    ) -> io::Result<Vec<String>> {
        let mut held = Vec::new();
        let mut draft = Vec::new();
        let mut escape = Vec::new();
        let mut pasted = false;
        self.render_busy = true;
        self.draw(output)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        while Instant::now() < deadline {
            if self.taken(marker, "step") {
                self.read_held(&mut held)?;
            }
            if self.taken(marker, "tool") {
                self.hook("PreToolUse", json!({"tool_name":"Bash","tool_use_id":"call-fixture","tool_input":{"command":"printf fixture"}}))?;
                self.hook("MessageDisplay", json!({"message_id":"preview-fixture","index":0,"final":false,"delta":"Running the fixture.\n"}))?;
            }
            if self.taken(marker, "tool-row") {
                append(
                    &self.transcript,
                    &json!({"type":"assistant","sessionId":self.session,"timestamp":timestamp(),"uuid":new_session(),"message":{"role":"assistant","content":[{"type":"text","text":"Running the fixture."},{"type":"tool_use","id":"call-fixture","name":"Bash","input":{"command":"printf fixture"}}]}}),
                )?;
            }
            if self.taken(marker, "dialog") {
                self.dialog = Some("permission".into());
                self.state["status"] = json!("waiting");
                self.save()?;
                self.hook("Notification", json!({"notification_type":"permission_prompt","message":"Waiting for permission"}))?;
                self.draw(output)?;
            }
            if self.taken(marker, "end") {
                break;
            }
            let byte = match input.recv_timeout(Duration::from_millis(30)) {
                Ok(byte) => byte,
                Err(_) if escape == [27] => {
                    if self.emulation == Emulation::Claude {
                        draft = std::mem::take(&mut held).join("\n").into_bytes();
                    }
                    break;
                }
                Err(_) => continue,
            };
            if byte == 27 || !escape.is_empty() {
                escape.push(byte);
                if escape.len() == 6 {
                    pasted = escape == b"\x1b[200~";
                    escape.clear();
                }
            } else if self.dialog.is_some() {
                if matches!(byte, b'\r' | b'\n') {
                    self.dialog = None;
                    self.state["status"] = json!("busy");
                    self.save()?;
                }
            } else if !pasted && matches!(byte, b'\r' | b'\n') {
                let text = String::from_utf8_lossy(&std::mem::take(&mut draft)).into_owned();
                if self.emulation == Emulation::Claude {
                    let record = json!({"type":"queue-operation","operation":"enqueue","sessionId":self.session,"timestamp":timestamp(),"content":text});
                    append(&self.transcript, &record)?;
                }
                held.push(text);
                self.state["held"] = json!(held);
            } else if !pasted && matches!(byte, 8 | 127) {
                draft.pop();
            } else {
                draft.push(byte);
            }
            if !pasted && escape.is_empty() {
                self.state["draft"] = json!(String::from_utf8_lossy(&draft));
                self.save()?;
                self.draw(output)?;
            }
        }
        self.state["draft"] = json!(String::from_utf8_lossy(&draft));
        self.state["held"] = json!([]);
        self.render_busy = false;
        Ok(held)
    }
}
