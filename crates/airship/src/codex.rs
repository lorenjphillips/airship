use airship_engine::{
    runtimes::codex::{denied_status, launch::APP_SERVER_TURN, session},
    units::step_exec::Tail,
};
use airship_protocol::ipc::bulk::TEXT_LIMIT;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{self, Read, Write},
    process::{ExitCode, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    signal::unix::{SignalKind, signal},
    time::timeout,
};

const MESSAGE_LIMIT: usize = 512 * 1024;

pub fn turn(args: &[String]) -> Option<ExitCode> {
    if args.first()?.as_str() != APP_SERVER_TURN {
        return None;
    }
    let mut turn = Turn {
        failure_status: "failed",
        ..Turn::default()
    };
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .and_then(|runtime| runtime.block_on(run(&args[1..], &mut turn)));
    Some(match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let message = format!("Codex App Server ({}): {error}", turn.failure_status);
            let _ = turn
                .emit(json!({"type":"turn.failed","message":message,"status":turn.failure_status}));
            ExitCode::FAILURE
        }
    })
}

fn emit(event: Value) -> io::Result<()> {
    let line = event.to_string();
    if line.len() > MESSAGE_LIMIT {
        return Err(io::Error::other("event exceeds runner result limit"));
    }
    writeln!(io::stdout().lock(), "{line}")
}

#[derive(Default)]
struct Turn {
    thread: Option<String>,
    id: Option<String>,
    failure_status: &'static str,
    denied: BTreeSet<(String, String)>,
    text: String,
    phased: bool,
    complete: bool,
}

impl Turn {
    fn emit(&self, mut event: Value) -> io::Result<()> {
        event["thread_id"] = json!(self.thread);
        event["turn_id"] = json!(self.id);
        emit(event)
    }

    fn completed(&self, answer: String) -> io::Result<()> {
        self.emit(json!({"type":"turn.completed","status":"completed","message":answer}))
    }
}

fn turn_id(id: Option<&str>) -> io::Result<&str> {
    id.filter(|id| !id.trim().is_empty() && id.len() <= 256)
        .ok_or_else(|| io::Error::other("missing or invalid turn id"))
}

async fn run(args: &[String], turn: &mut Turn) -> io::Result<()> {
    let (params, config) = args
        .split_first()
        .ok_or_else(|| io::Error::other("missing thread settings"))?;
    let params: Value = serde_json::from_str(params)?;
    let recovery = std::env::var_os("AIRSHIP_RECOVERY_TURN");
    if params.get("threadId").is_some() || recovery.is_some() {
        turn.failure_status = "uncertain";
        let thread = params["threadId"]
            .as_str()
            .filter(|id| session::valid_id(id))
            .ok_or_else(|| io::Error::other("invalid resume id"))?;
        turn.thread = Some(thread.into());
        if recovery.is_some() || params.get("continueAfter").is_none() {
            turn.id = Some(turn_id(recovery.as_ref().and_then(|id| id.to_str()))?.into());
        }
    }
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let cancel = async {
        tokio::select! {
            _ = terminate.recv() => (),
            _ = interrupt.recv() => (),
            _ = hangup.recv() => (),
        }
    };
    tokio::pin!(cancel);
    if turn.id.is_none() {
        let mut prompt = String::new();
        io::stdin()
            .take(TEXT_LIMIT as u64 + 1)
            .read_to_string(&mut prompt)?;
        if prompt.len() > TEXT_LIMIT {
            return Err(io::Error::other("prompt exceeds runner limit"));
        }
        let mut server = Server::spawn(config)?;
        let result = tokio::select! {
            biased;
            _ = &mut cancel => {
                turn.failure_status = "uncertain";
                let error = match timeout(Duration::from_secs(2), server.interrupt(turn)).await {
                    Ok(Ok(())) => {
                        turn.failure_status = "cancelled";
                        io::Error::other("turn interrupted")
                    }
                    Ok(Err(error)) => error,
                    Err(_) => io::Error::other("interrupt confirmation timed out"),
                };
                return server.close(Err(error)).await;
            },
            result = server.execute(params, prompt, turn) => result,
        };
        match server.close(result).await {
            Err(e) if turn.id.is_some() && e.kind() == io::ErrorKind::UnexpectedEof => (),
            result => return turn.completed(result?),
        }
    }
    let mut reader = Server::spawn(config)?;
    let result = tokio::select! {
        biased;
        _ = &mut cancel => Err(io::Error::other("turn recovery interrupted")),
        result = timeout(Duration::from_secs(15), reader.recover(turn)) =>
            result.unwrap_or_else(|_| Err(io::Error::other("turn recovery timed out"))),
    };
    turn.completed(reader.close(result).await?)
}

struct Server {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    pending: Vec<Value>,
}

impl Server {
    fn spawn(config: &[String]) -> io::Result<Self> {
        let mut child = Command::new("codex")
            .env_remove("AIRSHIP_RECOVERY_TURN")
            .env_remove("AIRSHIP_CONTINUE_AFTER_TURN")
            .args(["app-server", "--listen", "stdio://"])
            .args(config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        Ok(Self {
            input: child
                .stdin
                .take()
                .ok_or_else(|| io::Error::other("missing stdin"))?,
            output: BufReader::new(
                child
                    .stdout
                    .take()
                    .ok_or_else(|| io::Error::other("missing stdout"))?,
            ),
            child,
            pending: Vec::new(),
        })
    }

    async fn close<T>(mut self, result: io::Result<T>) -> io::Result<T> {
        drop(self.input);
        match timeout(Duration::from_secs(2), self.child.wait()).await {
            Ok(status) => {
                let answer = result?;
                let status = status?;
                if !status.success() {
                    return Err(io::Error::other(format!("server exited with {status}")));
                }
                Ok(answer)
            }
            Err(_) => {
                self.child.kill().await?;
                result
            }
        }
    }

    async fn interrupt(&mut self, turn: &Turn) -> io::Result<()> {
        let id = turn_id(turn.id.as_deref())?;
        self.send(json!({
            "id":4,"method":"turn/interrupt","params":{"threadId":turn.thread,"turnId":id}
        }))
        .await?;
        let (mut acknowledged, mut interrupted) = (false, false);
        while !acknowledged || !interrupted {
            let frame = self.receive().await?;
            let params = &frame["params"];
            if frame["id"] == 4 && frame.get("method").is_none() {
                if !frame["error"].is_null() || !frame["result"].is_object() {
                    return Err(failure(&frame["error"]));
                }
                acknowledged = true;
            } else if frame["method"] == "turn/completed"
                && frame.get("id").is_none()
                && params["threadId"].as_str() == turn.thread.as_deref()
                && params["turn"]["id"] == id
            {
                if params["turn"]["status"] != "interrupted" || !params["turn"]["error"].is_null() {
                    return Err(io::Error::other("turn did not confirm interruption"));
                }
                interrupted = true;
            }
        }
        Ok(())
    }

    async fn send(&mut self, request: Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(&request)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await
    }

    async fn receive(&mut self) -> io::Result<Value> {
        let mut bytes = Vec::new();
        let len = (&mut self.output)
            .take(Tail::LINE as u64 + 1)
            .read_until(b'\n', &mut bytes)
            .await?;
        if len > Tail::LINE {
            return Err(io::Error::other("frame exceeds runner line limit"));
        }
        if !bytes.ends_with(b"\n") {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let frame: Value = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        if frame.get("method").is_some() && frame.get("id").is_some() {
            let method = frame["method"].as_str().unwrap_or_default();
            let id = &frame["id"];
            let reply = match method {
                "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                    json!({"id":id,"result":{"decision":"decline"}})
                }
                "item/permissions/requestApproval" => json!({"id":id,"result":{"permissions":{}}}),
                _ => {
                    json!({"id":id,"error":{"code":-32601,"message":"interactive request refused"}})
                }
            };
            timeout(Duration::from_secs(1), self.send(reply))
                .await
                .map_err(|_| io::Error::other("server request refusal timed out"))??;
            if !frame["params"]["threadId"].is_string() || !frame["params"]["turnId"].is_string() {
                return Err(io::Error::other("unscoped interactive request denied"));
            }
        }
        Ok(frame)
    }

    async fn request(
        &mut self,
        turn: &mut Turn,
        id: u64,
        method: &str,
        params: Value,
    ) -> io::Result<Value> {
        self.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        let mut remaining = Tail::LINE;
        loop {
            let mut frame = self.receive().await?;
            if frame["id"] == id && frame.get("method").is_none() {
                if !frame["error"].is_null() {
                    if method == "turn/start" {
                        turn.failure_status = "failed";
                    }
                    return Err(failure(&frame["error"]));
                }
                if frame["result"].is_object() {
                    return Ok(frame["result"].take());
                }
            }
            if !frame["method"].is_string() || (frame.get("id").is_some() && method != "turn/start")
            {
                return Err(io::Error::other(format!("unexpected response to {method}")));
            }
            if method == "turn/start"
                && frame["params"]["threadId"] == turn.thread.as_deref().unwrap_or_default()
            {
                remaining = remaining
                    .checked_sub(frame.to_string().len())
                    .filter(|_| self.pending.len() < 256)
                    .ok_or_else(|| {
                        io::Error::other("too many notifications before turn acknowledgement")
                    })?;
                self.pending.push(frame);
            }
        }
    }

    async fn initialize(&mut self, turn: &mut Turn) -> io::Result<()> {
        self.request(
            turn,
            1,
            "initialize",
            json!({"clientInfo":{"name":"airship","version":airship_protocol::VERSION}}),
        )
        .await?;
        self.send(json!({"method":"initialized","params":{}})).await
    }

    async fn start(
        &mut self,
        mut params: Value,
        prompt: String,
        turn: &mut Turn,
    ) -> io::Result<()> {
        self.initialize(turn).await?;
        let settings = params
            .as_object_mut()
            .ok_or_else(|| io::Error::other("invalid settings"))?;
        let roots = settings.remove("allowedRoots").unwrap_or_default();
        let after = settings.remove("continueAfter").unwrap_or_default();
        let method = if turn.thread.is_some() {
            turn_id(after.as_str())?;
            "thread/resume"
        } else {
            "thread/start"
        };
        let response = self.request(turn, 2, method, params.clone()).await?;
        let thread = &response["thread"];
        let id = thread["id"]
            .as_str()
            .filter(|id| session::valid_id(id))
            .ok_or_else(|| io::Error::other("invalid thread id"))?;
        let resume = turn.thread.as_deref();
        if resume.is_some_and(|expected| id != expected) {
            return Err(io::Error::other("resumed a different thread"));
        }
        turn.thread = Some(id.into());
        turn.emit(json!({"type":"thread.started"}))?;
        if !authorized(&params, &roots, &response) {
            return Err(io::Error::other(
                "server did not confirm runner permissions",
            ));
        }
        if params.get("threadId").is_some() {
            if !settled(thread, &after) {
                return Err(io::Error::other("cannot continue an unsettled thread"));
            }
        } else if thread["status"]["type"] == "active"
            || thread["turns"]
                .as_array()
                .is_some_and(|turns| !turns.is_empty())
        {
            return Err(io::Error::other("expected a fresh thread"));
        }
        turn.failure_status = "uncertain";
        let response = self
            .request(
                turn,
                3,
                "turn/start",
                json!({
                    "threadId":id,"input":[{"type":"text","text":prompt}]
                }),
            )
            .await?;
        let started = &response["turn"];
        let turn_id = turn_id(started["id"].as_str())?;
        if response.get("threadId").is_some_and(|value| value != id)
            || started.get("threadId").is_some_and(|value| value != id)
            || thread["turns"]
                .as_array()
                .is_some_and(|turns| turns.iter().any(|old| old["id"] == turn_id))
        {
            return Err(io::Error::other("unexpected turn identity"));
        }
        turn.id = Some(turn_id.into());
        turn.emit(json!({"type":"turn.started"}))?;
        if started["status"] != "inProgress" || !started["error"].is_null() {
            return Err(terminal_error(turn, started));
        }
        Ok(())
    }

    async fn execute(
        &mut self,
        params: Value,
        prompt: String,
        turn: &mut Turn,
    ) -> io::Result<String> {
        timeout(Duration::from_secs(60), self.start(params, prompt, turn))
            .await
            .map_err(|_| io::Error::other("turn start timed out"))??;
        let mut pending = std::mem::take(&mut self.pending).into_iter();
        loop {
            let frame = match pending.next() {
                Some(frame) => frame,
                None => self.receive().await?,
            };
            let method = frame["method"]
                .as_str()
                .ok_or_else(|| io::Error::other("unexpected response"))?;
            let params = &frame["params"];
            if params["threadId"].as_str() != turn.thread.as_deref() {
                continue;
            }
            if method == "turn/completed"
                && frame.get("id").is_none()
                && params["turn"]["id"].as_str() == turn.id.as_deref()
            {
                return turn.finish(&params["turn"]);
            }
            if params["turnId"].as_str() != turn.id.as_deref() {
                continue;
            }
            if frame.get("id").is_some() {
                turn.failure_status = "denied";
                turn.emit(json!({"type":"item.denied","method":method,"command":params["command"].as_str()}))?;
                return Err(io::Error::other("interactive server request denied"));
            }
            match method {
                "error" if params["willRetry"] != true => {
                    turn.failure_status = "failed";
                    return Err(failure(&params["error"]));
                }
                "item/agentMessage/delta" => {
                    let delta = params["delta"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("missing delta"))?;
                    turn.emit(
                        json!({"type":"item.updated","item":{"type":"agent_message","text":delta}}),
                    )?;
                }
                "item/completed" => turn.item(&params["item"], true)?,
                _ => {}
            }
        }
    }

    async fn recover(&mut self, turn: &mut Turn) -> io::Result<String> {
        self.initialize(turn).await?;
        let response = self
            .request(
                turn,
                2,
                "thread/read",
                json!({
                    "threadId":turn.thread,"includeTurns":true
                }),
            )
            .await?;
        let thread = &response["thread"];
        if thread["id"].as_str() != turn.thread.as_deref() {
            return Err(io::Error::other("reconnected to a different thread"));
        }
        let mut matches = thread["turns"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|saved| saved["id"].as_str() == turn.id.as_deref());
        let saved = matches
            .next()
            .filter(|_| matches.next().is_none())
            .ok_or_else(|| io::Error::other("cannot identify saved turn"))?;
        if saved.get("threadId").is_some_and(|id| *id != thread["id"]) {
            return Err(io::Error::other("saved turn belongs to another thread"));
        }
        if saved["status"] != "completed" || !saved["error"].is_null() {
            return Err(terminal_error(turn, saved));
        }
        if saved.get("itemsView").is_some_and(|view| view != "full") {
            return Err(io::Error::other("incomplete turn history"));
        }
        turn.text.clear();
        turn.complete = false;
        for item in saved["items"].as_array().into_iter().flatten() {
            turn.item(item, false)?;
        }
        turn.finish(saved)
    }
}

fn authorized(params: &Value, roots: &Value, response: &Value) -> bool {
    let cwd = &params["cwd"];
    let sandbox = &response["sandbox"];
    if !cwd.as_str().is_some_and(|path| path.starts_with('/'))
        || response["cwd"] != *cwd
        || response["thread"]
            .get("cwd")
            .is_some_and(|path| path != cwd)
        || response["approvalPolicy"] != "never"
    {
        return false;
    }
    match params["sandbox"].as_str() {
        Some("danger-full-access") => sandbox["type"] == "dangerFullAccess",
        Some("read-only") => {
            sandbox["type"] == "readOnly"
                && sandbox["networkAccess"] == false
                && sandbox
                    .get("writableRoots")
                    .is_none_or(|r| r.as_array().is_some_and(Vec::is_empty))
        }
        Some("workspace-write") => {
            let allowed = roots.as_array().map(Vec::as_slice).unwrap_or_default();
            sandbox["type"] == "workspaceWrite"
                && sandbox["networkAccess"] == false
                && sandbox["excludeTmpdirEnvVar"] == true
                && sandbox["excludeSlashTmp"] == true
                && sandbox["writableRoots"].as_array().is_some_and(|paths| {
                    paths
                        .iter()
                        .all(|path| path == cwd || allowed.contains(path))
                })
        }
        _ => false,
    }
}

fn settled(thread: &Value, after: &Value) -> bool {
    let Some(turns) = thread["turns"].as_array() else {
        return false;
    };
    thread["status"]["type"] == "idle"
        && turns.last().is_some_and(|last| {
            last["id"] == *after && last["status"] == "completed" && last["error"].is_null()
        })
        && turns.iter().filter(|prior| prior["id"] == *after).count() == 1
        && turns.iter().all(|prior| {
            prior["id"].as_str().is_some_and(|id| !id.trim().is_empty())
                && matches!(
                    prior["status"].as_str(),
                    Some("completed" | "interrupted" | "failed")
                )
        })
}

impl Turn {
    fn message<'a>(&mut self, item: &'a Value) -> io::Result<&'a str> {
        let message = item["text"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing agent message"))?;
        if !self.phased {
            self.text.clear();
        }
        if matches!(
            item["phase"].as_str(),
            Some("partial_answer" | "final_answer")
        ) {
            self.phased = true;
            self.complete = item["phase"] == "final_answer" && !message.trim().is_empty();
            append_answer(&mut self.text, message)?;
        } else if !self.phased {
            self.complete = item["phase"].is_null() && !message.trim().is_empty();
            if self.complete {
                append_answer(&mut self.text, message)?;
            }
        }
        Ok(message)
    }

    fn item(&mut self, item: &Value, stream: bool) -> io::Result<()> {
        match item["type"].as_str() {
            Some("agentMessage") => {
                let message = self.message(item)?;
                if stream {
                    self.emit(
                        json!({"type":"item.completed","item":{"type":"agent_message","text":message}}),
                    )?;
                }
            }
            Some(method @ ("commandExecution" | "fileChange"))
                if denied_status(&item["status"]) =>
            {
                let id = item["id"]
                    .as_str()
                    .filter(|id| !id.is_empty() && id.len() <= 256)
                    .ok_or_else(|| io::Error::other("missing denial identity"))?;
                if self.denied.insert((method.into(), id.into())) {
                    if self.denied.len() > 256 {
                        return Err(io::Error::other("too many denials"));
                    }
                    self.emit(json!({"type":"item.denied","method":method,"command":item["command"].as_str()}))?;
                }
            }
            Some("commandExecution") if stream => {
                self.emit(json!({"type":"item.completed","item":{
                    "type":"command_execution","status":item["status"],
                    "command":item["command"],"exit_code":item["exitCode"]
                }}))?;
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, completed: &Value) -> io::Result<String> {
        if completed["status"] != "completed" || !completed["error"].is_null() {
            return Err(terminal_error(self, completed));
        }
        self.failure_status = "failed";
        if !self.complete {
            return Err(io::Error::other("turn completed without a final answer"));
        }
        Ok(std::mem::take(&mut self.text))
    }
}

fn terminal_error(turn: &mut Turn, completed: &Value) -> io::Error {
    match completed["status"].as_str() {
        Some("interrupted" | "cancelled") => {
            turn.failure_status = "cancelled";
            io::Error::other("turn interrupted")
        }
        Some("failed" | "completed") => {
            turn.failure_status = "failed";
            failure(&completed["error"])
        }
        _ => io::Error::other("turn outcome is uncertain"),
    }
}

fn append_answer(answer: &mut String, message: &str) -> io::Result<()> {
    if !answer.is_empty() && !message.is_empty() {
        answer.push('\n');
    }
    if answer.len() + message.len() > MESSAGE_LIMIT {
        return Err(io::Error::other("message exceeds runner limit"));
    }
    answer.push_str(message);
    Ok(())
}

fn failure(error: &Value) -> io::Error {
    let message = error["message"].as_str().unwrap_or("turn did not complete");
    io::Error::other(message.chars().take(4096).collect::<String>())
}
