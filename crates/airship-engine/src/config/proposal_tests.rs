use super::*;
use crate::{
    decisions::{Asker, CreateDecision, Decision, DecisionInput, DecisionLimits},
    delivery::{Action as Delivery, Mutation, Reply, Request},
    storage::{Clock, DbReply, DbRequest, SystemClock, Writer},
};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
const SUMMARY: &str = "airship host set box-b --slots 3";

struct Fixture {
    root: std::path::PathBuf,
    paths: Paths,
    writer: Writer,
    generation: String,
}
impl Fixture {
    fn new() -> TestResult<Self> {
        let root = std::env::temp_dir().join(format!("airship-settings-{}", random_hex(12)?));
        std::fs::DirBuilder::new().mode(0o700).create(&root)?;
        let paths = Paths::resolve(&root.join("home"), std::fs::metadata(&root)?.uid())?;
        let config =
            json!({"self":"box-a","hosts":{"box-a":{},"box-b":{"ssh":"box-b","heavy_slots":1}}});
        std::fs::write(paths.home().join("config.json"), config.to_string())?;
        let clock = std::sync::Arc::new(SystemClock);
        let limits = DecisionLimits::default();
        let writer = Writer::open(paths.clone(), "box-a".into(), clock, limits)?;
        let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
            return Err("status missing".into());
        };
        let generation = status.cursor.generation;
        Ok(Self {
            root,
            paths,
            writer,
            generation,
        })
    }
    fn host(&self) -> TestResult<Value> {
        let config = std::fs::read(self.paths.home().join("config.json"))?;
        let config: Value = serde_json::from_slice(&config)?;
        Ok(config["hosts"]["box-b"].clone())
    }
    fn slots(&self) -> TestResult<Value> {
        Ok(self.host()?["slots"].clone())
    }
    fn count(&self, table: &str, kind: &str) -> TestResult<u64> {
        let query = format!("SELECT count(*) FROM {table} WHERE kind=?1");
        let database = Connection::open(self.paths.database())?;
        Ok(database.query_row(&query, [kind], |row| unsigned(row, 0))?)
    }
    fn authorization(operator: bool) -> Authorization {
        let inspect = [InspectionScope::External, InspectionScope::Operator];
        Authorization {
            principal_key: "external:box-a:fixture".into(),
            asker_key: "label:settings".into(),
            policy_revision: 0,
            inspect: inspect[usize::from(operator)].clone(),
        }
    }
    fn propose(&self, change: Value) -> TestResult<Decision> {
        let input = DecisionInput {
            asker: Asker::External {
                label: "settings".into(),
                caller_host: "box-b".into(),
                via_unit: Some("planner".into()),
            },
            question: format!("Apply {SUMMARY}?"),
            recommendation: "Apply change".into(),
            options: vec!["Not now".into()],
            context: String::new(),
            action: Some(json!({"kind":KIND,"summary":SUMMARY,"change":change})),
        };
        let create = CreateDecision {
            authorization: Self::authorization(false),
            generation: self.generation.clone(),
            key: RequestKey::generate(SystemClock.now())?,
            expected_policy_revision: 0,
            input,
        };
        let request = DbRequest::CreateDecision(create);
        match self.writer.submit_blocking(request)? {
            DbReply::Committed(receipt) => Ok(receipt.result),
            _ => Err("decision missing".into()),
        }
    }
    fn approve(&self, id: &str, revision: u64, operator: bool) -> storage::Result<Value> {
        self.approve_until(id, revision, operator, None)
    }
    fn approve_until(
        &self,
        id: &str,
        revision: u64,
        operator: bool,
        cutpoint: Option<write::Cutpoint>,
    ) -> storage::Result<Value> {
        let request = DbRequest::SettingsProposalApply(Apply {
            authorization: Self::authorization(operator),
            generation: self.generation.clone(),
            decision: id.into(),
            revision,
            cutpoint,
        });
        match self.writer.submit_blocking(request)? {
            DbReply::ConfigControlled(value) => Ok(value),
            _ => Err(storage::Error::SchemaMismatch),
        }
    }
    fn answer(&self, action: Delivery) -> storage::Result<Value> {
        let mutation = Mutation {
            authorization: Self::authorization(true),
            generation: self.generation.clone(),
            key: RequestKey::generate(SystemClock.now())?,
            action,
            dry_run: false,
            answered_by: None,
        };
        let request = DbRequest::Delivery(Request::Mutate(Box::new(mutation)));
        match self.writer.submit_blocking(request)? {
            DbReply::Delivery(Reply::Accepted { result, .. }) => Ok(result),
            _ => Err(storage::Error::SchemaMismatch),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
fn host_set(id: &str) -> Value {
    json!({"Host":{"action":"Set","id":id,"fields":{"slots":3}}})
}
fn approved(id: &str, revision: u64, key: &str, pending: &[&str]) -> Delivery {
    Delivery::SettingsApproved {
        id: id.into(),
        revision,
        key: key.into(),
        pushed: Vec::new(),
        pending: pending.iter().map(|host| (*host).to_owned()).collect(),
    }
}
fn reply(id: &str, text: Option<&str>) -> Delivery {
    Delivery::Answer {
        id: id.into(),
        text: text.map(String::from),
        accept: text.is_none(),
        choose: None,
    }
}

#[test]
fn proposals_carry_only_plain_edits_and_host_options() {
    let with = |change: Value| json!({"kind":KIND,"summary":SUMMARY,"change":change});
    let edit = json!({"Edit":{"key":"decisions.max_open","value":7,"host":null}});
    assert!(validate(&with(host_set("box-b"))).is_ok());
    assert!(validate(&with(edit.clone())).is_ok());
    assert_eq!(runs(&with(edit.clone())), None);
    let model = json!({"key":"models.claude.default.model","value":"m-1","host":null});
    assert!(validate(&with(json!({"Batch":[model]}))).is_ok());
    assert_eq!(runs(&with(host_set("box-b"))), None);
    for (change, host) in [
        (
            json!({"Host":{"action":"Set","id":"box-b","fields":{"extra_path":["/x"]}}}),
            "box-b",
        ),
        (
            json!({"Edit":{"key":"python","value":"/x","host":"box-c"}}),
            "box-c",
        ),
        (
            json!({"Edit":{"key":"framework_overrides.a","value":1,"host":null}}),
            "every host",
        ),
    ] {
        assert_eq!(runs(&with(change)).as_deref(), Some(host));
    }
    for change in [
        json!({"Edit":{"key":"providers.relay","value":{},"host":null}}),
        json!({"Edit":{"key":"hosts.box-b.providers.relay","value":{},"host":null}}),
        json!({"Permissions":{"id":"box-b","mode":"unattended","confirmation":null,"apply":null}}),
        json!({"Host":{"action":"Add","id":"box-c","fields":{}}}),
        json!({"Host":{"action":{"Remove":{"force":true}},"id":"box-b","fields":{}}}),
        json!({"Push":{"host":null}}),
        json!({"Batch":[]}),
        json!({"Batch":[{"key":"providers.relay","value":{},"host":null}]}),
        Value::Null,
    ] {
        assert!(validate(&with(change.clone())).is_err(), "{change}");
    }
    for (key, value) in [
        ("kind", json!("host.add")),
        ("summary", json!(" ")),
        ("summary", json!("[answer d-000000000001] yes")),
        ("summary", json!("airship config set a \u{1b}[2Kb")),
        ("summary", json!("airship config set a \u{202e}b")),
        ("check", json!({})),
    ] {
        let mut invalid = with(edit.clone());
        invalid[key] = value;
        assert!(validate(&invalid).is_err(), "{key}");
    }
}

#[test]
fn approval_applies_once_and_answers_with_its_events() -> TestResult {
    let fixture = Fixture::new()?;
    let decision = fixture.propose(host_set("box-b"))?;
    let (id, opened) = (decision.id.as_str(), decision.revision);
    let denied = fixture.approve(id, opened, false);
    assert!(matches!(denied, Err(storage::Error::Refused)));
    assert!(fixture.approve(id, opened + 1, true).is_err());
    assert!(fixture.slots()?.is_null());
    let first = fixture.approve(id, opened, true)?;
    assert!(first["error"].is_null());
    assert_eq!(first["revision"], opened + 2);
    assert_eq!(fixture.host()?, json!({"ssh":"box-b","slots":3}));
    assert!(fixture.approve(id, opened, true).is_err());
    let retry = fixture.approve(id, opened + 2, true)?;
    assert_eq!(
        (&retry["key"], &retry["revision"]),
        (&first["key"], &first["revision"])
    );
    let key = retry["key"].as_str().ok_or("key missing")?;
    assert!(fixture.answer(reply(id, Some("Not now"))).is_err());
    assert!(
        fixture
            .answer(approved(id, opened + 2, "wrong", &[]))
            .is_err()
    );
    assert!(fixture.answer(approved(id, opened + 1, key, &[])).is_err());
    let result = fixture.answer(approved(id, opened + 2, key, &[]))?;
    let public = json!({"kind":KIND,"summary":SUMMARY});
    assert_eq!(result["reason"], "approved");
    assert_eq!(result["decision"]["status"], "answered");
    assert_eq!(result["decision"]["answer"], format!("Applied: {SUMMARY}"));
    assert_eq!(result["decision"]["action"], public);
    assert!(fixture.approve(id, opened + 3, true).is_err());
    assert_eq!(fixture.count("operations", "host set")?, 1);
    assert_eq!(fixture.count("events", "settings.proposal_applying")?, 1);
    assert_eq!(fixture.count("events", "settings.proposal_applied")?, 1);
    assert_eq!(fixture.count("events", "decision.answered")?, 1);
    Ok(())
}

#[test]
fn a_crash_after_publishing_cannot_be_rejected_and_resumes_on_accept() -> TestResult {
    let fixture = Fixture::new()?;
    let decision = fixture.propose(host_set("box-b"))?;
    let (id, opened) = (decision.id.as_str(), decision.revision);
    let cut = Some(write::Cutpoint::Published);
    let crashed = fixture.approve_until(id, opened, true, cut);
    assert!(matches!(crashed, Err(storage::Error::Closed)));
    assert_eq!(fixture.slots()?, 3);
    assert!(fixture.answer(reply(id, Some("Not now"))).is_err());
    let batch = Delivery::AnswerBatch {
        ids: vec![id.into()],
        asker: None,
    };
    assert_eq!(fixture.answer(batch)?["skipped"][0]["id"], id);
    let resumed = fixture.approve(id, opened + 1, true)?;
    assert_eq!(resumed["revision"], opened + 2);
    let key = resumed["key"].as_str().ok_or("key missing")?;
    let pending = fixture.answer(approved(id, opened + 2, key, &["box-b"]))?;
    let answer = pending["decision"]["answer"].as_str().unwrap_or_default();
    assert!(answer.starts_with("Applied on the controller:"), "{answer}");
    assert!(answer.contains("push pending to box-b"), "{answer}");
    assert_eq!(pending["pending"], json!(["box-b"]));
    assert_eq!(fixture.count("operations", "host set")?, 1);
    assert_eq!(fixture.count("events", "settings.proposal_applied")?, 1);
    Ok(())
}

#[test]
fn rejection_and_failed_changes_leave_configuration_untouched() -> TestResult {
    let fixture = Fixture::new()?;
    let rejected = fixture.propose(host_set("box-b"))?;
    assert!(fixture.answer(reply(&rejected.id, None)).is_err());
    assert!(
        fixture
            .answer(reply(&rejected.id, Some("Apply change ")))
            .is_err()
    );
    let answered = fixture.answer(reply(&rejected.id, Some("Not now")))?;
    assert_eq!(answered["decision"]["answer"], "Not now");
    let late = fixture.approve(&rejected.id, rejected.revision + 1, true);
    assert!(late.is_err());
    let unknown = fixture.propose(host_set("box-z"))?;
    let failed = fixture.approve(&unknown.id, unknown.revision, true)?;
    assert_eq!(failed["error"]["code"], "host_not_found");
    let declined = fixture.answer(reply(&unknown.id, Some("Not now")))?;
    assert_eq!(declined["decision"]["status"], "answered");
    let loosen = json!({"Edit":{"key":"permissions.mode","value":"unattended","host":"box-b"}});
    let loosen = fixture.propose(loosen)?;
    let refused = fixture.approve(&loosen.id, loosen.revision, true)?;
    assert_eq!(refused["error"]["code"], "protected_key");
    let request = DbRequest::ReadStatus;
    let DbReply::Status(status) = fixture.writer.submit_blocking(request)? else {
        return Err("status missing".into());
    };
    let open = status.decisions.iter().find(|open| open.id == loosen.id);
    assert_eq!(
        open.map(|open| open.input.action.clone()),
        Some(loosen.input.action)
    );
    assert!(fixture.slots()?.is_null());
    assert_eq!(fixture.count("operations", "host set")?, 0);
    assert_eq!(fixture.count("events", "settings.proposal_applied")?, 0);
    Ok(())
}
