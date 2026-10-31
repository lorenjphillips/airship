use super::*;
use airship_engine::{
    decisions::DecisionLimits,
    identity::{ManagedRoot, Restrictions},
    operations::{Authorization, RequestKey},
    paths::Paths,
    storage::{Clock, DbReply, DbRequest, LaunchRoot, SystemClock, Writer},
    units::{Begin, Launcher, Reply, Request, Snapshot, Spec, Unit},
};
use std::sync::RwLock;

fn request(writer: &Writer, request: Request) -> io::Result<Reply> {
    match writer
        .submit_blocking(DbRequest::Units(request))
        .map_err(error)?
    {
        DbReply::Units(reply) => Ok(reply),
        _ => Err(error("unexpected close fixture reply")),
    }
}
fn snapshot(writer: &Writer) -> io::Result<Snapshot> {
    match request(writer, Request::Read)? {
        Reply::Snapshot(snapshot) => Ok(snapshot),
        _ => Err(error("missing close fixture snapshot")),
    }
}
fn current(writer: &Writer, name: &str) -> io::Result<Unit> {
    snapshot(writer)?
        .units
        .into_iter()
        .find(|unit| unit.name == name)
        .ok_or_else(|| error("missing close fixture unit"))
}
fn begin(writer: &Writer, name: &str, command: &str, spec: Option<Spec>) -> io::Result<Unit> {
    let generation = match writer
        .submit_blocking(DbRequest::ReadStatus)
        .map_err(error)?
    {
        DbReply::Status(status) => status.cursor.generation,
        _ => return Err(error("missing fixture generation")),
    };
    let process = NativeProcessInspector.inspect(std::process::id())?;
    let caller = airship_engine::identity::verify_local(
        airship_engine::identity::PeerCredentials {
            uid: process.identity.uid,
            gid: process.gid,
            pid: Some(process.identity.pid),
        },
        &NativeProcessInspector,
        &airship_engine::identity::ManagedRoots {
            owner_uid: process.identity.uid,
            origin_host: "fixture",
            roots: &[],
        },
    )
    .map_err(error)?;
    match request(
        writer,
        Request::Begin(Box::new(Begin {
            authorization: Authorization::for_caller(&caller, false, None).map_err(error)?,
            generation,
            key: RequestKey::generate(SystemClock.now()).map_err(error)?,
            command: command.into(),
            payload: json!({"name":name,"command":command}),
            name: name.into(),
            spec: spec.map(Box::new),
            launch_id: airship_engine::units::new_launch_id().map_err(error)?,
            slots: 1,
            heavy_slots: 1,
            dry_run: false,
        })),
    )? {
        Reply::Accepted { unit, .. } => Ok(*unit),
        _ => Err(error("missing fixture admission")),
    }
}
pub(super) fn run(server: &ManagedServer, root: &std::path::Path) -> io::Result<()> {
    let uid = NativeProcessInspector
        .inspect(std::process::id())?
        .identity
        .uid;
    let home = root.join("close-home");
    let paths = Paths::resolve(&home, uid).map_err(error)?;
    let writer = Arc::new(
        Writer::open(
            paths.clone(),
            "fixture".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )
        .map_err(error)?,
    );
    let launcher = Launcher {
        writer: writer.clone(),
        paths,
        server: server.clone(),
        roots: Arc::new(RwLock::new(Vec::new())),
    };
    for (index, command) in ["stop", "close", "restart"].into_iter().enumerate() {
        let name = format!("close-retry-{index}");
        let spec: Spec = serde_json::from_value(json!({
            "role":"agent", "runtime":"fixture", "cwd":root, "tier":null, "weight":null,
            "model":null,"effort":null,"permissions":"ask","framework":"none","parent":null,
            "tags":{},"capabilities":[],"oneshot":false,
            "launch":{"unit":name,"cwd":root,"unit_dir":home.join("units").join(&name),"mode":"tui",
                "model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,
                "session_id":"session-fixture","resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}
        }))?;
        let unit = begin(&writer, &name, "start", Some(spec))?;
        server
            .new_session(&name, &unit.launch_id, &["/bin/sleep".into(), "8".into()])
            .map_err(error)?;
        let pane = server
            .read()
            .panes()
            .map_err(error)?
            .into_iter()
            .find(|pane| pane.session == name)
            .ok_or_else(|| error("missing close pane"))?;
        let process = NativeProcessInspector.inspect(pane.pid)?;
        server
            .own(&pane.id, &name, &unit.launch_id, process.identity.clone())
            .map_err(error)?;
        request(
            &writer,
            Request::Receipt {
                launch: unit.launch_id.clone(),
                pane: pane.id.clone(),
                root: LaunchRoot::from_managed(
                    &ManagedRoot {
                        process: process.identity.clone(),
                        unit_id: unit.id.clone(),
                        launch_id: unit.launch_id.clone(),
                        restrictions: Restrictions::default(),
                        known_descendants: Vec::new(),
                    },
                    process.gid,
                    SystemClock.now(),
                ),
            },
        )?;
        if matches!(command, "close" | "restart") {
            server
                .confirm_stopped_tree(&process.identity)
                .map_err(error)?;
            wait(|| {
                Ok(server
                    .read()
                    .panes()
                    .map_err(error)?
                    .iter()
                    .any(|row| row.session == name && row.dead)
                    .then_some(()))
            })?;
        }
        let admitted = begin(&writer, &name, command, None)?;
        request(
            &writer,
            Request::Transition {
                unit: unit.id.clone(),
                operation: admitted.operation_id,
                phase: "launch_unknown".into(),
                diagnostic: Some(
                    "Stop evidence is incomplete; the reservation remains held. storage IO failure"
                        .into(),
                ),
            },
        )?;
        let retried = begin(&writer, &name, command, None)?;
        if command == "close" {
            launcher.close(&retried).map_err(error)?;
        } else {
            launcher.stop(&retried).map_err(error)?;
            require(
                current(&writer, &name)?.phase == "stopped",
                "retry did not stop existing unknown row",
            )?;
            if command == "restart" {
                let launch = snapshot(&writer)?
                    .jobs
                    .into_iter()
                    .find(|job| job.operation == retried.operation_id)
                    .ok_or_else(|| error("restart job missing"))?
                    .launch;
                request(
                    &writer,
                    Request::Replace {
                        unit: unit.id.clone(),
                        operation: retried.operation_id.clone(),
                        launch: launch.clone(),
                        permissions: "ask".into(),
                    },
                )?;
                server
                    .respawn_stopped(
                        &pane.id,
                        &name,
                        &unit.launch_id,
                        &launch,
                        &["/bin/sleep".into(), "8".into()],
                        |_| Ok(()),
                    )
                    .map_err(error)?;
                let spawned = NativeProcessInspector.inspect(
                    server
                        .read()
                        .panes()
                        .map_err(error)?
                        .into_iter()
                        .find(|row| row.session == name)
                        .ok_or_else(|| error("restart pane missing"))?
                        .pid,
                )?;
                server
                    .own(&pane.id, &name, &launch, spawned.identity.clone())
                    .map_err(error)?;
                request(
                    &writer,
                    Request::Receipt {
                        launch: launch.clone(),
                        pane: pane.id.clone(),
                        root: LaunchRoot::from_managed(
                            &ManagedRoot {
                                process: spawned.identity,
                                unit_id: unit.id.clone(),
                                launch_id: launch,
                                restrictions: Restrictions::default(),
                                known_descendants: Vec::new(),
                            },
                            spawned.gid,
                            SystemClock.now(),
                        ),
                    },
                )?;
                request(
                    &writer,
                    Request::Complete {
                        unit: unit.id.clone(),
                        operation: retried.operation_id.clone(),
                        command: "restart".into(),
                        result: json!({"resumed":true}),
                    },
                )?;
            }
            launcher.close(&current(&writer, &name)?).map_err(error)?;
        }
        require(
            current(&writer, &name)?.phase == "closed",
            "retry failed to close unit",
        )?;
        require(
            !server
                .read()
                .sessions()
                .map_err(error)?
                .iter()
                .any(|session| session.name == name),
            "retry retained terminal",
        )?;
        server
            .confirm_stopped_tree(&process.identity)
            .map_err(error)?;
        require(
            matches!(
                request(&writer, Request::Capacity)?,
                Reply::Capacity {
                    used: 0,
                    reserved: 0,
                    ..
                }
            ),
            "closed retry retained capacity",
        )?;
    }
    for command in ["stop", "close"] {
        let name = format!("unattempted-{command}");
        let mut spec = snapshot(&writer)?
            .units
            .into_iter()
            .next()
            .ok_or_else(|| error("missing retained fixture spec"))?
            .spec;
        spec.launch.unit = name.clone();
        let abandoned = begin(&writer, &name, "start", Some(spec))?;
        request(
            &writer,
            Request::Transition {
                unit: abandoned.id.clone(),
                operation: abandoned.operation_id,
                phase: "launch_unknown".into(),
                diagnostic: Some(
                    "Stop evidence is incomplete; the reservation remains held. RevisionChanged"
                        .into(),
                ),
            },
        )?;
        let mut retried = begin(&writer, &name, command, None)?;
        if command == "stop" {
            launcher.stop(&retried).map_err(error)?;
            require(
                current(&writer, &name)?.phase == "stopped",
                "abandoned launch did not stop",
            )?;
            require(
                snapshot(&writer)?
                    .history
                    .iter()
                    .any(|row| row.unit_id == retried.id),
                "abandoned stop lacks history",
            )?;
            request(
                &writer,
                Request::Complete {
                    unit: retried.id,
                    operation: retried.operation_id,
                    command: "stop".into(),
                    result: json!({"stopped":true}),
                },
            )?;
            retried = begin(&writer, &name, "close", None)?;
        }
        launcher
            .close(&retried)
            .map_err(|cause| error(format!("close abandoned launch: {cause}")))?;
        require(
            current(&writer, &name)?.phase == "closed",
            "abandoned launch did not close",
        )?;
        require(
            matches!(
                request(&writer, Request::Capacity)?,
                Reply::Capacity {
                    used: 0,
                    reserved: 0,
                    ..
                }
            ),
            "abandoned launch retained capacity",
        )?;
    }
    println!("unknown lifecycle recovery: 5 passed; 0 failed");
    Ok(())
}
