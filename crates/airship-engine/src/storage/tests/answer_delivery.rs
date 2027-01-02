use super::*;
use crate::{
    config::{proposals, write},
    delivery::{
        Action, Intent, Mutation, Reply, Request,
        store::{evidence, intent_request},
    },
    framework::publish::{Directory, File, Publication},
    observations,
};
use serde_json::{Value, json};

fn busy_unit(fixture: &Fixture) -> Result<Writer> {
    std::fs::write(
        fixture.paths.home().join("config.json"),
        r#"{"self":"host-test","hosts":{"host-test":{}}}"#,
    )?;
    let database = fixture.database()?;
    database.connection.execute_batch(r#"
        INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision)
        SELECT generation,'start','start',1000,'external:fixture','hash',x'7b7d','start','succeeded','confirmed',1,1000,1000,0 FROM meta;
        INSERT INTO units VALUES('unit','fixture','host-test','{"runtime":"fixture","socket":"fixture"}','launch','session','%1','live',NULL,1,1000,NULL,'start');
        INSERT INTO launch_roots VALUES('launch','unit',42,'ticks:7','fixture',1000,1000,'[null,false,false]',1000);
        INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at,root_launch) VALUES('launch','start','unit','released',1000,'launch');
        INSERT INTO runtime_observations VALUES('unit','launch','session','fixture',1,0,'{"complete":false,"observation":{"turn_active":true}}');
    "#)?;
    drop(database);
    fixture.writer()
}

fn ask(writer: &Writer, action: Option<Value>) -> TestResult<Decision> {
    let status = status(writer)?;
    let mut create = request(&status.cursor.generation, status.clock_floor)?;
    create.authorization.principal_key = "unit:unit:launch".into();
    create.authorization.asker_key = "unit:unit".into();
    create.authorization.inspect = InspectionScope::Unit("unit".into());
    create.input.asker = Asker::Unit {
        unit: "unit".into(),
    };
    create.input.action = action;
    Ok(committed(writer, create)?.result)
}

fn delivery(writer: &Writer, request: Request) -> Result<Reply> {
    let DbReply::Delivery(reply) = writer.submit_blocking(DbRequest::Delivery(request))? else {
        return Err(Error::Closed);
    };
    Ok(reply)
}

fn queue(writer: &Writer, action: Action, policy_revision: u64) -> Result<Value> {
    let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
        return Err(Error::Closed);
    };
    let mutation = Mutation {
        authorization: Authorization {
            inspect: InspectionScope::Operator,
            policy_revision,
            ..authorization()
        },
        generation: status.cursor.generation,
        key: RequestKey::generate(status.clock_floor)?,
        action,
        dry_run: false,
        answered_by: None,
    };
    let reply = delivery(writer, Request::Mutate(Box::new(mutation)))?;
    let Reply::Accepted {
        operation, result, ..
    } = reply
    else {
        return Err(Error::Closed);
    };
    delivery(writer, Request::Arm(operation))?;
    Ok(result)
}

fn publish(writer: &Writer, fixture: &Fixture) -> TestResult {
    let manifest = json!({"api":1,"name":"sample","version":"0.1.0","summary":"Synthetic framework","requires_core":">=1.0,<2"});
    let file = File {
        bytes: serde_json::to_vec(&manifest)?,
        executable: false,
    };
    let directory = Directory {
        path: fixture.paths.home().join("frameworks/sample"),
        files: [("framework.json".into(), file)].into(),
    };
    let write = write::Request {
        authorization: authorization(),
        generation: status(writer)?.cursor.generation,
        key: RequestKey::generate(fixture.clock.now())?,
        action: write::Action::Framework(Publication {
            input: json!({"command":"framework new","name":"sample"}),
            command: "framework new".into(),
            directories: vec![directory],
            chain: vec![],
            select: None,
            host: None,
            result: json!({}),
        }),
        dry_run: false,
        cutpoint: None,
    };
    let DbReply::ConfigWritten(result) = writer.submit_blocking(DbRequest::ConfigWrite(write))?
    else {
        return Err("missing publication".into());
    };
    result.map_err(|e| e.message)?;
    Ok(())
}

fn ready(writer: &Writer) -> Result<Intent> {
    let mut intent = intent_request(None, "terminal");
    assert!(matches!(
        delivery(writer, Request::Intent(Box::new(intent.clone())))?,
        Reply::Attempt(None)
    ));
    let commit = observations::Request::Commit {
        projection: Box::new(observations::Projection {
            fence: intent.fence.clone(),
            runtime: intent.runtime.clone(),
            data: json!({"complete":true,"observation":{"turn_active":false}}),
        }),
        events: vec![],
        retain: None,
        reset: false,
    };
    let DbReply::Observations(observations::Reply::Committed { revision, .. }) =
        writer.submit_blocking(DbRequest::Observations(commit))?
    else {
        return Err(Error::Closed);
    };
    intent.fence.revision = revision;
    Ok(intent)
}

fn receive(writer: &Writer, ids: &[String], reserved: Option<&Fixture>) -> TestResult {
    let intent = ready(writer)?;
    let next = || delivery(writer, Request::Intent(Box::new(intent.clone())));
    let Reply::Attempt(Some(attempt)) = next()? else {
        return Err("no answer delivery".into());
    };
    assert_eq!(attempt.decisions, ids);
    let mut text = attempt.text.as_str();
    for id in ids {
        text = text.split_once(id).ok_or(Error::NotFound)?.1;
    }
    if let Some(fixture) = reserved {
        publish(writer, fixture)?;
    }
    let native = evidence(&attempt);
    let receipt = native.native_id.clone();
    for request in [
        Request::PasteIntent(attempt.id.clone()),
        Request::SubmitIntent(attempt.id.clone()),
        Request::Confirm(Box::new(native)),
    ] {
        assert!(matches!(delivery(writer, request)?, Reply::Updated(true)));
    }
    assert!(
        matches!(delivery(writer, Request::Receipt(attempt.id))?, Reply::Receipt(Some(id)) if id == receipt)
    );
    let saved = status(writer)?.decisions;
    for id in ids {
        assert!(saved.iter().any(|d| d.id == *id && d.delivered));
    }
    assert!(matches!(next()?, Reply::Attempt(None)));
    Ok(())
}

#[test]
fn plain_answer_survives_publication() -> TestResult {
    for timing in ["never", "queued", "reserved"] {
        let fixture = Fixture::new()?;
        let writer = busy_unit(&fixture)?;
        let id = ask(&writer, None)?.id;
        let action = Action::Answer {
            id: id.clone(),
            text: Some("Proceed".into()),
            accept: false,
            choose: None,
        };
        assert_eq!(queue(&writer, action.clone(), 0)?["delivery"], "queued");
        let published = timing == "queued";
        if published {
            publish(&writer, &fixture)?;
        }
        assert!(matches!(
            queue(&writer, action, u64::from(published)),
            Err(Error::DeliveryCode("already_answered"))
        ));
        let reserved = (timing == "reserved").then_some(&fixture);
        receive(&writer, &[id], reserved)?;
    }
    Ok(())
}

#[test]
fn publication_fences_approval_and_preserves_accept_all_order() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = busy_unit(&fixture)?;
    let change = json!({
        "kind": proposals::KIND, "summary": "Set slots",
        "change": {"Host":{"action":"Set","id":"host-test","fields":{"slots":3}}}
    });
    let proposal = ask(&writer, Some(change))?;
    let apply = proposals::Apply {
        authorization: Authorization {
            inspect: InspectionScope::Operator,
            ..authorization()
        },
        generation: status(&writer)?.cursor.generation,
        decision: proposal.id.clone(),
        revision: proposal.revision,
        cutpoint: None,
    };
    let DbReply::ConfigControlled(value) =
        writer.submit_blocking(DbRequest::SettingsProposalApply(apply))?
    else {
        return Err("missing applied change".into());
    };
    let approval = Action::SettingsApproved {
        id: proposal.id.clone(),
        revision: serde_json::from_value(value["revision"].clone())?,
        key: serde_json::from_value(value["key"].clone())?,
        pushed: vec![],
        pending: vec![],
    };
    assert_eq!(queue(&writer, approval, 0)?["delivery"], "queued");
    let first = ask(&writer, None)?;
    fixture.clock.set(fixture.clock.now() + 1);
    let second = ask(&writer, None)?;
    let batch = Action::AnswerBatch {
        ids: vec![],
        asker: None,
    };
    let result = queue(&writer, batch, 0)?;
    let ids = [first.id, second.id];
    assert_eq!(result["answered"], json!(ids));
    publish(&writer, &fixture)?;
    receive(&writer, &ids, None)?;
    let Reply::Result(saved) = delivery(&writer, Request::Poll(proposal.id))? else {
        return Err("missing decision".into());
    };
    assert_eq!(saved["status"], "answered");
    assert_eq!(saved["delivered"], false);
    Ok(())
}
