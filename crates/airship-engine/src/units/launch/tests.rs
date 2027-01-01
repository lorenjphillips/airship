use super::*;
use serde_json::json;

#[test]
fn fresh_unit_can_retire_only_the_exact_closed_terminal_owner()
-> Result<(), Box<dyn std::error::Error>> {
    let saved: Unit = serde_json::from_value(json!({
        "id":"old-unit","name":"sample","host":"fixture-host",
        "launch_id":"old-launch","session_id":"old-session","pane":"%1",
        "phase":"closed","revision":2,"started":0,"closed":1,"operation_id":"old-operation",
        "spec":{"role":"fixture","runtime":"synthetic","cwd":"/fixture",
            "permissions":"ask","framework":"fixture","tags":{},"capabilities":[],"oneshot":false,
            "launch":{"unit":"sample","cwd":"/fixture","unit_dir":"/fixture/unit",
                "mode":"tui","permission":"ask","allow":[],"extra_dirs":[],"env":{}}}
    }))?;
    let mut current = saved.clone();
    current.id = "new-unit".into();
    current.launch_id = "new-launch".into();
    current.closed = None;
    current.phase = "launch_intent".into();
    current.pane = None;
    let root: LaunchRoot = serde_json::from_value(json!({
        "unit_id":"old-unit","launch_id":"old-launch","pid":42,
        "native_start":"ticks:1","boot_id":"fixture-boot","uid":1000,"gid":1000,
        "oneshot":false,"read_only":false,"created_at":0
    }))?;
    let mut snapshot = Snapshot {
        units: vec![saved],
        launches: vec![],
        jobs: vec![],
    };
    let launch = Launch {
        id: "old-launch".into(),
        unit_id: "old-unit".into(),
        operation_id: "old-operation".into(),
        previous: None,
        applied_spec: None,
        phase: "released".into(),
        client: None,
        root: Some(root),
    };
    let lookup = |saved: &Unit| -> storage::Result<_> {
        Ok(Box::new(LaunchRecord {
            unit: Some(saved.clone()),
            launch: Some(launch.clone()),
            other_owner: false,
        }))
    };
    let pane = tmux::Pane {
        id: "%1".into(),
        pid: 42,
        command: "fixture".into(),
        dead: true,
        exit_status: Some(0),
        session: "sample".into(),
        window: "sample".into(),
        unit: "sample".into(),
        launch: "old-launch".into(),
        activity_at: None,
        width: 80,
        height: 24,
    };
    assert_eq!(
        closed_pane_owner(&snapshot, &current, std::slice::from_ref(&pane), lookup)?
            .map(|(unit, _)| unit.id.as_str()),
        Some("old-unit")
    );
    assert!(closed_pane_owner(&snapshot, &current, &[], lookup)?.is_none());
    let mut live = pane.clone();
    live.dead = false;
    assert!(closed_pane_owner(&snapshot, &current, &[live], lookup).is_err());
    let mut foreign = pane.clone();
    foreign.launch = "foreign-launch".into();
    assert!(closed_pane_owner(&snapshot, &current, &[foreign], lookup).is_err());
    assert!(closed_pane_owner(&snapshot, &current, &[pane.clone(), pane.clone()], lookup).is_err());
    snapshot.units[0].closed = None;
    assert!(closed_pane_owner(&snapshot, &current, std::slice::from_ref(&pane), lookup).is_err());
    snapshot.units[0].closed = Some(1);
    let changed = |saved: &Unit| {
        let mut record = lookup(saved)?;
        record.unit.as_mut().ok_or(storage::Error::NotFound)?.pane = None;
        Ok(record)
    };
    assert!(closed_pane_owner(&snapshot, &current, std::slice::from_ref(&pane), changed).is_err());
    let unrooted = |saved: &Unit| {
        let mut record = lookup(saved)?;
        record.launch.as_mut().ok_or(storage::Error::NotFound)?.root = None;
        Ok(record)
    };
    assert!(closed_pane_owner(&snapshot, &current, &[pane], unrooted).is_err());
    Ok(())
}

#[test]
fn only_a_refused_terminal_read_is_tried_as_separate_commands()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let root = std::env::temp_dir().join(new_launch_id()?);
    std::fs::create_dir(&root)?;
    let uid = std::fs::metadata(&root)?.uid();
    let paths = Paths::resolve(&root.join("home"), uid)?;
    let writer = Arc::new(storage::Writer::open(
        paths.clone(),
        "fixture".into(),
        Arc::new(storage::SystemClock),
        Default::default(),
    )?);
    let snapshot = Snapshot {
        units: vec![],
        launches: vec![],
        jobs: vec![],
    };
    for (name, first, deadline, succeeds, reads) in [
        ("refused", Some("exit 1"), 10, true, 2),
        ("stuck", Some("exec /bin/sleep 60"), 2, false, 1),
        ("missing", None, 10, true, 0),
    ] {
        let log = root.join(format!("{name}.log"));
        let tmux = root.join(name);
        std::fs::write(&log, "")?;
        if let Some(first) = first {
            std::fs::write(
                &tmux,
                format!(
                    "#!/bin/sh\necho read >> '{log}'\n[ \"$(/usr/bin/wc -l < '{log}')\" -gt 1 ] || {first}\n",
                    log = log.display()
                ),
            )?;
            std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755))?;
        }
        let launcher = Launcher {
            writer: writer.clone(),
            paths: paths.clone(),
            roots: Default::default(),
            server: tmux::Client::new(
                tmux,
                tmux::Socket::Name("fixture".into()),
                Default::default(),
            )?
            .with_deadline(std::time::Duration::from_secs(deadline))
            .managed(tmux::Hosting::Unregistered)
            .with_supervisors(paths.clone()),
        };
        assert_eq!(launcher.terminals(&snapshot).is_ok(), succeeds, "{name}");
        assert_eq!(
            std::fs::read_to_string(&log)?.lines().count(),
            reads,
            "{name}"
        );
    }
    drop(writer);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

struct Recorder;
impl crate::runtimes::RuntimeRead for Recorder {
    fn capabilities(&self) -> std::collections::BTreeSet<String> {
        Default::default()
    }
    fn read_adapter(&self) -> crate::runtimes::ReadAdapter {
        crate::runtimes::ReadAdapter::Claude
    }
}
impl Runtime for Recorder {
    fn launch(
        &self,
        spec: &crate::runtimes::LaunchSpec,
    ) -> Result<LaunchPlan, crate::runtimes::AdapterError> {
        Ok(LaunchPlan {
            argv: vec!["./wrapper".into(), spec.prompt.clone().unwrap_or_default()],
            env: spec.env.clone(),
            files: Default::default(),
            stdin: Some("/dev/null".into()),
            session_id: None,
            notes: Vec::new(),
            secret_env: Default::default(),
        })
    }
    fn resume(
        &self,
        spec: &crate::runtimes::LaunchSpec,
    ) -> Result<LaunchPlan, crate::runtimes::AdapterError> {
        self.launch(spec)
    }
    fn parse_exec_line(&self, _line: &str) -> Option<crate::runtimes::ExecEvent> {
        None
    }
}

#[test]
fn the_largest_admitted_prompt_launches_whole_and_the_next_is_refused()
-> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!("as-args-{}", crate::operations::random_hex(6)?));
    fs::DirBuilder::new().mode(0o700).create(&home)?;
    let result = (|| {
        let paths = Paths::resolve(&home, fs::metadata(&home)?.uid())?;
        let wrapper = home.join("wrapper");
        fs::write(
            &wrapper,
            "#!/bin/bash\nprintf -v value %0200d 0\nfor index in {1..32}; do export \"WRAPPER_$index=$value\"; done\nexec /bin/bash -c 'printf %s \"$1\" > received' fixture \"$1\"\n",
        )?;
        fs::set_permissions(
            &wrapper,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )?;
        let launch = "a".repeat(32);
        let mut spec: Spec = serde_json::from_value(json!({
            "role":"fixture","runtime":"synthetic","cwd":home,"permissions":"ask",
            "framework":"fixture","tags":{},"capabilities":[],"oneshot":false,
            "launch":{"unit":"sample","cwd":home,"unit_dir":home.join("unit"),"mode":"tui",
                "permission":"ask","allow":[],"extra_dirs":[],"env":{}}}))?;
        let mut validate = |size: usize| {
            spec.launch.prompt = Some("p".repeat(size));
            Prepared::validate(&paths, "sample", &launch, &spec, &Recorder, false)
        };
        let (mut admitted, mut refused) = (0, 8 * 1024 * 1024);
        while refused - admitted > 1 {
            let size = admitted + (refused - admitted) / 2;
            match validate(size) {
                Ok(_) => admitted = size,
                Err(failure) => {
                    assert_eq!(failure.code, "content_too_large");
                    assert!(!failure.message.contains("ppp"));
                    refused = size;
                }
            }
        }
        assert!(admitted > 64 * 1024);
        validate(admitted)?;
        let prepared = Prepared::build(&paths, "sample", "u-1", &launch, &spec, &Recorder, false)?;
        let mut child = std::process::Command::new(&prepared.argv[0])
            .args(&prepared.argv[1..])
            .env("INHERITED", "x".repeat(100 * 1024))
            .stdin(std::process::Stdio::null())
            .spawn()?;
        let gate = home.join("units/sample").join(&launch).join("release");
        fs::write(gate, format!("{launch}\n"))?;
        assert!(child.wait()?.success());
        assert_eq!(fs::read(home.join("received"))?, vec![b'p'; admitted]);
        Ok(())
    })();
    fs::remove_dir_all(home)?;
    result
}

#[test]
fn a_launched_unit_decodes_symbols_as_utf8_unless_a_locale_is_configured()
-> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!("as-text-{}", crate::operations::random_hex(6)?));
    fs::DirBuilder::new().mode(0o700).create(&home)?;
    let result = (|| {
        let paths = Paths::resolve(&home, fs::metadata(&home)?.uid())?;
        let wrapper = home.join("wrapper");
        fs::write(
            &wrapper,
            "#!/bin/bash\nprintf %s \"$1\" | /usr/bin/wc -m | /usr/bin/tr -d ' \\n' > received\n",
        )?;
        fs::set_permissions(
            &wrapper,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )?;
        let text = "⏺ · … ⎿";
        for (index, (env, expected)) in [
            (json!({}), text.chars().count()),
            (json!({"LANG":""}), text.chars().count()),
            (json!({"LANG":"C"}), text.len()),
            (json!({"LC_ALL":"C"}), text.len()),
        ]
        .into_iter()
        .enumerate()
        {
            let launch = format!("{index:032x}");
            let spec: Spec = serde_json::from_value(json!({
                "role":"fixture","runtime":"synthetic","cwd":home,"permissions":"ask",
                "framework":"fixture","tags":{},"capabilities":[],"oneshot":false,
                "launch":{"unit":"sample","cwd":home,"unit_dir":home.join("unit"),"mode":"tui",
                    "permission":"ask","allow":[],"extra_dirs":[],"env":env,"prompt":text}}))?;
            let prepared =
                Prepared::build(&paths, "sample", "u-1", &launch, &spec, &Recorder, false)?;
            let mut child = std::process::Command::new(&prepared.argv[0])
                .args(&prepared.argv[1..])
                .stdin(std::process::Stdio::null())
                .spawn()?;
            let gate = home.join("units/sample").join(&launch).join("release");
            fs::write(gate, format!("{launch}\n"))?;
            assert!(child.wait()?.success());
            assert_eq!(
                fs::read_to_string(home.join("received"))?,
                expected.to_string(),
                "{env}"
            );
        }
        Ok(())
    })();
    fs::remove_dir_all(home)?;
    result
}

#[test]
fn the_size_probe_carries_only_filler_of_the_launch_lengths()
-> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::temp_dir().join(format!("as-fill-{}", crate::operations::random_hex(6)?));
    fs::DirBuilder::new().mode(0o700).create(&home)?;
    let result = (|| {
        let paths = Paths::resolve(&home, fs::metadata(&home)?.uid())?;
        let key = crate::runtimes::ReadAdapter::ALL
            .into_iter()
            .find_map(crate::runtimes::ReadAdapter::endpoint_spec)
            .ok_or("no provider endpoint")?
            .key_env;
        for provider in [false, true] {
            let plan = || LaunchPlan {
                argv: vec![
                    "synthetic-runtime".into(),
                    String::new(),
                    "privaté prompt\nsecond line".into(),
                ],
                env: BTreeMap::from([
                    ("SAMPLE_TOKEN".into(), "privaté value".into()),
                    ("SAMPLE_EMPTY".into(), String::new()),
                ]),
                files: Default::default(),
                stdin: None,
                session_id: None,
                notes: Vec::new(),
                secret_env: provider
                    .then(|| (key.into(), "example".into()))
                    .into_iter()
                    .collect(),
            };
            let mut launched = plan();
            assert_eq!(
                prepare::complete(&paths, &mut launched)?.is_some(),
                provider
            );
            let expected = prepare::assignments(launched.env)?
                .into_iter()
                .chain(launched.argv)
                .map(|value| value.len())
                .collect::<Vec<_>>();
            let probe = prepare::size_probe(&paths, plan()).map_err(|failure| failure.message)?;
            let passed = probe
                .get_args()
                .map(|value| value.as_encoded_bytes())
                .collect::<Vec<_>>();
            let (lead, filler) = passed.split_at(passed.len() - expected.len());
            assert!(lead.iter().all(|value| value.len() < 256));
            assert_eq!(
                filler.iter().map(|value| value.len()).collect::<Vec<_>>(),
                expected
            );
            assert!(filler.iter().all(|value| value.iter().all(|b| *b == b'x')));
            for private in ["privat", "SAMPLE_", "synthetic-runtime", "example"] {
                assert!(!format!("{probe:?}").contains(private));
            }
            let mut invalid = plan();
            invalid.env.insert("NOT-VALID".into(), String::new());
            assert!(prepare::size_probe(&paths, invalid).is_err());
            let half = "\n".repeat(256 * 1024 - 2);
            for (argv, capped) in [
                (vec![String::new(); 4096], false),
                (vec![String::new(); 4097], true),
                (vec![half.clone()], false),
                (vec![half + "x"], true),
            ] {
                let mut sized = plan();
                sized.argv = argv;
                let refusal = prepare::size_probe(&paths, sized).err();
                assert_eq!(refusal.is_some(), provider && capped);
                if let Some(refusal) = refusal {
                    assert_eq!(refusal.code, "content_too_large");
                    assert!(refusal.message.contains("provider"));
                }
            }
        }
        Ok(())
    })();
    fs::remove_dir_all(home)?;
    result
}
