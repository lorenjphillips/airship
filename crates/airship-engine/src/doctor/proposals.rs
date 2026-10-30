use crate::{
    operations::{Authorization, InspectionScope, RequestKey, hash, random_hex},
    storage::{self, db, unsigned},
};
use airship_protocol::public::ErrorRecord;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::time::Instant;

pub fn validate(action: &Value) -> storage::Result<()> {
    if action["kind"] != "host.add"
        || !action["host_id"]
            .as_str()
            .is_some_and(crate::config::valid_id)
        || !action["ssh"].as_str().is_some_and(super::ssh::valid_alias)
        || serde_json::from_value::<super::Report>(action["check"].clone()).is_err()
        || action.as_object().is_none_or(|fields| {
            fields.keys().any(|key| {
                !["kind", "host_id", "ssh", "check", "error", "deployment"].contains(&key.as_str())
            })
        })
    {
        return Err(storage::Error::InvalidRequest("machine proposal action"));
    }
    Ok(())
}

pub struct Failure {
    pub authorization: Authorization,
    pub generation: String,
    pub key: RequestKey,
    pub decision: String,
    pub revision: u64,
    pub failure: ErrorRecord,
    pub check: Option<Value>,
}

impl Failure {
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        let bytes =
            serde_json::to_vec(&(&self.failure, &self.check))?.len() + self.decision.len() + 4096;
        if bytes > 1024 * 1024 {
            return Err(storage::Error::StoreBusy);
        }
        Ok(bytes)
    }
}

pub(crate) fn record_failure(
    connection: &mut Connection,
    request: Failure,
    now: u64,
) -> storage::Result<Value> {
    if !matches!(request.authorization.inspect, InspectionScope::Operator) {
        return Err(storage::Error::Refused);
    }
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (generation, policy, floor): (String, u64, u64) = tx.query_row(
        "SELECT generation,policy_revision,clock_floor FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?, unsigned(row, 2)?)),
    )?;
    let now = now.max(floor);
    if generation != request.generation {
        return Err(storage::Error::IdempotencyConflict("generation"));
    }
    if policy != request.authorization.policy_revision {
        return Err(storage::Error::RevisionChanged);
    }
    let payload = serde_json::to_vec(&(
        &request.decision,
        request.revision,
        &request.failure,
        &request.check,
    ))?;
    let digest = hash(&payload);
    let previous: Option<(String,String,String)> = tx.query_row("SELECT principal_key,payload_hash,result FROM operations WHERE generation=?1 AND request_key=?2", params![generation,request.key.random], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
    if let Some((principal, saved_digest, result)) = previous {
        if principal != request.authorization.principal_key || saved_digest != digest {
            return Err(storage::Error::IdempotencyConflict("payload_or_principal"));
        }
        return Ok(serde_json::from_str(&result)?);
    }
    request.key.validate(now)?;
    let count: u64 = tx.query_row(
        "SELECT count(*) FROM operations WHERE generation=?1",
        [&generation],
        |row| unsigned(row, 0),
    )?;
    if count >= 180000 {
        return Err(storage::Error::StoreBusy);
    }
    let decision = storage::read_decisions(&tx, Instant::now(), 8 * 1024 * 1024)?
        .into_iter()
        .find(|row| row.id == request.decision)
        .ok_or(storage::Error::NotFound)?;
    if decision.status != "open" || decision.revision != request.revision {
        return Err(storage::Error::RevisionChanged);
    }
    let mut action = decision
        .input
        .action
        .clone()
        .ok_or(storage::Error::InvalidRequest("machine proposal action"))?;
    validate(&action)?;
    if let Some(check) = request.check {
        action["check"] = check;
    }
    action["error"] = serde_json::to_value(request.failure)?;
    validate(&action)?;
    tx.execute(
        "UPDATE decision_actions SET content=?2 WHERE decision=?1",
        params![decision.id, action.to_string()],
    )?;
    tx.execute("UPDATE decisions SET revision=revision+1,updated_at=?2 WHERE id=?1 AND revision=?3 AND status='open'", params![decision.id,db(now)?,db(request.revision)?])?;
    let mut updated = decision;
    updated.input.action = Some(action.clone());
    updated.revision += 1;
    updated.updated_at = now;
    let result = json!({"decision":crate::delivery::store::decision_public(&updated, now, None),"delivery":"none","reason":"failed","host_id":action["host_id"],"check":action["check"]});
    let operation = format!("op-{}", random_hex(16)?);
    tx.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) VALUES(?1,?2,?3,?4,?5,?6,?7,'host approve','succeeded','confirmed',1,?8,?9,?9,?10)", params![generation,operation,request.key.random,db(request.key.issued_at)?,request.authorization.principal_key,digest,payload,result.to_string(),db(now)?,db(policy)?])?;
    tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'host.proposal_failed',?2,?3,'public',?4,?5)", params![operation,updated.id,db(updated.revision)?,json!({"host_id":action["host_id"],"error":action["error"]}).to_string(),db(now)?])?;
    tx.execute(
        "UPDATE meta SET clock_floor=max(clock_floor,?1) WHERE singleton=1",
        [db(now)?],
    )?;
    tx.commit()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposal_actions_require_an_exact_kind_valid_inventory_identity_and_report() {
        let valid = json!({"kind":"host.add","host_id":"box-b","ssh":"box-b","check":{"verdict":"warn","checks":[]}});
        assert!(validate(&valid).is_ok());
        for (key, value) in [
            ("kind", json!("other")),
            ("host_id", json!("all")),
            ("ssh", json!("-option")),
            ("check", json!({"verdict":"ok"})),
        ] {
            let mut invalid = valid.clone();
            invalid[key] = value;
            assert!(validate(&invalid).is_err());
        }
    }
}

pub struct Prepare {
    pub authorization: Authorization,
    pub generation: String,
    pub decision: String,
    pub revision: u64,
}

impl Prepare {
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        if self.decision.len() > 128 {
            return Err(storage::Error::FieldTooLong("decision"));
        }
        Ok(4096 + self.decision.len())
    }
}

pub(crate) fn prepare(
    connection: &mut Connection,
    paths: &crate::paths::Paths,
    owner: &crate::paths::OwnerLock,
    request: Prepare,
    now: u64,
) -> storage::Result<Value> {
    use crate::config::{
        document::Document,
        write::{self, Action, HostAction},
    };
    owner.validate()?;
    if !matches!(request.authorization.inspect, InspectionScope::Operator) {
        return Err(storage::Error::Refused);
    }
    let (generation, policy): (String, u64) = connection.query_row(
        "SELECT generation,policy_revision FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?)),
    )?;
    if generation != request.generation || policy != request.authorization.policy_revision {
        return Err(storage::Error::RevisionChanged);
    }
    let decision = storage::read_decisions(connection, Instant::now(), 8 * 1024 * 1024)?
        .into_iter()
        .find(|decision| decision.id == request.decision)
        .ok_or(storage::Error::NotFound)?;
    if decision.status != "open" || decision.revision != request.revision {
        return Err(storage::Error::RevisionChanged);
    }
    let mut action = decision
        .input
        .action
        .clone()
        .ok_or(storage::Error::InvalidRequest("machine proposal action"))?;
    validate(&action)?;
    let id = action["host_id"].as_str().ok_or(storage::Error::Refused)?;
    let alias = action["ssh"].as_str().ok_or(storage::Error::Refused)?;
    let inventory_action = Action::Host {
        action: HostAction::Add,
        id: id.into(),
        fields: serde_json::Map::from_iter([("ssh".into(), json!(alias))]),
    };
    let inventory_key =
        hash(format!("host-approval:{}:{id}:{alias}", decision.id).as_bytes())[..32].to_owned();
    let inventory_digest = hash(serde_json::to_string(&inventory_action)?.as_bytes());
    let saved: Option<(String,String)> = connection.query_row("SELECT payload_hash,kind FROM operations WHERE generation=?1 AND request_key=?2 AND result IS NOT NULL AND phase='succeeded' AND kind='host add'",params![generation,inventory_key],|row|Ok((row.get(0)?,row.get(1)?))).optional()?;
    let document = Document::load(paths.home())
        .map_err(|_| storage::Error::InvalidRequest("host inventory"))?;
    if document.raw["hosts"].get(id).is_some() {
        let latest:Option<String>=connection.query_row("SELECT request_key FROM operations WHERE generation=?1 AND kind IN ('host add','host rm') AND phase='succeeded' AND json_extract(CAST(payload AS TEXT),'$.Host.id')=?2 ORDER BY rowid DESC LIMIT 1",params![generation,id],|row|row.get(0)).optional()?;
        if latest.as_deref() != Some(inventory_key.as_str()) {
            return Err(storage::Error::Refused);
        }
        if saved
            .as_ref()
            .is_none_or(|(digest, kind)| kind != "host add" || *digest != inventory_digest)
            || document.raw["hosts"][id]["ssh"] != alias
            || document.raw["hosts"][id]["permissions"]["mode"]
                .as_str()
                .unwrap_or("ask")
                != "ask"
        {
            return Err(storage::Error::Refused);
        }
    } else {
        let mut authorization = request.authorization.clone();
        authorization.inspect = InspectionScope::External;
        match write::apply(
            connection,
            paths,
            owner,
            write::Request {
                authorization,
                generation: generation.clone(),
                key: RequestKey {
                    random: inventory_key.clone(),
                    issued_at: now,
                },
                action: inventory_action,
                dry_run: false,
                #[cfg(test)]
                cutpoint: None,
            },
            now,
        )? {
            Ok(_) => {}
            Err(failure) if failure.code == "partial" && failure.details["id"] == id => {}
            Err(failure) => return Ok(json!({"error":failure})),
        }
    }
    action["deployment"] = json!({"inventory_key":inventory_key});
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed=tx.execute("UPDATE decisions SET revision=revision+1,updated_at=?2 WHERE id=?1 AND revision=?3 AND status='open'",params![decision.id,db(now)?,db(decision.revision)?])?;
    if changed != 1 {
        return Err(storage::Error::RevisionChanged);
    }
    tx.execute(
        "UPDATE decision_actions SET content=?2 WHERE decision=?1",
        params![decision.id, action.to_string()],
    )?;
    tx.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'host.proposal_deploying',?2,?3,'operator','{}',?4)",params![random_hex(16)?,decision.id,db(decision.revision+1)?,db(now)?])?;
    tx.commit()?;
    Ok(json!({"revision":decision.revision+1,"inventory_key":inventory_key}))
}

#[cfg(test)]
mod completion_tests {
    use super::*;
    use crate::{
        decisions::{Asker, CreateDecision, DecisionInput, DecisionLimits},
        delivery::{Action, Mutation, Reply, Request},
        paths::Paths,
        storage::{Clock, DbReply, DbRequest, SystemClock, Writer},
    };
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, MetadataExt},
        path::PathBuf,
        sync::Arc,
    };

    type TestResult = Result<(), Box<dyn std::error::Error>>;
    struct Fixture {
        root: PathBuf,
        paths: Paths,
    }
    impl Fixture {
        fn new(existing: bool) -> Result<Self, Box<dyn std::error::Error>> {
            let root = std::env::temp_dir().join(format!("airship-approval-{}", random_hex(12)?));
            fs::DirBuilder::new().mode(0o700).create(&root)?;
            let paths = Paths::resolve(&root.join("home"), fs::metadata(&root)?.uid())?;
            let mut config = json!({"self":"box-a","hosts":{"box-a":{}}});
            if existing {
                config["hosts"]["box-b"] = json!({"ssh":"box-b"});
            }
            fs::write(paths.home().join("config.json"), config.to_string())?;
            Ok(Self { root, paths })
        }
        fn writer(&self) -> storage::Result<Writer> {
            Writer::open(
                self.paths.clone(),
                "box-a".into(),
                Arc::new(SystemClock),
                DecisionLimits::default(),
            )
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
    fn authorization(operator: bool) -> Authorization {
        Authorization {
            principal_key: "external:box-a:fixture".into(),
            asker_key: "label:fixture".into(),
            policy_revision: 0,
            inspect: if operator {
                InspectionScope::Operator
            } else {
                InspectionScope::External
            },
        }
    }
    fn create(
        writer: &Writer,
    ) -> Result<(String, crate::decisions::Decision), Box<dyn std::error::Error>> {
        let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
            return Err("status missing".into());
        };
        let DbReply::Committed(receipt)=writer.submit_blocking(DbRequest::CreateDecision(CreateDecision {
            authorization:authorization(false),generation:status.cursor.generation.clone(),key:RequestKey::generate(SystemClock.now())?,expected_policy_revision:0,
            input:DecisionInput {asker:Asker::External {label:"fixture".into(),caller_host:"box-a".into(),via_unit:None},question:"Add machine?".into(),recommendation:"Add machine".into(),options:vec!["Not now".into()],context:String::new(),action:Some(json!({"kind":"host.add","host_id":"box-b","ssh":"box-b","check":{"verdict":"warn","checks":[]},"error":{"code":"unreachable"}}))},
        }))? else {return Err("decision missing".into());};
        Ok((status.cursor.generation, receipt.result))
    }

    #[test]
    fn approval_refuses_an_unrelated_matching_inventory_entry() -> TestResult {
        let fixture = Fixture::new(true)?;
        let writer = fixture.writer()?;
        let (generation, decision) = create(&writer)?;
        assert!(
            writer
                .submit_blocking(DbRequest::HostProposalPrepare(Prepare {
                    authorization: authorization(true),
                    generation,
                    decision: decision.id,
                    revision: decision.revision
                }))
                .is_err()
        );
        drop(writer);
        Ok(())
    }

    #[test]
    fn approval_retry_refuses_a_removed_and_recreated_inventory_entry() -> TestResult {
        use crate::config::write::{self, Action, HostAction};
        let fixture = Fixture::new(false)?;
        let writer = fixture.writer()?;
        let (generation, decision) = create(&writer)?;
        let DbReply::ConfigControlled(prepared) =
            writer.submit_blocking(DbRequest::HostProposalPrepare(Prepare {
                authorization: authorization(true),
                generation: generation.clone(),
                decision: decision.id.clone(),
                revision: decision.revision,
            }))?
        else {
            return Err("prepare missing".into());
        };
        for action in [HostAction::Remove { force: true }, HostAction::Add] {
            let fields = if matches!(action, HostAction::Add) {
                serde_json::Map::from_iter([("ssh".into(), json!("box-b"))])
            } else {
                Default::default()
            };
            let DbReply::ConfigWritten(result) =
                writer.submit_blocking(DbRequest::ConfigWrite(write::Request {
                    authorization: authorization(false),
                    generation: generation.clone(),
                    key: RequestKey::generate(SystemClock.now())?,
                    action: Action::Host {
                        action,
                        id: "box-b".into(),
                        fields,
                    },
                    dry_run: false,
                    cutpoint: None,
                }))?
            else {
                return Err("inventory write missing".into());
            };
            if let Err(failure) = result {
                assert_eq!(failure.code, "partial");
                assert_eq!(failure.details["id"], "box-b");
            }
        }
        assert!(
            writer
                .submit_blocking(DbRequest::HostProposalPrepare(Prepare {
                    authorization: authorization(true),
                    generation,
                    decision: decision.id,
                    revision: prepared["revision"].as_u64().ok_or("revision missing")?
                }))
                .is_err()
        );
        drop(writer);
        Ok(())
    }

    #[test]
    fn approval_retry_and_answer_are_bound_to_inventory_and_decision_revision() -> TestResult {
        let fixture = Fixture::new(false)?;
        let writer = fixture.writer()?;
        let (generation, decision) = create(&writer)?;
        let DbReply::ConfigControlled(first) =
            writer.submit_blocking(DbRequest::HostProposalPrepare(Prepare {
                authorization: authorization(true),
                generation: generation.clone(),
                decision: decision.id.clone(),
                revision: decision.revision,
            }))?
        else {
            return Err("prepare missing".into());
        };
        assert!(first["error"].is_null());
        let DbReply::ConfigControlled(pending) = writer.submit_blocking(
            DbRequest::ConfigControl(crate::config::control::Request::PendingPush),
        )?
        else {
            return Err("pending publication missing".into());
        };
        assert!(
            pending
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["host"] == "box-b"))
        );
        let mut second_operator = authorization(true);
        second_operator.principal_key = "external:box-a:other-fixture".into();
        let DbReply::ConfigControlled(retry) =
            writer.submit_blocking(DbRequest::HostProposalPrepare(Prepare {
                authorization: second_operator,
                generation: generation.clone(),
                decision: decision.id.clone(),
                revision: first["revision"].as_u64().ok_or("revision missing")?,
            }))?
        else {
            return Err("retry missing".into());
        };
        assert_eq!(first["inventory_key"], retry["inventory_key"]);
        let revision = retry["revision"].as_u64().ok_or("revision missing")?;
        let make = |key: String, revision: u64| -> storage::Result<Mutation> {
            Ok(Mutation {
                authorization: authorization(true),
                generation: generation.clone(),
                key: RequestKey::generate(SystemClock.now())?,
                action: Action::HostApproved {
                    id: decision.id.clone(),
                    revision,
                    inventory_key: key,
                    check: json!({"verdict":"warn","checks":[]}),
                },
                dry_run: false,
                answered_by: None,
            })
        };
        assert!(
            writer
                .submit_blocking(DbRequest::Delivery(Request::Mutate(Box::new(make(
                    "wrong".into(),
                    revision
                )?))))
                .is_err()
        );
        let binding = retry["inventory_key"]
            .as_str()
            .ok_or("binding missing")?
            .to_owned();
        assert!(
            writer
                .submit_blocking(DbRequest::Delivery(Request::Mutate(Box::new(make(
                    binding.clone(),
                    revision - 1
                )?))))
                .is_err()
        );
        let DbReply::Delivery(Reply::Accepted { result, .. }) = writer.submit_blocking(
            DbRequest::Delivery(Request::Mutate(Box::new(make(binding, revision)?))),
        )?
        else {
            return Err("answer missing".into());
        };
        assert_eq!(result["reason"], "approved");
        assert_eq!(result["delivery"], "poll");
        assert!(result["decision"]["action"].get("error").is_none());
        drop(writer);
        let writer = fixture.writer()?;
        let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
            return Err("status missing".into());
        };
        let saved = status
            .decisions
            .iter()
            .find(|saved| saved.id == decision.id)
            .ok_or("saved decision missing")?;
        assert_eq!(saved.status, "answered");
        assert!(
            saved
                .answer
                .as_deref()
                .is_some_and(|answer| answer.contains("Health report"))
        );
        drop(writer);
        Ok(())
    }
}
