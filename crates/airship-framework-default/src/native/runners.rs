use super::*;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

fn read(path: &Path) -> Value {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(json!({}))
}
fn write(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let temporary = path.with_extension(format!("native-{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temporary)
        .map_err(|e| e.to_string())?;
    let result = (|| {
        file.write_all(bytes).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        fs::rename(&temporary, path).map_err(|e| e.to_string())?;
        if let Some(parent) = path.parent() {
            fs::File::open(parent)
                .and_then(|directory| directory.sync_all())
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}
fn save(path: &Path, value: &Value) -> Result<()> {
    write(
        path,
        &serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?,
        0o600,
    )
}
struct Runner<'a, H> {
    spec: Value,
    dir: &'a Path,
    host: &'a mut H,
    state: Value,
}
impl<H: Host> Runner<'_, H> {
    fn step(
        &mut self,
        name: &str,
        operation: impl FnOnce(&mut Self) -> Result<Value>,
    ) -> Result<Value> {
        if let Some(value) = self.state["steps"].get(name) {
            return Ok(value.clone());
        }
        let value = operation(self)?;
        self.state["steps"][name] = value.clone();
        save(&self.dir.join("runner.json"), &self.state)?;
        Ok(value)
    }
    fn delivery(
        &mut self,
        name: &str,
        operation: impl FnOnce(&mut Self) -> Result<Value>,
    ) -> Result<Value> {
        if let Some(value) = self.state["steps"].get(name) {
            return Ok(value.clone());
        }
        if self.state.get("pending_delivery").is_some() {
            return Err(format!(
                "{name} delivery is uncertain; inspect the forge outcome before recovery"
            ));
        }
        self.state["pending_delivery"] = json!({"step":name});
        save(&self.dir.join("runner.json"), &self.state)?;
        let value = operation(self)?;
        self.state["steps"][name] = value.clone();
        if let Some(state) = self.state.as_object_mut() {
            state.remove("pending_delivery");
        }
        save(&self.dir.join("runner.json"), &self.state)?;
        Ok(value)
    }
    fn checkpoint(&mut self, name: &str, value: Value) -> Result<Value> {
        self.state["steps"][name] = value.clone();
        save(&self.dir.join("runner.json"), &self.state)?;
        Ok(value)
    }
    fn remote_oid(&mut self, remote: &str, reference: &str) -> Result<String> {
        let output = self.git(&["ls-remote", "--refs", remote, reference], true)?;
        if output.is_empty() {
            return Ok(String::new());
        }
        let fields = output.split_whitespace().collect::<Vec<_>>();
        if fields.len() != 2 || fields[1] != reference {
            return Err("invalid push reconciliation response".into());
        }
        Ok(fields[0].into())
    }
    fn push(&mut self, branch: &str, resolve: bool) -> Result<()> {
        if self.state["steps"].get("push").is_some() {
            return Ok(());
        }
        if self.state.get("push_intent").is_some() {
            return self.reconcile_push(branch, resolve);
        }
        let reference = format!("refs/heads/{branch}");
        let oid = self.git(&["rev-parse", "HEAD"], true)?;
        let previous = self.remote_oid("origin", &reference)?;
        self.state["push_intent"] =
            json!({"remote":"origin","ref":reference,"oid":oid,"previous":previous});
        save(&self.dir.join("runner.json"), &self.state)?;
        let head = format!("{oid}:{reference}");
        let output = self.execute(&["git", "push", "-u", "origin", &head], false)?;
        if output.code == 0 {
            self.checkpoint("push", json!({"branch":branch}))?;
            return Ok(());
        }
        if output.stderr.contains("non-fast-forward") || output.stderr.contains("fetch first") {
            self.state["push_intent"]["rejected"] = json!(true);
            save(&self.dir.join("runner.json"), &self.state)?;
        }
        self.reconcile_push(branch, resolve)
    }
    fn reconcile_push(&mut self, branch: &str, resolve: bool) -> Result<()> {
        let intent = self.state["push_intent"].clone();
        let remote = text(&intent, "remote", "");
        let reference = text(&intent, "ref", "");
        if remote.is_empty() || reference != format!("refs/heads/{branch}") {
            return Err("push intent destination changed; inspect before recovery".into());
        }
        let observed = self.remote_oid(remote, reference)?;
        if observed == text(&intent, "oid", "") && !observed.is_empty() {
            self.checkpoint("push", json!({"branch":branch}))?;
            return Ok(());
        }
        if resolve && intent["rejected"] == true && intent["retry"] != true {
            self.git(&["pull", "--rebase", remote, branch], true)?;
            let oid = self.git(&["rev-parse", "HEAD"], true)?;
            self.state["push_intent"] =
                json!({"remote":remote,"ref":reference,"oid":oid,"previous":observed,"retry":true});
            save(&self.dir.join("runner.json"), &self.state)?;
            let head = format!("{oid}:{reference}");
            let output = self.execute(&["git", "push", remote, &head], false)?;
            if output.code == 0 || self.remote_oid(remote, reference)? == oid {
                self.checkpoint("push", json!({"branch":branch}))?;
                return Ok(());
            }
        }
        Err("push outcome is uncertain; inspect remote before recovery".into())
    }
    fn create_pr(
        &mut self,
        branch: &str,
        base: &str,
        reference: &str,
        content: (&str, &str, &str),
        draft: bool,
    ) -> Result<Value> {
        let (title, message, notes) = content;
        if let Some(record) = self.state["steps"].get("pr") {
            return Ok(record.clone());
        }
        if let Some(intent) = self.state.get("pr_intent").cloned() {
            if intent["head"] != branch || intent["remote"] != self.spec["repo"]["remote"] {
                return Err("PR creation head changed; inspect before recovery".into());
            }
            let found = self.forge("pr-list", json!({"head":branch,"state":"all"}))?;
            let marker = text(&intent, "marker", "");
            let matching = rows(&found)
                .iter()
                .filter(|pr| {
                    pr["headRefName"] == branch
                        && !marker.is_empty()
                        && text(pr, "body", "").contains(marker)
                })
                .collect::<Vec<_>>();
            if matching.len() == 1 && matching[0]["number"].as_u64().is_some() {
                return self.checkpoint_pr(matching[0].clone());
            }
            if !matching.is_empty() || marker.is_empty() || rows(&found).len() >= 300 {
                return Err(
                    "PR creation is uncertain; inspect the recorded attempt before recovery".into(),
                );
            }
        } else {
            let existing = self.forge("pr-list", json!({"head":branch}))?;
            if let Some(pr) = rows(&existing).first() {
                return self.checkpoint_pr(pr.clone());
            }
        }
        if truth(&self.spec["parent"]) {
            let label = format!(
                "{}{}",
                text(&self.spec["settings"], "labels.owner_prefix", "airship:"),
                string(&self.spec["parent"])
            );
            if self.state.get("label_intent").is_none() {
                self.state["label_intent"] =
                    json!({"remote":self.spec["repo"]["remote"],"label":label});
                save(&self.dir.join("runner.json"), &self.state)?;
            }
            if self.state["label_intent"]["label"] != label
                || self.state["label_intent"]["remote"] != self.spec["repo"]["remote"]
            {
                return Err("label intent destination changed; inspect before recovery".into());
            }
            self.step("owner-label", |r| {
                Ok(r.forge("label-create", json!({"label":label})).unwrap_or_else(|_| {
                    json!({"warnings":[format!("PR opened without owner label {label}: label creation failed.")]})
                }))
            })?;
            if self.state["pending_delivery"]["step"] == "owner-label" {
                if let Some(state) = self.state.as_object_mut() {
                    state.remove("pending_delivery");
                }
                save(&self.dir.join("runner.json"), &self.state)?;
            }
        }
        let attempt = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let marker = format!(
            "<!-- airship-pr-attempt:{}-{attempt} -->",
            std::process::id()
        );
        self.state["pr_intent"] =
            json!({"head":branch,"marker":marker,"remote":self.spec["repo"]["remote"]});
        save(&self.dir.join("runner.json"), &self.state)?;
        let summary = message
            .split_once("SUMMARY:")
            .map_or(message, |(_, s)| s)
            .trim();
        let closes = if digits(reference) {
            format!("\n\nCloses #{reference}")
        } else {
            String::new()
        };
        let mut body = format!(
            "{summary}{closes}\n\n## Notes\n{}\n\n{}\n\n{marker}",
            if notes.is_empty() { "None." } else { notes },
            self.footer()
        );
        let title = format!(
            "{title}{}",
            if digits(reference) {
                format!(" (#{reference})")
            } else {
                String::new()
            }
        );
        let warnings = rows(&self.state["steps"]["owner-label"]["warnings"]);
        for warning in warnings {
            body.push_str(&format!("\n\n## Label warning\n{}", string(warning)));
        }
        let labels = if warnings.is_empty() && truth(&self.spec["parent"]) {
            vec![format!(
                "{}{}",
                text(&self.spec["settings"], "labels.owner_prefix", "airship:"),
                string(&self.spec["parent"])
            )]
        } else {
            vec![]
        };
        let mut request = json!({"title":title,"body":body,"head":branch,"base":base,"draft":truth(&self.spec["flags"]["draft"]) || draft,"labels":labels});
        let record = match self.forge("pr-create", request.clone()) {
            Err(error)
                if labels.iter().any(|label| {
                    ["'", "\""]
                        .iter()
                        .any(|quote| error.contains(&format!("{quote}{label}{quote} not found")))
                }) =>
            {
                let warning = format!(
                    "PR opened without owner label {}: label creation failed.",
                    labels[0]
                );
                self.checkpoint("owner-label", json!({"warnings":[warning]}))?;
                request["labels"] = json!([]);
                request["body"] = json!(format!("{body}\n\n## Label warning\n{warning}"));
                self.forge("pr-create", request)?
            }
            result => result?,
        };
        if record["number"].as_u64().is_none() {
            return Err("PR creation returned no accepted number; inspect recorded attempt".into());
        }
        self.checkpoint_pr(record)
    }
    fn checkpoint_pr(&mut self, mut record: Value) -> Result<Value> {
        let warnings = rows(&self.state["steps"]["owner-label"]["warnings"]);
        if !warnings.is_empty() {
            record["warnings"] = json!(warnings);
        }
        self.checkpoint("pr", record)
    }
    fn git(&mut self, args: &[&str], check: bool) -> Result<String> {
        git(self.host, &self.spec, args, check)
    }
    fn forge(&mut self, op: &str, data: Value) -> Result<Value> {
        forge::call(self.host, op, &self.spec, data)
    }
    fn execute(&mut self, argv: &[&str], check: bool) -> Result<Output> {
        execute(self.host, &self.spec, argv, check)
    }
    fn footer(&self) -> String {
        format!(
            "airship lane {} · tier {} · {}",
            text(&self.spec, "unit", ""),
            text(&self.spec, "tier", "-").to_owned(),
            text(&self.spec, "mode", "ask")
        )
    }
    fn base(&mut self) -> Result<()> {
        let mut base = text(&self.spec, "base", "").to_owned();
        if base.is_empty() || base == "@default" {
            base = text(&self.spec["repo"], "default_branch", "").to_owned();
            if base.is_empty() {
                base = self.git(&["symbolic-ref", "refs/remotes/origin/HEAD"], false)?;
            }
            if base.is_empty() {
                base = "HEAD".into();
            }
            if !base.starts_with("refs/") && base != "HEAD" {
                base = format!("refs/remotes/origin/{base}");
            }
            base = self.git(&["rev-parse", &base], true)?;
        }
        self.spec["base"] = json!(self.git(&["rev-parse", &base], true)?);
        Ok(())
    }
    fn agent(&mut self, access: &str) -> Result<Value> {
        let bin = self.host.airship_bin().display().to_string();
        let prompt = string(&self.spec["prompt_file"]);
        let last = self.dir.join("last-message.md");
        let argv = [
            bin.as_str(),
            "exec",
            "--key",
            "agent",
            "--access",
            access,
            "--prompt-file",
            &prompt,
            "--last-message",
            &last.display().to_string(),
            "--json",
        ]
        .map(String::from);
        let output = self.host.turn(&argv, cwd(&self.spec))?;
        let env: Value = serde_json::from_str(&output.stdout)
            .map_err(|_| "airship exec did not return JSON".to_owned())?;
        if output.code != 0 || !truth(&env["ok"]) {
            return Err(text(&env["error"], "message", "agent failed").into());
        }
        let recorded = read(&self.dir.join("exec.json"));
        let text = fs::read_to_string(last).unwrap_or_else(|_| {
            recorded["agent"]["last_message"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| env["data"]["last_message"].as_str())
                .unwrap_or("")
                .into()
        });
        let denied = recorded["agent"]
            .get("denied")
            .or_else(|| env["data"].get("denied"))
            .cloned()
            .unwrap_or(json!([]));
        Ok(json!({"text":text,"denied":denied}))
    }
    fn agent_runner(&mut self, role: &str) -> Result<Value> {
        let reference = self.spec["ref"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if truth(&self.spec["ref"]) {
                    string(&self.spec["ref"])
                } else {
                    string(&self.spec["tags"]["ref"])
                }
            });
        let metadata = self.step("fetch",|r| {
            let mut metadata = if role == "build" {
                if digits(&reference) {r.forge("issue-get",json!({"ref":reference}))?} else {json!({"title":reference,"body":reference})}
            } else {r.forge("pr-get",json!({"ref":reference,"with_reviews":role == "resolve","with_checks":role == "resolve"}))?};
            save(&r.dir.join(if role == "build" {"issue.json"} else {"pr.json"}),&metadata)?;
            if role == "review" {
                let base = format!("{}...HEAD",text(&r.spec,"base","HEAD~1"));
                metadata["diff_stat"] = json!(r.git(&["diff",&base,"--stat"],true)?);
            }
            let prompt = PathBuf::from(text(&r.spec,"prompt_file",""));
            let mut body = fs::read_to_string(&prompt).map_err(|e|e.to_string())?;
            let context = serde_json::to_string_pretty(&metadata).map_err(|e|e.to_string())?;
            body.push_str(&format!("\n\nTask context:\n{}\n",context.chars().take(20000).collect::<String>()));
            write(&prompt,body.as_bytes(),0o600)?;
            Ok(metadata)
        })?;
        let agent = self.step("agent", |r| {
            r.agent(if role == "review" { "read" } else { "write" })
        })?;
        let message = text(&agent, "text", "").to_owned();
        let denied = agent.get("denied").cloned().unwrap_or(json!([]));
        if role == "review" {
            let body = format!("{message}\n\n{}", self.footer());
            self.delivery("post", |r| {
                r.forge(
                    if r.spec["settings"]["review.post_as"] == "review" {
                        "pr-review"
                    } else {
                        "pr-comment"
                    },
                    json!({"ref":reference,"body":body}),
                )
            })?;
            let mut counts = json!({});
            let mut parts = vec![];
            for severity in ["BLOCKER", "MAJOR", "MINOR", "NIT"] {
                let count = message.matches(&format!("[{severity}]")).count();
                counts[severity] = json!(count);
                if count > 0 {
                    parts.push(format!("{count} {severity}"));
                }
            }
            let summary = if parts.is_empty() {
                "No findings".into()
            } else {
                parts.join(" · ")
            };
            return Ok(
                json!({"status":"done","summary":summary,"chips":[{"text":summary,"tone":if counts["BLOCKER"].as_u64().unwrap_or(0) > 0 || counts["MAJOR"].as_u64().unwrap_or(0) > 0 {"warn"} else {"ok"}}],"denied":denied,"data":{"counts":counts,"verdict":if message.contains("VERDICT: changes-needed") {"changes-needed"} else {"ready"}}}),
            );
        }
        let range = format!("{}...HEAD", text(&self.spec, "base", "HEAD~1"));
        let initial_diff = self.git(&["diff", &range], true)?;
        let (initial_blocked, _, _) = notes(&message, &initial_diff, &denied);
        let title = text(&metadata, "title", &reference).to_owned();
        let ahead = self.step("finalize", |r| {
            if !r.git(&["status", "--porcelain"], true)?.is_empty() {
                r.git(&["add", "-A"], true)?;
                let title = format!(
                    "{title}{}",
                    if digits(&reference) && role == "build" {
                        format!(" (#{reference})")
                    } else {
                        String::new()
                    }
                );
                r.git(&["commit", "-m", &title], true)?;
            }
            let range = format!("{}..HEAD", text(&r.spec, "base", "HEAD~1"));
            let count = r.git(&["rev-list", "--count", &range], true)?;
            Ok(json!(count.parse::<u64>().map_err(|e| e.to_string())?))
        })?;
        if !truth(&ahead) {
            return Ok(
                json!({"status":if initial_blocked.is_empty() {"failed"} else {"blocked"},"summary":"no changes","blocked":initial_blocked,"denied":denied}),
            );
        }
        let diff = self.git(&["diff", &range], true)?;
        let (blocked, assumed, notes) = notes(&message, &diff, &denied);
        let mut branch = text(&self.spec, "branch", "").to_owned();
        if branch.is_empty() {
            branch = self.git(&["branch", "--show-current"], true)?;
        }
        let default = text(&self.spec["repo"], "default_branch", "main").to_owned();
        if branch.is_empty() || branch.strip_prefix("refs/heads/").unwrap_or(&branch) == default {
            return Err("refusing to push the default branch or detached HEAD".into());
        }
        self.push(&branch, role == "resolve")?;
        let record = if role == "build" {
            self.create_pr(
                &branch,
                &default,
                &reference,
                (&title, &message, &notes),
                !blocked.is_empty(),
            )?
        } else {
            let body = format!(
                "{}\n\n{}",
                message
                    .split_once("RESOLUTION:")
                    .map_or(message.as_str(), |(_, s)| s),
                self.footer()
            );
            self.delivery("comment", |r| {
                r.forge("pr-comment", json!({"ref":reference,"body":body}))
            })?;
            metadata
        };
        let number = record.get("number").cloned().unwrap_or(json!(reference));
        let summary = format!(
            "PR #{}",
            if number.is_null() {
                "None".into()
            } else {
                string(&number)
            }
        );
        let url = text(&record, "url", "");
        let warnings = record.get("warnings").cloned().unwrap_or(json!([]));
        let mut chips = vec![json!({"text":summary,"tone":"info","url":url})];
        if !blocked.is_empty() {
            chips.push(json!({"text":"blocked","tone":"warn"}));
        }
        if !rows(&denied).is_empty() {
            chips.push(json!({"text":format!("{} denied",rows(&denied).len()),"tone":"warn"}));
        }
        if truth(&warnings) {
            chips.push(json!({"text":"owner label missing","tone":"warn","hint":rows(&warnings).iter().map(string).collect::<Vec<_>>().join("\n")}));
        }
        Ok(
            json!({"status":if blocked.is_empty() {"done"} else {"blocked"},"summary":summary,"chips":chips,"links":[{"label":summary,"url":url}],"blocked":blocked,"assumed":assumed,"denied":denied,"data":{"pr":number,"branch":branch,"warnings":warnings}}),
        )
    }
    fn gate_command(&mut self) -> Result<Vec<String>> {
        if let Some(command) = self.spec["settings"]["gate.command"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            return Ok(vec!["sh".into(), "-c".into(), command.into()]);
        }
        let root = PathBuf::from(text(&self.spec, "cwd", ""));
        let base = format!("{}:.airship/gate", text(&self.spec, "base", "HEAD"));
        let blob = self.execute(&["git", "show", &base], false)?;
        if blob.code == 0 {
            let bin = self.host.airship_bin().display().to_string();
            let trust = self.execute(&[&bin, "repo", "ls", "--json"], false)?;
            let data: Value = serde_json::from_str(&trust.stdout).unwrap_or(Value::Null);
            let trusted = data["data"]
                .get("repos")
                .or_else(|| data["data"].get("trusted"))
                .cloned()
                .unwrap_or(json!([]));
            let allowed = rows(&trusted).iter().any(|row| {
                let candidate = &row["identity"];
                let identity = &self.spec["repo"];
                let remote = candidate["remotes"].as_object().is_some_and(|a| {
                    identity["remotes"]
                        .as_object()
                        .is_some_and(|b| a.values().any(|v| b.values().any(|w| v == w)))
                });
                let roots = rows(&candidate["roots"])
                    .iter()
                    .any(|a| rows(&identity["roots"]).contains(a));
                row["trusted"] == true
                    && (remote
                        || roots
                        || root.canonicalize().ok().is_some_and(|p| {
                            row["path"].as_str().is_some_and(|s| p == Path::new(s))
                        }))
            });
            if allowed {
                let pinned = self.dir.join("gate.sh");
                write(&pinned, blob.stdout.as_bytes(), 0o700)?;
                return Ok(vec![pinned.display().to_string()]);
            }
            self.host.warning(".airship/gate present but repository is not trusted; run airship repo trust <dir> --operator");
        }
        if let Ok(make) = fs::read_to_string(root.join("Makefile")) {
            for target in ["check", "test"] {
                if make.lines().any(|line| {
                    line.strip_prefix(target)
                        .is_some_and(|s| s.trim_start().starts_with(':'))
                }) {
                    return Ok(vec!["make".into(), target.into()]);
                }
            }
        }
        if read(&root.join("package.json"))["scripts"]
            .get("test")
            .is_some()
        {
            let manager = if root.join("pnpm-lock.yaml").exists() {
                "pnpm"
            } else if root.join("yarn.lock").exists() {
                "yarn"
            } else if ["bun.lock", "bun.lockb"]
                .iter()
                .any(|p| root.join(p).exists())
            {
                "bun"
            } else {
                "npm"
            };
            return Ok(vec![manager.into(), "test".into()]);
        }
        if ["pytest.ini", "conftest.py"]
            .iter()
            .any(|p| root.join(p).exists())
            || [
                ("pyproject.toml", "[tool.pytest"),
                ("setup.cfg", "[tool:pytest]"),
                ("tox.ini", "[pytest]"),
            ]
            .iter()
            .any(|(p, marker)| fs::read_to_string(root.join(p)).is_ok_and(|s| s.contains(marker)))
        {
            return Ok(vec!["pytest".into()]);
        }
        if root.join("go.mod").exists() {
            return Ok(vec!["go".into(), "test".into(), "./...".into()]);
        }
        if root.join("Cargo.toml").exists() {
            return Ok(vec!["cargo".into(), "test".into()]);
        }
        Err("no gate command found; airship framework settings gate.command \"<cmd>\"".into())
    }
    fn merge_prefix(&mut self, prs: &[Value], base: &str, initial: bool) -> Result<()> {
        if initial {
            let branch = format!("airship/{}", text(&self.spec, "unit", "gate"));
            self.git(&["checkout", "-B", &branch, base], true)?;
        } else {
            self.git(&["checkout", "--detach", base], true)?;
        }
        for pr in prs {
            let fetch = self.forge("pr-fetch-refspec", json!({"ref":string(pr)}))?;
            self.git(&["fetch", "origin", text(&fetch, "refspec", "")], true)?;
            if let Err(error) = self.git(&["merge", "--no-ff", "--no-edit", "FETCH_HEAD"], true) {
                if initial {
                    self.git(&["merge", "--abort"], false)?;
                    return Err(format!("merge conflict at PR #{}", string(pr)));
                }
                return Err(error);
            }
        }
        Ok(())
    }
    fn gate(&mut self) -> Result<Value> {
        let prs = hooks::prs(&self.spec["flags"]["prs"]);
        let base = string(&self.spec["base"]);
        let setup = self.step("setup", |r| {
            if !prs.is_empty() {
                r.merge_prefix(&prs, &base, true)?;
            }
            Ok(json!({"head":r.git(&["rev-parse","HEAD"],true)?}))
        })?;
        self.step("deps", |r| {
            let bin = r.host.airship_bin().display().to_string();
            let dir = string(&r.spec["cwd"]);
            Ok(json!({"output":r.execute(&[&bin,"_rehydrate",&dir,"--json"],true)?.stdout}))
        })?;
        let command = self.gate_command()?;
        let result = self.step("run", |r| {
            let output = r.host.run(&command, cwd(&r.spec))?;
            let combined = format!("{}{}", output.stdout, output.stderr);
            let lines = combined.lines().collect::<Vec<_>>();
            Ok(json!({"exit":output.code,"tail":&lines[lines.len().saturating_sub(40)..]}))
        })?;
        let failed = result["exit"] != 0;
        let first_bad = if failed && prs.len() > 1 {
            self.step("bisect", |r| {
                let (mut good, mut bad) = (0, prs.len());
                while bad - good > 1 {
                    let middle = (good + bad) / 2;
                    r.merge_prefix(&prs[..middle], &base, false)?;
                    if r.host.run(&command, cwd(&r.spec))?.code != 0 {
                        bad = middle;
                    } else {
                        good = middle;
                    }
                }
                r.git(&["checkout", "--detach", text(&setup, "head", "")], true)?;
                Ok(prs[bad - 1].clone())
            })?
        } else {
            Value::Null
        };
        let summary = if failed { "gate failed" } else { "gate passed" };
        Ok(
            json!({"status":if failed {"failed"} else {"done"},"summary":summary,"chips":[{"text":summary,"tone":if failed {"bad"} else {"ok"}}],"data":{"command":command,"tail":result["tail"],"first_bad_pr":first_bad}}),
        )
    }
}
fn notes(message: &str, diff: &str, denied: &Value) -> (Vec<Value>, Vec<String>, String) {
    let mut blocked = vec![];
    for line in message.lines() {
        if let Some(line) = line.strip_prefix("BLOCKED:") {
            let mut separators = line
                .match_indices('—')
                .map(|(i, s)| (i, s.len()))
                .chain(line.match_indices("--").map(|(i, s)| (i, s.len())))
                .collect::<Vec<_>>();
            separators.sort_unstable();
            if let Some((question, recommend)) = separators.into_iter().find_map(|(i, length)| {
                line[i + length..]
                    .trim_start()
                    .strip_prefix("recommend:")
                    .map(|r| (&line[..i], r))
            }) {
                blocked.push(json!({"question":question.trim(),"recommend":recommend.trim()}));
            }
        }
    }
    let mut assumed = vec![];
    for line in diff
        .lines()
        .filter(|line| line.starts_with('+') && !line.starts_with("+++"))
    {
        if let Some((_, value)) = line.split_once("ASSUMED(")
            && let Some((value, _)) = value.rsplit_once(')')
        {
            assumed.push(value.to_owned());
        }
    }
    let mut notes = assumed
        .iter()
        .map(|s| format!("- ASSUMED({s})"))
        .collect::<Vec<_>>();
    notes.extend(blocked.iter().map(|b| {
        format!(
            "- BLOCKED: {} — recommend: {}",
            string(&b["question"]),
            string(&b["recommend"])
        )
    }));
    notes.extend(rows(denied).iter().map(|d|format!("- Not run here: {}. Allow with airship framework settings tests.allow or change the host permission mode.",if let Some(s) = d.as_str() {s.to_owned()} else {json_label(d)})));
    (blocked, assumed, notes.join("\n"))
}
fn json_label(value: &Value) -> String {
    let raw = serde_json::to_string(value).unwrap_or_default();
    let mut output = String::new();
    let (mut quoted, mut escaped) = (false, false);
    for character in raw.chars() {
        if escaped {
            output.push(character);
            escaped = false;
            continue;
        }
        if quoted && character == '\\' {
            escaped = true;
            output.push(character);
            continue;
        }
        if character == '"' {
            quoted = !quoted;
        }
        if !character.is_ascii() {
            let mut buffer = [0u16; 2];
            for unit in character.encode_utf16(&mut buffer) {
                output.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            output.push(character);
            if !quoted && matches!(character, ':' | ',') {
                output.push(' ');
            }
        }
    }
    output
}

pub(super) fn run(role: &str, mut spec: Value, dir: &Path, host: &mut impl Host) -> Result<Value> {
    if !spec.is_object() {
        return Err("runner spec must be a JSON object".into());
    }
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join("runner.native.lock"))
        .map_err(|e| e.to_string())?;
    lock.try_lock()
        .map_err(|e| format!("runner already active or unavailable: {e}"))?;
    let metadata = spec.get("worktree").cloned().unwrap_or(json!({}));
    for key in ["ref", "flags", "vars", "repo", "branch", "base", "mode"] {
        if spec.get(key).is_none() {
            spec[key] = metadata[key].clone();
        }
    }
    if spec.get("unit").is_none() {
        spec["unit"] = spec["name"].clone();
    }
    if !truth(&spec["repo"]) {
        spec["repo"] = json!({});
    }
    if !truth(&spec["mode"]) {
        spec["mode"] = json!(text(&spec, "permission", "ask"));
    }
    let mut state = read(&dir.join("runner.json"));
    if !state.is_object() {
        state = json!({});
    }
    if !state["steps"].is_object() {
        state["steps"] = json!({});
    }
    let mut runner = Runner {
        spec,
        dir,
        host,
        state,
    };
    let outcome = match runner.base() {
        Ok(()) if role == "gate" => runner.gate(),
        Ok(()) => runner.agent_runner(role),
        Err(error) => Err(error),
    };
    let mut result = outcome.unwrap_or_else(|message|json!({"status":"failed","summary":message,"chips":[{"text":"failed","tone":"bad"}]}));
    if let Some(launch) = runner.spec.get("launch_id") {
        result["launch_id"] = launch.clone();
    }
    save(&dir.join("result.json"), &result)?;
    Ok(result)
}
