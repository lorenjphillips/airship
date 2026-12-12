use super::*;
use crate::host::process::{NativeProcessInspector, ProcessInspector};
use crate::identity::{ManagedRoot, Restrictions};
use crate::operations::{Authorization, InspectionScope};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
};

#[test]
fn claude_permit_binds_endpoint_and_releases_key_once() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = super::probe_tests::Fixture::new()?;
    let paths = &fixture.paths;
    let mut provider = super::probe_tests::provider();
    provider.wire_api = "anthropic".into();
    provider
        .headers
        .insert("X-Client".into(), "synthetic".into());
    let save = |provider: &Provider| {
        fs::write(
            paths.home().join("config.json"),
            json!({"providers":{"example":provider}}).to_string(),
        )
    };
    save(&provider)?;
    fs::DirBuilder::new().mode(0o700).create(paths.secrets())?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(paths.secrets().join("example.key"))?
        .write_all(b"synthetic-private-key")?;
    let db = Connection::open_in_memory()?;
    for schema in [storage::SCHEMA, crate::units::store::SCHEMA, SCHEMA] {
        db.execute_batch(schema)?;
    }
    db.execute(
        "INSERT INTO meta VALUES(1,2,'local','generation',0,0,0,1000,0)",
        [],
    )?;
    db.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES('generation','start','start',1000,'external:fixture','hash',x'7b7d','start','succeeded','confirmed',1,1000,1000,0)", [])?;
    let spec = json!({"runtime":"claude","role":"agent","cwd":"/fixture","permissions":"ask","framework":"none","tags":{},"capabilities":[],"oneshot":false,"launch":{"unit":"unit","cwd":"/fixture","unit_dir":"/fixture/unit","mode":"tui","permission":"ask","allow":[],"extra_dirs":[],"env":{},"provider":provider}});
    db.execute("INSERT INTO units VALUES('unit','fixture','local',?1,'launch',NULL,NULL,'live',NULL,1,1000,NULL,'start')", [spec.to_string()])?;
    let peer = NativeProcessInspector
        .inspect_metadata(std::process::id())?
        .identity;
    let root = storage::LaunchRoot::from_managed(
        &ManagedRoot {
            process: peer.clone(),
            unit_id: "unit".into(),
            launch_id: "launch".into(),
            restrictions: Restrictions {
                capabilities: None,
                oneshot: false,
                read_only: false,
            },
            known_descendants: Vec::new(),
        },
        0,
        1000,
    );
    db.execute(
        "INSERT INTO launch_roots VALUES('launch','unit',?1,?2,?3,?4,0,'[null,false,false]',1000)",
        params![root.pid, root.native_start, root.boot_id, root.uid],
    )?;
    db.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,root_launch,created_at) VALUES('launch','start','unit','released','launch',1000)", [])?;
    let argv = vec![
        "synthetic-runtime".into(),
        "--model".into(),
        "synthetic-model".into(),
    ];
    let record = |base: &str| Request::RecordLaunch {
        unit: "unit".into(),
        launch: "launch".into(),
        step: None,
        execution: "launch".into(),
        binding: Binding {
            provider: provider.id.clone(),
            argv: argv.clone(),
            env: BTreeMap::from([("ANTHROPIC_BASE_URL".into(), base.into())]),
        },
    };
    db.execute(
        "UPDATE units SET spec=json_set(spec,'$.runtime','antigravity')",
        [],
    )?;
    let failure = apply(&db, paths, record(&provider.base_url), 1000)?
        .err()
        .ok_or("unsupported runtime accepted")?;
    assert_eq!(failure.code, "provider_unsupported");
    assert!(failure.message.contains("supported runtime"));
    db.execute(
        "UPDATE units SET spec=json_set(spec,'$.runtime','claude')",
        [],
    )?;
    assert!(matches!(
        apply(&db, paths, record("https://wrong.invalid"), 1000),
        Err(storage::Error::RevisionChanged)
    ));
    assert!(matches!(
        apply(&db, paths, record(&provider.base_url), 1000)?,
        Ok(Reply::Saved)
    ));
    let request = || Request::Execution {
        authorization: Authorization {
            principal_key: "unit:fixture".into(),
            asker_key: "fixture".into(),
            policy_revision: 0,
            inspect: InspectionScope::Unit("unit".into()),
        },
        unit: "unit".into(),
        launch: "launch".into(),
        step: None,
        peer: peer.clone(),
        provider: provider.id.clone(),
        argv: argv.clone(),
    };
    let mut changed = provider.clone();
    changed.base_url = "https://changed.invalid".into();
    save(&changed)?;
    assert!(matches!(
        apply(&db, paths, request(), 1001),
        Err(storage::Error::Refused)
    ));
    changed = provider.clone();
    changed.headers.insert("X-Client".into(), "changed".into());
    save(&changed)?;
    assert!(matches!(
        apply(&db, paths, request(), 1001),
        Err(storage::Error::Refused)
    ));
    save(&provider)?;
    let mut changed_argv = request();
    if let Request::Execution { argv, .. } = &mut changed_argv {
        argv.push("--changed".into());
    }
    assert!(matches!(
        apply(&db, paths, changed_argv, 1001),
        Err(storage::Error::Refused)
    ));
    let Ok(Reply::Execution(permit)) = apply(&db, paths, request(), 1002)? else {
        return Err("permit missing".into());
    };
    assert_eq!(permit.key_env, "ANTHROPIC_AUTH_TOKEN");
    assert!(permit.secret.expose() == "synthetic-private-key");
    assert_eq!(permit.env["ANTHROPIC_BASE_URL"], provider.base_url);
    assert_eq!(
        permit.env["ANTHROPIC_CUSTOM_HEADERS"],
        "X-Client: synthetic"
    );
    for name in super::super::ReadAdapter::Claude
        .endpoint_spec()
        .ok_or("Claude endpoint")?
        .blank_env
    {
        assert_eq!(permit.env[*name], "");
    }
    assert!(matches!(
        apply(&db, paths, request(), 1003),
        Err(storage::Error::Refused)
    ));
    let metadata: String = db.query_row(
        "SELECT argv || metadata FROM provider_launches",
        [],
        |row| row.get(0),
    )?;
    assert!(!metadata.contains(permit.secret.expose()));
    Ok(())
}
