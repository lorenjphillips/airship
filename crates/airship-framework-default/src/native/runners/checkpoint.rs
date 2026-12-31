use super::*;

pub(super) fn load(dir: &Path, spec: &Value) -> Result<Value> {
    let id = text(spec, "unit_id", "");
    if id.is_empty() {
        return Err("missing runner identity".into());
    }
    let path = dir.join("runner.json");
    let saved = read(&path);
    if spec["resume"] == true && path.try_exists().map_err(|e| e.to_string())? {
        if saved["unit_id"] != id || !saved["steps"].is_object() {
            return Err("cannot verify runner checkpoint identity; inspect before recovery".into());
        }
        return Ok(saved);
    }
    if saved["unit_id"] == id {
        return Err("existing runner checkpoint requires a resume".into());
    }
    let fresh = json!({"unit_id":id,"steps":{}});
    save(&path, &fresh)?;
    Ok(fresh)
}

fn storage_failure(error: &Value) -> bool {
    match error["code"].as_str() {
        Some("store_busy") => true,
        Some("internal") => {
            let message = text(error, "message", "");
            matches!(
                message,
                "Storage database failure" | "Storage serialization failure"
            ) || ["Storage IO failure (", "Storage database failure ("]
                .iter()
                .any(|prefix| {
                    message
                        .strip_prefix(prefix)
                        .and_then(|cause| cause.strip_suffix(')'))
                        .is_some_and(|cause| !cause.is_empty() && !cause.contains(['(', ')', '\n']))
                })
        }
        _ => false,
    }
}

impl<H: Host> Runner<'_, H> {
    pub(super) fn check_review_checkpoint(&mut self) -> Result<()> {
        let steps = &self.state["steps"];
        if let Some(agent) = steps.get("agent") {
            let message = agent["text"].as_str().ok_or("Invalid review checkpoint")?;
            if review_verdict(message).is_ok() {
                return Ok(());
            }
        }
        if self.state.get("pending_delivery").is_some() || steps.get("post").is_some() {
            return Err(
                "Review delivery already attempted. Inspect the forge outcome before recovery."
                    .into(),
            );
        }
        if self.state.get("review_turn").is_none()
            && let Some(steps) = self.state["steps"].as_object_mut()
            && steps.remove("agent").is_some()
        {
            self.state["review_turn"] = json!("retry");
        }
        Ok(())
    }

    pub(super) fn run_turn(
        &mut self,
        mut argv: Vec<String>,
        review: bool,
        last: &Path,
    ) -> Result<Value> {
        let exec = self.dir.join("exec.json");
        let previous = read(&exec);
        let origin = self.state["review_turn"]["origin"]
            .as_str()
            .filter(|s| review && self.spec["resume"] == true && !s.is_empty());
        let recover = origin.is_some();
        let again = if let Some(origin) = origin {
            argv.extend(["--recover-only".into(), origin.into()]);
            false
        } else if review {
            self.begin_review()?
        } else {
            self.spec["resume"] == true
                && previous["agent"]["exit"]
                    .as_i64()
                    .is_some_and(|exit| exit != 0)
        };
        if again {
            argv.push("--again".into());
        }
        let before = (review
            && (previous["agent"].is_object() || matches!(exec.try_exists(), Ok(false))))
        .then_some(&previous["agent"]);
        let output = self.host.turn(&argv, cwd(&self.spec));
        let result = if recover {
            self.recover_review(output)
        } else {
            self.finish_agent(review, output, before, &read(&exec)["agent"], last)
        };
        if review
            && result.as_ref().is_err_and(|e| e != SERVICE_LOST)
            && self.state["review_turn"].is_object()
        {
            self.record_review_turn("pending")?;
        }
        result
    }

    fn record_review_turn(&mut self, status: &str) -> Result<()> {
        self.state["review_turn"] = json!(status);
        save(&self.dir.join("runner.json"), &self.state)
    }

    fn begin_review(&mut self) -> Result<bool> {
        let again = match self.state.get("review_turn") {
            None => false,
            Some(status) if status == "rejoin" => false,
            Some(status) if status == "retry" && self.spec["resume"] == true => true,
            _ => {
                return Err(
                    "Review turn is uncertain. Inspect the execution before recovery.".into(),
                );
            }
        };
        self.state["review_turn"] = json!({"origin": self.spec["launch_id"]});
        save(&self.dir.join("runner.json"), &self.state)?;
        Ok(again)
    }

    fn recover_review(&mut self, output: Result<Output>) -> Result<Value> {
        if output
            .as_ref()
            .is_ok_and(|reply| reply.code < 128 && service_lost(reply))
        {
            return Err(SERVICE_LOST.into());
        }
        let output = output?;
        let reply: Value =
            serde_json::from_str(&output.stdout).map_err(|_| "Missing review recovery receipt")?;
        let result = &reply["data"];
        if output.code != 0
            || reply["ok"] != true
            || result["key"] != "agent"
            || result["exit"] != 0
            || result["timed_out"] != false
            || text(result, "session_id", "").is_empty()
            || !result["denied"].is_array()
        {
            return Err("Cannot verify the interrupted review result".into());
        }
        self.completed_review(result)
    }

    fn finish_agent(
        &mut self,
        review: bool,
        output: Result<Output>,
        before: Option<&Value>,
        saved: &Value,
        last: &Path,
    ) -> Result<Value> {
        let output = output?;
        if !(0..128).contains(&output.code) {
            return Err(format!("airship exec interrupted (exit {})", output.code));
        }
        if service_lost(&output) {
            if review {
                self.record_review_turn("rejoin")?;
            }
            return Err(SERVICE_LOST.into());
        }
        let env: Value =
            serde_json::from_str(&output.stdout).map_err(|_| "airship exec did not return JSON")?;
        if !review {
            return agent_result(output.code, &env, saved, last);
        }
        if output.code != 0 || env["ok"] != true {
            let cause = text(&env["error"], "message", "agent failed").to_owned();
            if env["ok"] != false
                || !storage_failure(&env["error"])
                || before.is_none()
                || saved["key"] != "agent"
                || saved["exit"] != 0
                || saved["timed_out"] != false
                || text(saved, "session_id", "").is_empty()
                || !saved["last_message"].is_string()
                || !saved["denied"].is_array()
            {
                return Err(cause);
            }
            if before == Some(saved) {
                if review_verdict(text(saved, "last_message", "")).is_ok() {
                    self.record_review_turn("rejoin")?;
                }
                return Err(cause);
            }
            let agent = self.completed_review(saved)?;
            self.host.warning(&format!(
                "Recovered completed review after airship exec failed: {cause}"
            ));
            return Ok(agent);
        }
        let result = if saved.is_object() && before.is_some_and(|prior| prior != saved) {
            saved
        } else {
            &env["data"]
        };
        self.completed_review(result)
    }

    fn completed_review(&mut self, result: &Value) -> Result<Value> {
        let message = text(result, "last_message", "");
        if let Some(exit) = result.get("exit") {
            let exit = exit.as_i64().ok_or("Invalid review exit status")?;
            if exit != 0 {
                if (1..128).contains(&exit) {
                    self.record_review_turn("retry")?;
                }
                return Err(runtime_error(exit, message));
            }
        } else if !result["last_message"].is_string() {
            return Err("Review turn did not return a result".into());
        }
        if result["timed_out"] == true {
            return Err("Review turn timed out".into());
        }
        if let Err(error) = review_verdict(message) {
            self.record_review_turn("retry")?;
            return Err(error);
        }
        if let Some(state) = self.state.as_object_mut() {
            state.remove("review_turn");
        }
        let denied = result.get("denied").cloned().unwrap_or(json!([]));
        Ok(json!({"text":message,"denied":denied}))
    }
}

fn agent_result(code: i32, env: &Value, saved: &Value, last: &Path) -> Result<Value> {
    if code != 0 || !truth(&env["ok"]) {
        return Err(text(&env["error"], "message", "agent failed").into());
    }
    let exit = [saved, &env["data"]]
        .into_iter()
        .find_map(|result| result["exit"].as_i64());
    let text = fs::read_to_string(last).unwrap_or_else(|_| {
        saved["last_message"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| env["data"]["last_message"].as_str())
            .unwrap_or("")
            .into()
    });
    if let Some(exit) = exit.filter(|exit| *exit != 0) {
        return Err(runtime_error(exit, &text));
    }
    let denied = saved
        .get("denied")
        .or_else(|| env["data"].get("denied"))
        .cloned()
        .unwrap_or(json!([]));
    Ok(json!({"text":text,"denied":denied}))
}

pub(super) fn publish(dir: &Path, launch: &str, outcome: Result<Value>) -> Result<Value> {
    let mut result = outcome.unwrap_or_else(|mut message: String| {
        message.truncate(message.floor_char_boundary(4096));
        json!({"status":"failed","summary":message,"chips":[{"text":"failed","tone":"bad"}]})
    });
    result["launch_id"] = json!(launch);
    let mut bytes = serde_json::to_vec(&result).map_err(|e| e.to_string())?;
    if bytes.len() > 512 * 1024 {
        result = completion_result(&result).ok_or("invalid runner result")?;
        result["launch_id"] = json!(launch);
        result["truncated"] = json!(true);
        bytes = serde_json::to_vec(&result).map_err(|e| e.to_string())?;
    }
    write(&dir.join("result.json"), &bytes, 0o600)?;
    Ok(result)
}
