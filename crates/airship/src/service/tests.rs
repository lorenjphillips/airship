pub(super) const HANG_GUARD: Duration = Duration::from_secs(300);

pub(super) async fn with_frozen_time<F: std::future::Future>(work: F) -> io::Result<F::Output> {
    tokio::time::pause();
    let result = without_auto_advance(work).await;
    tokio::time::resume();
    result
}

pub(super) async fn without_auto_advance<F: std::future::Future>(work: F) -> io::Result<F::Output> {
    let guard = async {
        let started = std::time::Instant::now();
        while started.elapsed() < HANG_GUARD {
            tokio::task::yield_now().await;
        }
    };
    let result = race(work, guard).await;
    match result {
        Left(output) => Ok(output),
        Right(()) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "timed out with the service clock paused",
        )),
    }
}

#[test]
fn shutdown_drains_jobs_submitted_by_the_periodic_worker() -> Result<(), Box<dyn std::error::Error>>
{
    use std::sync::atomic::{AtomicBool, Ordering};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let jobs = Arc::new(Jobs::default());
        let finished = Arc::new(AtomicBool::new(false));
        let worker_jobs = jobs.clone();
        let worker_finished = finished.clone();
        let periodic = Jobs::default();
        periodic
            .spawn(async move {
                tokio::task::yield_now().await;
                worker_jobs
                    .spawn(async move {
                        tokio::task::yield_now().await;
                        worker_finished.store(true, Ordering::Release);
                    })
                    .await;
            })
            .await;
        tokio::time::timeout(HANG_GUARD, drain(&mut JoinSet::new(), &jobs, &periodic)).await?;
        assert!(finished.load(Ordering::Acquire));
        Ok::<_, Box<dyn std::error::Error>>(())
    })
}

#[test]
fn failed_report_retains_data_and_error() -> Result<(), Box<dyn std::error::Error>> {
    let mut failure = super::error("framework_checks_failed", "invalid framework");
    failure.details = serde_json::json!({"report":{"verdict":"fail","checks":[]}});
    let reply = super::DispatchReply::from_result(Err(failure))
        .map_err(|failure| std::io::Error::other(failure.message))?;
    assert_eq!(reply.data["verdict"], "fail");
    assert_eq!(reply.failure.ok_or("missing error")?.kind.code(), 14);
    assert!(reply.receipt.is_none());
    Ok(())
}

use super::*;

#[test]
fn unverified_public_identity_has_no_mutation_or_inspection_rights()
-> Result<(), Box<dyn std::error::Error>> {
    let caller = identity::verify_local(
        PeerCredentials {
            uid: 42,
            gid: 42,
            pid: None,
        },
        &NativeProcessInspector,
        &scope("host-test", 42, &[]),
    )?;
    let public =
        public_whoami(&caller, "host-test").map_err(|error| io::Error::other(error.message))?;
    assert_eq!(public["caller"]["kind"], "external");
    assert_eq!(public["caller"]["verified"], false);
    assert!(
        public["may"]
            .as_object()
            .is_some_and(|rights| rights.values().all(|right| right == false))
    );
    assert_eq!(
        external(&caller).err().map(|error| error.code),
        Some("caller_unverified".into())
    );
    assert!(Authorization::for_caller(&caller, false, None).is_err());
    Ok(())
}

#[test]
fn wire_validation_normalizes_defaults_and_refuses_authority_options()
-> Result<(), Box<dyn std::error::Error>> {
    let mut invocation = Invocation {
        command: CommandId::OperationLs,
        arguments: Default::default(),
        options: Default::default(),
    };
    let normalized = crate::cli::validate_invocation(&invocation)
        .map_err(|error| io::Error::other(error.message))?;
    assert_eq!(normalized.arguments.get("state"), Some(&json!("unknown")));
    invocation
        .options
        .insert("caller".into(), json!({"kind":"external"}));
    assert!(crate::cli::validate_invocation(&invocation).is_err());
    Ok(())
}

#[test]
fn unrecognized_operation_results_are_listed() -> Result<(), Box<dyn std::error::Error>> {
    let operation = Operation {
        id: "op-deploy".into(),
        principal_key: "external:fixture".into(),
        phase: "failed".into(),
        outcome: "unknown".into(),
        revision: 1,
        result: Some(r#"{"ok":false,"error":{"code":"bad_args"}}"#.into()),
        created_at: 1,
        updated_at: 2,
        policy_revision: 0,
    };
    let public = public_operation(operation).map_err(|failure| failure.message)?;
    assert_eq!(public["id"], "op-deploy");
    assert_eq!(public["error"]["code"], "bad_args");
    Ok(())
}
