use super::*;
use airship_protocol::ipc::bulk::Content;
use moves::arrival::{self, Place};

pub(super) const LOG_SCHEMA: &str = "airship/move-log/v1";
const LIMIT: Duration = Duration::from_secs(4);

pub(super) fn subject(reference: &moves::session::SessionRef) -> Value {
    reference
        .log()
        .and_then(|(id, log)| Some(json!({"id":id,"log":log.to_str()?})))
        .unwrap_or_default()
}

pub(super) async fn earlier(
    adapter: Option<airship_engine::runtimes::ReadAdapter>,
    config: &Path,
    landing: Option<&Path>,
    same_host: bool,
    subject: &Value,
) -> Value {
    let (Some(adapter), Some(cwd), Some(id), Some(log)) = (
        adapter,
        landing.map(Path::to_path_buf),
        subject["id"].as_str().map(String::from),
        subject["log"].as_str().map(PathBuf::from),
    ) else {
        return Value::Null;
    };
    let config = config.to_path_buf();
    let found = tokio::task::spawn_blocking(move || {
        let place = Place {
            config: &config,
            cwd: &cwd,
            same_host,
        };
        adapter.earlier_copy(&place, &id, &log)
    });
    match tokio::time::timeout(LIMIT, found).await {
        Ok(Ok(Ok(None))) => json!({"found":false}),
        Ok(Ok(Ok(Some((content, open))))) => json!({"found":true,"content":content,"open":open}),
        _ => Value::Null,
    }
}

pub(super) async fn opening(service: &Service, request: &Value) -> Result<Value, ErrorRecord> {
    let saved = unit(service, request["unit"].as_str().unwrap_or_default()).await?;
    let bytes = request["bytes"]
        .as_u64()
        .ok_or_else(|| error("invalid_value", "Conversation length is missing"))?;
    let (reference, _, _) = native(service, &saved, false).await?;
    Ok(json!({"content":head(reference, bytes).await?}))
}

async fn head(
    reference: moves::session::SessionRef,
    bytes: u64,
) -> Result<Option<Content>, ErrorRecord> {
    tokio::task::spawn_blocking(move || match reference.log() {
        Some((_, log)) => arrival::head(&reference.config, log, bytes).map_err(adapter_error),
        None => Ok(None),
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
}

pub(super) async fn ask_source(
    service: &Service,
    caller: &mut VerifiedCaller,
    source: &PreflightInspection,
    destination: &str,
    body: &Value,
) -> Option<Value> {
    let probe = Invocation {
        command: CommandId::MoveCheck,
        arguments: json!({"target":source.saved.name,"to":destination})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        options: Default::default(),
    };
    Box::pin(super::super::config::remote(
        service,
        caller,
        probe,
        &source.saved.host,
        Some(body.to_string()),
    ))
    .await
    .ok()
}

pub(super) async fn compare(
    service: &Service,
    caller: &mut VerifiedCaller,
    source: &PreflightInspection,
    destination: &str,
    facts: &Value,
) -> Option<bool> {
    let content: Content = serde_json::from_value(facts["content"].clone()).ok()?;
    if facts["open"] == true {
        return None;
    }
    let opening = async {
        if source.saved.host == service.host {
            return head(source.reference.clone(), content.bytes).await.ok();
        }
        let body = json!({"schema":LOG_SCHEMA,"unit":source.saved.id,"bytes":content.bytes});
        let answer = ask_source(service, caller, source, destination, &body).await?;
        serde_json::from_value(answer["content"].clone()).ok()
    };
    let opening: Option<Content> = tokio::time::timeout(LIMIT, opening).await.ok()??;
    Some(opening.as_ref() == Some(&content))
}

pub(super) fn verdict(
    subject: &Value,
    facts: &Value,
    stays: bool,
    continues: Option<bool>,
) -> Value {
    let (level, title, remedy) = if subject.is_null() {
        ("pass", "No conversation to compare", "")
    } else if facts["found"] == false {
        (
            "pass",
            "The destination has no earlier copy of this conversation",
            "",
        )
    } else if facts["found"] == true && stays {
        (
            "info",
            "The destination keeps its own copy of this conversation",
            "",
        )
    } else if facts["open"] == true {
        (
            "fail",
            "This conversation is open on the destination",
            "Close it there, then move again",
        )
    } else {
        match continues {
            Some(true) => (
                "info",
                "The destination's earlier copy of this conversation will be brought up to date",
                "",
            ),
            Some(false) => (
                "fail",
                "The destination has a different version of this conversation",
                "Move with --carry handoff to start a new conversation there and keep both versions",
            ),
            None => (
                "warn",
                "An earlier copy of this conversation could not be compared",
                "The move compares it again and replaces nothing if the versions differ",
            ),
        }
    };
    moves::options::check("session.copy", level, title, remedy)
}

pub(super) async fn withdraw(service: &Service, destination: &Record) -> Result<(), ErrorRecord> {
    let ran = destination.destination_launch.is_some();
    let id = &destination.binding.id;
    let vaults = ["arrival/unit", "arrival/session"].map(|name| move_directory(service, id, name));
    let folder = original::put_back(service, &destination.binding).await;
    tokio::task::spawn_blocking(move || {
        vaults
            .into_iter()
            .map(|vault| arrival::undo(&vault?, ran).map_err(adapter_error))
            .fold(folder, Result::and)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_return_is_allowed_only_where_the_other_copy_is_a_beginning()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().canonicalize()?.join(format!(
            "airship-return-{}",
            airship_engine::operations::random_hex(8)?
        ));
        let (source, destination) = (root.join("source"), root.join("destination"));
        let log = Path::new("sessions/rollout-fixture.jsonl");
        std::fs::create_dir_all(source.join("sessions"))?;
        std::fs::create_dir_all(destination.join("sessions"))?;
        std::fs::write(source.join(log), "one\ntwo\n")?;
        let reference = moves::session::SessionRef {
            id: Some("fixture".into()),
            config: source,
            files: vec![log.into()],
            locks: Vec::new(),
            live_records: None,
            bytes: 8,
            warnings: Vec::new(),
            runtime_version: None,
        };
        let subject = subject(&reference);
        for (copy, resumed, handed_off) in [
            (None, "pass", "pass"),
            (Some("one\n"), "info", "info"),
            (Some("one\ntwo\n"), "info", "info"),
            (Some("one\ntwo\nthree\n"), "fail", "info"),
            (Some("one\nelse\n"), "fail", "info"),
        ] {
            if let Some(copy) = copy {
                std::fs::write(destination.join(log), copy)?;
            }
            let facts = earlier(
                Some(airship_engine::runtimes::ReadAdapter::Codex),
                &destination,
                Some(&root),
                false,
                &subject,
            )
            .await;
            let continues = match serde_json::from_value::<Content>(facts["content"].clone()) {
                Ok(content) => Some(
                    head(reference.clone(), content.bytes)
                        .await
                        .map_err(|failure| failure.message)?
                        == Some(content),
                ),
                Err(_) => None,
            };
            let level = |stays| verdict(&subject, &facts, stays, continues)["level"].clone();
            assert_eq!(level(false), resumed, "{copy:?}");
            assert_eq!(level(true), handed_off, "{copy:?}");
        }
        let open = json!({"found":true,"open":true});
        assert_eq!(verdict(&subject, &open, false, None)["level"], "fail");
        assert_eq!(
            verdict(&subject, &Value::Null, false, None)["level"],
            "warn"
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
