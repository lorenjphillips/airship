use airship_engine::{
    runtimes::codex::{launch::APP_SERVER_TURN, session},
    units::step_exec::Tail,
};
use airship_protocol::ipc::bulk::TEXT_LIMIT;
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    process::{ExitCode, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    time::timeout,
};

const MESSAGE_LIMIT: usize = 512 * 1024;

pub fn turn(args: &[String]) -> Option<ExitCode> {
    if args.first()?.as_str() != APP_SERVER_TURN {
        return None;
    }
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .and_then(|runtime| runtime.block_on(run(&args[1..])));
    Some(match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let message = format!("Codex App Server: {error}");
            let _ = emit(json!({"type":"turn.failed","message":message}));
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

async fn run(args: &[String]) -> io::Result<()> {
    let (params, config) = args
        .split_first()
        .ok_or_else(|| io::Error::other("missing thread settings"))?;
    let params = serde_json::from_str(params)?;
    let mut prompt = String::new();
    io::stdin()
        .take(TEXT_LIMIT as u64 + 1)
        .read_to_string(&mut prompt)?;
    if prompt.len() > TEXT_LIMIT {
        return Err(io::Error::other("prompt exceeds runner limit"));
    }
    let mut child = Command::new("codex")
        .args(["app-server", "--listen", "stdio://"])
        .args(config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut server = Server {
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
    };
    let result = server.execute(params, prompt).await;
    drop(server.input);
    match timeout(Duration::from_secs(2), child.wait()).await {
        Ok(status) => {
            let status = status?;
            if result.is_ok() && !status.success() {
                return Err(io::Error::other(format!("server exited with {status}")));
            }
        }
        Err(_) => child.kill().await?,
    }
    emit(json!({"type":"turn.completed","message":result?}))
}

struct Server {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Server {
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
            return Err(io::Error::other("unexpected EOF before turn completion"));
        }
        let frame: Value = serde_json::from_slice(&bytes)?;
        if frame.get("method").is_some() && frame.get("id").is_some() {
            return Err(io::Error::other(
                "server request refused, interactive approvals are unsupported",
            ));
        }
        if !frame["error"].is_null() {
            return Err(failure(&frame["error"]));
        }
        if frame["method"] == "error" && frame["params"]["willRetry"] != true {
            return Err(failure(&frame["params"]["error"]));
        }
        Ok(frame)
    }

    async fn request(&mut self, id: u64, method: &str, params: Value) -> io::Result<Value> {
        self.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        loop {
            let mut frame = self.receive().await?;
            if frame["id"] == id && frame["result"].is_object() {
                return Ok(frame["result"].take());
            }
            if !frame["method"].is_string() || frame["method"] == "turn/completed" {
                return Err(io::Error::other(format!("unexpected response to {method}")));
            }
        }
    }

    async fn start(&mut self, params: Value, prompt: String) -> io::Result<(String, String)> {
        self.request(
            1,
            "initialize",
            json!({"clientInfo":{"name":"airship","version":airship_protocol::VERSION}}),
        )
        .await?;
        self.send(json!({"method":"initialized","params":{}}))
            .await?;
        let expected = match params["sandbox"].as_str() {
            Some("read-only") => "readOnly",
            Some("workspace-write") => "workspaceWrite",
            Some("danger-full-access") => "dangerFullAccess",
            _ => return Err(io::Error::other("invalid sandbox")),
        };
        let response = self.request(2, "thread/start", params).await?;
        let thread = response["thread"]["id"]
            .as_str()
            .filter(|id| session::valid_id(id))
            .ok_or_else(|| io::Error::other("invalid thread id"))?;
        emit(json!({"type":"thread.started","thread_id":thread}))?;
        if response["approvalPolicy"] != "never" || response["sandbox"]["type"] != expected {
            return Err(io::Error::other(
                "server did not confirm runner permissions",
            ));
        }
        let response = self
            .request(
                3,
                "turn/start",
                json!({
                    "threadId":thread,"input":[{"type":"text","text":prompt}]
                }),
            )
            .await?;
        if response["turn"]["status"] != "inProgress" {
            return Err(failure(&response["turn"]["error"]));
        }
        let turn = response["turn"]["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| io::Error::other("missing turn id"))?;
        Ok((thread.into(), turn.into()))
    }

    async fn execute(&mut self, params: Value, prompt: String) -> io::Result<String> {
        let (thread, turn) = timeout(Duration::from_secs(60), self.start(params, prompt))
            .await
            .map_err(|_| io::Error::other("turn start timed out"))??;
        let mut item_id = String::new();
        let mut answer = String::new();
        let mut text = String::new();
        loop {
            let frame = self.receive().await?;
            let method = frame["method"]
                .as_str()
                .ok_or_else(|| io::Error::other("unexpected response"))?;
            let params = &frame["params"];
            if params["threadId"] != thread {
                continue;
            }
            if method == "turn/completed" && params["turn"]["id"] == turn {
                let completed = &params["turn"];
                if completed["status"] != "completed" || !completed["error"].is_null() {
                    return Err(failure(&completed["error"]));
                }
                append_answer(&mut answer, &text)?;
                if answer.trim().is_empty() {
                    return Err(io::Error::other("turn completed without an answer"));
                }
                return Ok(answer);
            }
            if params["turnId"] != turn {
                continue;
            }
            let item = &params["item"];
            match method {
                "item/agentMessage/delta" => {
                    let id = params["itemId"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("missing item id"))?;
                    if id != item_id {
                        item_id = id.into();
                        text.clear();
                    }
                    let delta = params["delta"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("missing delta"))?;
                    if text.len() + delta.len() > MESSAGE_LIMIT {
                        return Err(io::Error::other("message exceeds runner limit"));
                    }
                    text.push_str(delta);
                    emit(
                        json!({"type":"item.updated","item":{"type":"agent_message","text":delta}}),
                    )?;
                }
                "item/completed" if item["type"] == "agentMessage" => {
                    let message = item["text"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("missing agent message"))?;
                    text.clear();
                    if matches!(
                        item["phase"].as_str(),
                        Some("partial_answer" | "final_answer")
                    ) {
                        append_answer(&mut answer, message)?;
                    } else if item["phase"] != "commentary" {
                        text.push_str(message);
                    }
                    emit(
                        json!({"type":"item.completed","item":{"type":"agent_message","text":message}}),
                    )?;
                }
                "item/completed" if item["type"] == "commandExecution" => {
                    emit(json!({"type":"item.completed","item":{
                        "type":"command_execution","status":item["status"],
                        "command":item["command"],"exit_code":item["exitCode"]
                    }}))?;
                }
                _ => {}
            }
        }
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
