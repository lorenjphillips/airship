use super::*;
use crate::{
    config::document::Document,
    decisions::DecisionLimits,
    operations::{Authorization, InspectionScope, RequestKey},
    paths::Paths,
    storage::{Clock, DbReply, DbRequest, SystemClock, Writer},
    transport::{
        Enrollment, ServiceIdentity,
        inventory::{Reply, Request},
    },
};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    sync::Arc,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    root: PathBuf,
    paths: Paths,
    payload: Bootstrap,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-enroll-{}",
            crate::operations::random_hex(12)?
        ));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let uid = fs::metadata(&root)?.uid();
        let paths = Paths::resolve(&root.join("worker"), uid)?;
        let controller = ServiceIdentity::generate(
            &Paths::resolve(&root.join("controller"), uid)?,
            "box-a",
            "generation-a",
        )?;
        let document = Document {
            raw: json!({"self":"box-a","hosts":{"box-a":{},"box-b":{"ssh":"box-b"}}}),
            path: root.join("source.json"),
            controller: true,
            warnings: Vec::new(),
        };
        let mut document = document
            .host_document("box-b", SystemClock.now(), "fixture", paths.home())
            .map_err(|e| io::Error::other(e.message))?;
        document["publication"] = json!({"generation":"generation-a","revision":1});
        let payload = Bootstrap {
            schema: "airship/bootstrap/v1".into(),
            home: paths.home().to_string_lossy().into_owned(),
            document,
            controller: Enrollment {
                endpoint: controller.endpoint().clone(),
                certificate: controller.certificate(),
            },
            peers: Vec::new(),
        };
        Ok(Self {
            root,
            paths,
            payload,
        })
    }
    fn writer(&self) -> crate::storage::Result<Writer> {
        Writer::open(
            self.paths.clone(),
            "box-b".into(),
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

#[test]
fn bootstrap_pins_exact_identity_and_retries_only_the_saved_document() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let DbReply::Transport(Reply::Bootstrap {
        enrollment,
        authorization,
    }) = writer.submit_blocking(DbRequest::Transport(Request::Bootstrap(
        fixture.payload.clone(),
    )))?
    else {
        return Err("missing enrollment reply".into());
    };
    assert_eq!(enrollment.endpoint.identity.host, "box-b");
    assert_eq!(enrollment.endpoint.identity.home, fixture.payload.home);
    assert!(authorization.principal_key.starts_with("bootstrap:"));
    assert_eq!(
        fs::metadata(fixture.paths.home().join("identity/service.der"))?
            .permissions()
            .mode()
            & 0o077,
        0
    );
    let DbReply::Transport(Reply::Inventory(peers)) =
        writer.submit_blocking(DbRequest::Transport(Request::List))?
    else {
        return Err("missing inventory reply".into());
    };
    assert_eq!(peers.len(), 1);
    assert_eq!(
        peers[0].enrollment.certificate,
        fixture.payload.controller.certificate
    );
    let mut changed = fixture.payload.clone();
    changed.document["publication"]["revision"] = json!(2);
    assert!(
        writer
            .submit_blocking(DbRequest::Transport(Request::Bootstrap(changed)))
            .is_err()
    );
    drop(writer);
    let writer = fixture.writer()?;
    let DbReply::Transport(Reply::Bootstrap {
        enrollment: retried,
        ..
    }) = writer.submit_blocking(DbRequest::Transport(Request::Bootstrap(
        fixture.payload.clone(),
    )))?
    else {
        return Err("missing retried enrollment".into());
    };
    assert_eq!(retried.certificate, enrollment.certificate);
    assert_eq!(retried.endpoint, enrollment.endpoint);
    drop(writer);
    Ok(())
}

#[test]
fn bootstrap_refuses_an_existing_controller_before_publishing_worker_state() -> TestResult {
    let fixture = Fixture::new()?;
    fs::write(
        fixture.paths.home().join("config.json"),
        b"{\"self\":\"box-b\",\"hosts\":{\"box-b\":{}}}",
    )?;
    let writer = fixture.writer()?;
    assert!(
        writer
            .submit_blocking(DbRequest::Transport(Request::Bootstrap(
                fixture.payload.clone()
            )))
            .is_err()
    );
    assert!(!fixture.paths.home().join("host.json").exists());
    assert!(!fixture.paths.home().join("identity").exists());
    drop(writer);
    Ok(())
}

#[test]
fn deployment_intent_retains_retry_binding_and_failed_external_outcomes() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
        return Err("missing status".into());
    };
    let authorization = Authorization {
        principal_key: "external:box-b:fixture".into(),
        asker_key: "fixture".into(),
        policy_revision: 0,
        inspect: InspectionScope::External,
    };
    let key = RequestKey::generate(SystemClock.now())?;
    let make = |alias: &str| Intent {
        authorization: authorization.clone(),
        generation: status.cursor.generation.clone(),
        key: key.clone(),
        host: "box-c".into(),
        alias: alias.into(),
        artifact: "a".repeat(64),
        bootstrap: fixture.payload.clone(),
        proposal: None,
    };
    let mut denied = make("box-c");
    denied.proposal = Some(("missing-proposal".into(), 1));
    assert!(
        writer
            .submit_blocking(DbRequest::Transport(Request::DeployIntent(Box::new(
                denied
            ))))
            .is_err()
    );
    let DbReply::Status(after) = writer.submit_blocking(DbRequest::ReadStatus)? else {
        return Err("missing status".into());
    };
    assert_eq!(after.cursor, status.cursor);
    let DbReply::Transport(Reply::Deployment(intent)) = writer.submit_blocking(
        DbRequest::Transport(Request::DeployIntent(Box::new(make("box-c")))),
    )?
    else {
        return Err("missing intent".into());
    };
    assert!(
        writer
            .submit_blocking(DbRequest::Transport(Request::DeployIntent(Box::new(make(
                "other"
            )))))
            .is_err()
    );
    let operation = intent["operation"]
        .as_str()
        .ok_or("operation missing")?
        .to_owned();
    writer.submit_blocking(DbRequest::Transport(Request::DeployFinished(Finished {
        authorization: authorization.clone(),
        operation: operation.clone(),
        result: json!({"ok":false,"error":{"code":"unreachable"}}),
        succeeded: false,
    })))?;
    let DbReply::Transport(Reply::Deployment(retry)) = writer.submit_blocking(
        DbRequest::Transport(Request::DeployIntent(Box::new(make("box-c")))),
    )?
    else {
        return Err("missing retry".into());
    };
    assert_eq!(retry["operation"], operation);
    assert_eq!(retry["result"]["ok"], false);
    let mut operator = authorization;
    operator.inspect = InspectionScope::Operator;
    let DbReply::Operation(operation) = writer.submit_blocking(DbRequest::LookupOperation {
        authorization: operator,
        operation_id: operation,
    })?
    else {
        return Err("missing operation".into());
    };
    assert_eq!(operation.outcome, "unknown");
    drop(writer);
    Ok(())
}
