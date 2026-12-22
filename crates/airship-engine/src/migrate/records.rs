use super::Record;
use crate::{
    decisions::{Asker, Decision, DecisionInput},
    delivery::{Message, Queue},
    operations::hash,
    runtimes::LaunchSpec,
    storage::{Error, Result},
    units::{self, Inputs, Spec, Unit, store::Stopped},
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Default)]
pub(crate) struct Import {
    pub units: Vec<Stopped>,
    pub queues: Vec<Queue>,
    pub decisions: Vec<Decision>,
}

pub(super) struct Issue {
    pub source: String,
    pub reason: &'static str,
}

struct Fields(Map<String, Value>);
impl Fields {
    fn new(value: &Value) -> Result<Self> {
        Ok(Self(
            value.as_object().cloned().ok_or(Error::MigrationRequired)?,
        ))
    }
    fn optional<T: DeserializeOwned>(&mut self, key: &str) -> Result<Option<T>> {
        self.0
            .remove(key)
            .filter(|value| !value.is_null())
            .map(serde_json::from_value)
            .transpose()
            .map_err(Error::from)
    }
    fn required<T: DeserializeOwned>(&mut self, key: &str) -> Result<T> {
        self.optional(key)?.ok_or(Error::MigrationRequired)
    }
    fn empty(&mut self, keys: &[&str]) -> Result<()> {
        for key in keys {
            if let Some(value) = self.0.remove(*key)
                && !value.is_null()
                && value != json!({})
                && value != json!([])
                && value != json!(false)
                && value != json!("")
            {
                return Err(Error::MigrationRequired);
            }
        }
        Ok(())
    }
    fn literal(&mut self, key: &str, allowed: &[&str]) -> Result<()> {
        if let Some(value) = self.optional::<String>(key)?
            && !allowed.contains(&value.as_str())
        {
            return Err(Error::MigrationRequired);
        }
        Ok(())
    }
    fn finish(self) -> Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Error::MigrationRequired)
        }
    }
}

fn identity(kind: &str, source: &str) -> String {
    let digest = hash(format!("migration/{kind}/{source}").as_bytes());
    digest[..32].to_owned()
}

fn merge<T: PartialEq>(applied: Option<T>, requested: Option<T>) -> Result<Option<T>> {
    if applied
        .as_ref()
        .zip(requested.as_ref())
        .is_some_and(|(a, b)| a != b)
    {
        return Err(Error::MigrationRequired);
    }
    Ok(applied.or(requested))
}

fn stopped(
    home: &Path,
    source: &str,
    value: &Value,
    specification: &Value,
    history: bool,
) -> Result<Stopped> {
    let mut state = Fields::new(value)?;
    let mut spec = Fields::new(specification)?;
    let name: String = state.required("name")?;
    if !units::valid_name(&name) || spec.required::<String>("name")? != name {
        return Err(Error::MigrationRequired);
    }
    let host: String = state.required("host")?;
    if !crate::config::valid_id(&host)
        || spec
            .optional::<String>("host")?
            .is_some_and(|saved| saved != host)
    {
        return Err(Error::MigrationRequired);
    }
    let runtime = merge(
        state.optional::<String>("runtime")?,
        spec.optional("runtime")?,
    )?
    .ok_or(Error::MigrationRequired)?;
    let role = merge(state.optional::<String>("role")?, spec.optional("role")?)?
        .ok_or(Error::MigrationRequired)?;
    let cwd = merge(
        state.optional::<String>(if history { "cwd" } else { "dir" })?,
        spec.optional("cwd")?,
    )?
    .ok_or(Error::MigrationRequired)?;
    let session: String = state.required("session_id")?;
    if runtime.is_empty()
        || role.is_empty()
        || !Path::new(&cwd).is_absolute()
        || session.is_empty()
        || session.len() > 256
        || session.chars().any(char::is_control)
    {
        return Err(Error::MigrationRequired);
    }
    if spec
        .optional::<String>("resume_id")?
        .is_some_and(|saved| saved != session)
    {
        return Err(Error::MigrationRequired);
    }
    let started = state.required::<u64>("started")?;
    let closed = if history {
        Some(state.required::<u64>("closed")?)
    } else {
        None
    };
    if started > i64::MAX as u64
        || closed.is_some_and(|closed| closed < started || closed > i64::MAX as u64)
    {
        return Err(Error::MigrationRequired);
    }
    let permissions = merge(
        state.optional::<String>("permission")?,
        spec.optional("permission")?,
    )?
    .ok_or(Error::MigrationRequired)?;
    if !["ask", "auto", "unattended"].contains(&permissions.as_str()) {
        return Err(Error::MigrationRequired);
    }
    let framework = merge(
        state.optional::<String>("framework")?,
        spec.optional("framework")?,
    )?
    .ok_or(Error::MigrationRequired)?;
    let caps = merge(state.optional::<Value>("caps")?, spec.optional("caps")?)?
        .ok_or(Error::MigrationRequired)?;
    let mut caps = Fields::new(&caps)?;
    let mut capabilities = BTreeSet::new();
    for (key, native) in [
        ("refresh", "refresh"),
        ("inbox", "inbox"),
        ("restart", "restart"),
        ("may_ask", "ask"),
    ] {
        if caps.optional::<bool>(key)?.unwrap_or(false) {
            capabilities.insert(native.to_owned());
        }
    }
    let oneshot = caps.optional::<bool>("oneshot")?.unwrap_or(false);
    caps.finish()?;
    let added: Vec<String> = spec.optional("add_caps")?.unwrap_or_default();
    if added.iter().any(|cap| !capabilities.contains(cap)) {
        return Err(Error::MigrationRequired);
    }
    let model = merge(state.optional::<String>("model")?, spec.optional("model")?)?;
    let effort = merge(
        state.optional::<String>("effort")?,
        spec.optional("effort")?,
    )?;
    let tier = merge(state.optional::<String>("tier")?, spec.optional("tier")?)?;
    let weight = merge(
        state.optional::<String>("weight")?,
        spec.optional("weight")?,
    )?;
    let parent = merge(
        state.optional::<String>("parent")?,
        spec.optional("parent")?,
    )?;
    let tags = merge(
        state.optional::<BTreeMap<String, String>>("tags")?,
        spec.optional("tags")?,
    )?
    .unwrap_or_default();
    let inputs = Inputs {
        ctx_limit: merge(state.optional("ctx_limit")?, spec.optional("ctx_limit")?)?,
        ctx_window: state.optional("ctx_window")?,
        ctx_limit_source: merge(
            state.optional("ctx_limit_source")?,
            spec.optional("ctx_limit_source")?,
        )?,
        window_source: state.optional("window_source")?,
        model_source: merge(
            state.optional("model_source")?,
            spec.optional("model_source")?,
        )?,
        effort_source: state.optional("effort_source")?,
        tier_option: false,
        runtime_capabilities: BTreeSet::new(),
    };
    let prompt = spec.optional("prompt")?;
    let brief = spec.optional("brief")?;
    spec.literal("kind", &["session"])?;
    spec.literal("cwd_strategy", &["caller", "repo", "none"])?;
    spec.empty(&[
        "provider",
        "worktree",
        "prompt_file",
        "settings",
        "argv",
        "run",
        "framework_role",
        "on_move",
        "allow",
        "context_snapshot",
    ])?;
    spec.finish()?;
    let socket = state.optional::<String>("socket")?.unwrap_or_default();
    state.literal("kind", &["session"])?;
    state.literal("origin", &["launched"])?;
    state.literal("server", &["airship"])?;
    state.literal("activity", &["stopped"])?;
    state.empty(&[
        "pane_id",
        "pane_pid",
        "target",
        "move",
        "pending",
        "pending_policy",
        "delivery_claim",
        "hook_delivery_attempt",
        "hook_delivery_pending",
        "provider",
        "in_place",
    ])?;
    state.optional::<u64>("updated")?;
    if state.optional::<bool>("auto")? == Some(false) {
        return Err(Error::MigrationRequired);
    }
    state.optional::<Value>("outbox")?;
    state.optional::<Value>("queue_delivered")?;
    state.optional::<u64>("queue_revision")?;
    if history {
        for key in [
            "id",
            "spec",
            "exit",
            "last_line",
            "move_id",
            "moved_to",
            "adopted_as",
            "resumable",
        ] {
            state.0.remove(key);
        }
    }
    state.finish()?;
    let id = identity("unit", source);
    let launch_id = identity("launch", source);
    let spec = Spec {
        worktree: None,
        socket,
        inputs,
        role,
        runtime,
        cwd: cwd.clone(),
        tier,
        weight,
        model: model.clone(),
        effort: effort.clone(),
        permissions: permissions.clone(),
        permission_override: None,
        framework,
        parent,
        tags,
        capabilities,
        oneshot,
        runner: None,
        launch: LaunchSpec {
            move_trust: None,
            unit: name.clone(),
            cwd,
            unit_dir: home
                .join("units")
                .join(&name)
                .join(&launch_id)
                .display()
                .to_string(),
            mode: "tui".into(),
            model,
            provider: None,
            effort,
            permission: permissions,
            allow: vec![],
            brief,
            prompt,
            session_id: Some(session.clone()),
            resume_id: Some(session.clone()),
            skills_dir: None,
            extra_dirs: vec![],
            env: BTreeMap::new(),
        },
    };
    Ok(Stopped {
        unit: Unit {
            id,
            name,
            host,
            spec,
            launch_id,
            session_id: Some(session),
            conversation_revision: 0,
            pane: None,
            phase: if history { "closed" } else { "stopped" }.into(),
            diagnostic: None,
            revision: 1,
            started,
            closed,
            operation_id: identity("operation", source),
        },
        history: history.then(|| value.clone()),
    })
}

fn queue(unit: &Unit, value: &Value) -> Result<Queue> {
    let mut messages = Vec::new();
    let mut ids = BTreeSet::new();
    for (key, status) in [("queue_delivered", "delivered"), ("outbox", "pending")] {
        let entries = value
            .get(key)
            .filter(|value| !value.is_null())
            .map(|value| value.as_array().ok_or(Error::MigrationRequired))
            .transpose()?;
        for (index, value) in entries.into_iter().flatten().enumerate() {
            let mut fields = if value.is_string() {
                Fields::new(&json!({"text":value}))?
            } else {
                Fields::new(value)?
            };
            let id = fields
                .optional::<String>("id")?
                .unwrap_or_else(|| format!("m-{}", identity(key, &format!("{}/{index}", unit.id))));
            if id.is_empty()
                || !ids.insert(id.clone())
                || fields
                    .optional::<String>("status")?
                    .is_some_and(|saved| saved != status)
            {
                return Err(Error::MigrationRequired);
            }
            let text: String = fields.required("text")?;
            crate::delivery::forbid_forgery(&text)?;
            let attachments: Vec<crate::delivery::attachments::Attachment> =
                fields.optional("attachments")?.unwrap_or_default();
            crate::delivery::attachments::validate_descriptors(&attachments)?;
            if !attachments.is_empty() {
                return Err(Error::MigrationRequired);
            }
            let created_at = fields.optional("created")?.unwrap_or(unit.started);
            let error = fields.optional("error")?;
            let delivered_at = fields.optional("delivered_at")?;
            let session_id = fields.optional("session_id")?;
            fields.finish()?;
            messages.push(Message {
                native_event_id: None,
                control_receipt: None,
                nudge: None,
                tick: None,
                conversation_revision: None,
                operation: identity("message", &format!("{}/{id}", unit.id)),
                id,
                text,
                attachments,
                status: status.into(),
                created_at,
                error,
                delivered_at,
                session_id,
                draft: false,
            });
        }
    }
    if messages
        .iter()
        .filter(|message| message.status == "pending")
        .count()
        > 20
        || messages
            .iter()
            .filter(|message| message.status == "delivered")
            .count()
            > 20
    {
        return Err(Error::MigrationRequired);
    }
    Ok(Queue {
        unit: unit.id.clone(),
        revision: value
            .get("queue_revision")
            .map(|value| value.as_u64().ok_or(Error::MigrationRequired))
            .transpose()?
            .unwrap_or(0),
        messages,
    })
}

fn decision(value: &Value, units: &BTreeMap<String, String>) -> Result<Decision> {
    let mut fields = Fields::new(value)?;
    let mut asker: Asker = fields.required("asker")?;
    if let Asker::Unit { unit } = &mut asker {
        *unit = units.get(unit).cloned().ok_or(Error::MigrationRequired)?;
    }
    let input = DecisionInput {
        action: None,
        asker,
        question: fields.required("question")?,
        recommendation: fields.required("recommendation")?,
        options: fields.optional("options")?.unwrap_or_default(),
        context: fields.optional("context")?.unwrap_or_default(),
    };
    input.validate()?;
    let id = fields.required("id")?;
    let host = fields.required("host")?;
    let status: String = fields.required("status")?;
    let created_at = fields.required("created")?;
    let answer: Option<String> = fields.optional("answer")?;
    let answered_at: Option<u64> = fields.optional("answered")?;
    let delivered = fields.optional("delivered")?.unwrap_or(false);
    let delivered_at = fields.optional("delivered_at")?;
    let delivered_via = fields.optional("delivered_via")?;
    let answered_by = fields.optional("answered_by")?;
    let delivery: String = fields.required("delivery")?;
    if !["open", "answered", "resolved"].contains(&status.as_str())
        || !["pane", "hook", "poll"].contains(&delivery.as_str())
        || status == "answered" && (answer.is_none() || answered_at.is_none())
        || status == "open" && (answer.is_some() || answered_at.is_some() || delivered)
        || created_at > i64::MAX as u64
        || answered_at.is_some_and(|at| at < created_at || at > i64::MAX as u64)
        || delivered_at.is_some_and(|at: u64| at < created_at || at > i64::MAX as u64)
        || delivered && (delivered_at.is_none() || delivered_via.is_none())
    {
        return Err(Error::MigrationRequired);
    }
    fields.empty(&[
        "delivery_pending",
        "delivery_attempt",
        "delivery_error",
        "delivery_hint",
        "moving_from_status",
        "moving_to",
        "resolved_at",
        "action",
        "age_s",
        "asker_live",
    ])?;
    fields.finish()?;
    Ok(Decision {
        id,
        host,
        input,
        status,
        revision: 1,
        created_at,
        updated_at: answered_at.unwrap_or(created_at),
        answer,
        answered_at,
        answered_by,
        delivery,
        delivered,
        delivered_at,
        delivered_via,
        moving_from_status: None,
        moving_to: None,
    })
}

pub(super) fn prepare(
    source_home: &Path,
    target_home: &Path,
    uid: u32,
    manifest: &[Record],
) -> std::result::Result<Import, Issue> {
    let mut records = BTreeMap::new();
    for record in manifest {
        let read = || -> Result<Value> {
            let bytes = super::offline::verified_record(source_home, record, uid)?;
            Ok(serde_json::from_slice(&bytes)?)
        };
        let value = read().map_err(|_| Issue {
            source: record.path.clone(),
            reason: "legacy_input_changed_or_unreadable",
        })?;
        records.insert(record.path.clone(), value);
    }
    let mut imported = Import::default();
    let mut used = BTreeSet::new();
    let mut unit_ids = BTreeMap::new();
    let issue = |source: &str| Issue {
        source: source.into(),
        reason: "legacy_record_not_losslessly_representable",
    };
    for (path, value) in &records {
        if path == "config.json" || path == "host.json" {
            crate::config::document::validate(value).map_err(|_| issue(path))?;
            used.insert(path.clone());
        } else if path == "install.json" && value == &json!({"scheduler":false,"outside":[]}) {
            used.insert(path.clone());
        } else if Path::new(path).parent() == Some(Path::new("state")) {
            let name = value["name"].as_str().ok_or_else(|| issue(path))?;
            let spec_path = format!("units/{name}/spec.json");
            let spec = records.get(&spec_path).ok_or_else(|| issue(&spec_path))?;
            let saved = stopped(target_home, path, value, spec, false).map_err(|_| issue(path))?;
            let queue = queue(&saved.unit, value).map_err(|_| Issue {
                source: path.clone(),
                reason: "legacy_queue_not_losslessly_representable",
            })?;
            if unit_ids
                .insert(name.to_owned(), saved.unit.id.clone())
                .is_some()
            {
                return Err(issue(path));
            }
            imported.queues.push(queue);
            imported.units.push(saved);
            used.insert(path.clone());
            used.insert(spec_path);
        } else if Path::new(path).parent() == Some(Path::new("history")) {
            if value["id"].as_str() != Path::new(path).file_stem().and_then(|stem| stem.to_str()) {
                return Err(issue(path));
            }
            let saved =
                stopped(target_home, path, value, &value["spec"], true).map_err(|_| issue(path))?;
            imported.units.push(saved);
            used.insert(path.clone());
        }
    }
    for (path, value) in &records {
        if Path::new(path).parent() == Some(Path::new("decisions")) {
            let saved = decision(value, &unit_ids).map_err(|_| issue(path))?;
            if Some(saved.id.as_str()) != Path::new(path).file_stem().and_then(|stem| stem.to_str())
            {
                return Err(issue(path));
            }
            imported.decisions.push(saved);
            used.insert(path.clone());
        } else if Path::new(path).parent() == Some(Path::new("transcripts")) {
            let mut fields = Fields::new(value).map_err(|_| issue(path))?;
            let name = fields.required::<String>("name").map_err(|_| issue(path))?;
            let unit = imported
                .units
                .iter()
                .find(|saved| saved.unit.name == name && saved.unit.closed.is_none())
                .ok_or_else(|| issue(path))?;
            if fields.required::<String>("host").map_err(|_| issue(path))? != unit.unit.host
                || fields
                    .required::<String>("runtime")
                    .map_err(|_| issue(path))?
                    != unit.unit.spec.runtime
                || fields.required::<String>("dir").map_err(|_| issue(path))? != unit.unit.spec.cwd
                || fields
                    .required::<String>("session_id")
                    .map_err(|_| issue(path))?
                    != unit.unit.session_id.clone().ok_or_else(|| issue(path))?
            {
                return Err(issue(path));
            }
            fields.finish().map_err(|_| issue(path))?;
            used.insert(path.clone());
        }
    }
    if let Some(path) = records.keys().find(|path| !used.contains(*path)) {
        return Err(issue(path));
    }
    if imported.units.len() > 10000
        || imported
            .units
            .iter()
            .filter(|record| record.history.is_some())
            .count()
            > 1000
        || imported.decisions.len() > 10000
    {
        return Err(issue("record_limit"));
    }
    Ok(imported)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn spec() -> Value {
        json!({"name":"sample","runtime":"fixture","role":"agent","cwd":"/fixture/project","permission":"ask","framework":"none","caps":{"refresh":true,"inbox":true,"restart":true,"may_ask":true,"oneshot":false}})
    }
    fn state() -> Value {
        json!({"name":"sample","host":"box-a","runtime":"fixture","role":"agent","dir":"/fixture/project","session_id":"retained-session","started":1,"queue_revision":9,"outbox":[{"id":"first","text":"first\nbody","status":"pending"},{"id":"second","text":"second body","status":"pending"}]})
    }

    #[test]
    fn strict_mapping_retains_session_capabilities_and_queue_order() -> Result<()> {
        let state = state();
        let imported = stopped(
            Path::new("/fixture/home"),
            "state/sample.json",
            &state,
            &spec(),
            false,
        )?;
        assert_eq!(imported.unit.phase, "stopped");
        assert_eq!(
            imported.unit.spec.launch.resume_id.as_deref(),
            Some("retained-session")
        );
        assert!(imported.unit.spec.capabilities.contains("ask"));
        let queue = queue(&imported.unit, &state)?;
        assert_eq!(queue.revision, 9);
        assert_eq!(
            queue
                .messages
                .iter()
                .map(|message| message.id.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "second"]
        );
        assert_eq!(queue.messages[0].text, "first\nbody");
        assert_eq!(
            imported.unit.id,
            stopped(
                Path::new("/fixture/home"),
                "state/sample.json",
                &state,
                &spec(),
                false
            )?
            .unit
            .id
        );
        Ok(())
    }

    #[test]
    fn unrepresented_state_spec_and_delivery_never_become_defaults() -> Result<()> {
        for field in ["pending_policy", "move", "provider", "unexpected"] {
            let mut state = state();
            state[field] = json!({"retained":true});
            assert!(
                stopped(
                    Path::new("/fixture/home"),
                    "state/sample.json",
                    &state,
                    &spec(),
                    false
                )
                .is_err()
            );
        }
        for field in ["worktree", "settings", "allow", "context_snapshot"] {
            let mut spec = spec();
            spec[field] = json!({"retained":true});
            assert!(
                stopped(
                    Path::new("/fixture/home"),
                    "state/sample.json",
                    &state(),
                    &spec,
                    false
                )
                .is_err()
            );
        }
        let imported = stopped(
            Path::new("/fixture/home"),
            "state/sample.json",
            &state(),
            &spec(),
            false,
        )?;
        let mut uncertain = state();
        uncertain["outbox"][0]["status"] = json!("delivery_unknown");
        assert!(queue(&imported.unit, &uncertain).is_err());
        Ok(())
    }

    #[test]
    fn decision_identity_and_multiline_answer_are_lossless() -> Result<()> {
        let units = BTreeMap::from([("sample".into(), "mapped-unit".into())]);
        let value = json!({"id":"d-fixture","host":"box-a","asker":{"kind":"unit","unit":"sample"},"question":"Keep?","recommendation":"Yes","context":"context","options":["Yes","No"],"status":"answered","created":1,"answered":2,"answer":"Yes\nverbatim","delivery":"pane","delivered":false});
        let saved = decision(&value, &units)?;
        assert_eq!(saved.id, "d-fixture");
        assert_eq!(saved.answer.as_deref(), Some("Yes\nverbatim"));
        assert_eq!(
            saved.input.asker,
            Asker::Unit {
                unit: "mapped-unit".into()
            }
        );
        assert!(decision(&value, &BTreeMap::new()).is_err());
        let mut uncertain = value;
        uncertain["delivery_pending"] = json!(true);
        assert!(decision(&uncertain, &units).is_err());
        Ok(())
    }
}
