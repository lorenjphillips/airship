use super::*;
use crate::host::process::NativeStartIdentity;
use std::cell::{Cell, RefCell};

fn process(value: u32, group: u32, session: u32) -> StopMember {
    StopMember {
        proven: true,
        process: ProcessIdentity {
            boot_id: "fixture-boot".into(),
            uid: 501,
            pid: value,
            start: NativeStartIdentity::LinuxTicks(1),
        },
        parent: 1,
        group,
        session,
    }
}

#[derive(Default)]
struct Tree {
    passes: Vec<Vec<StopMember>>,
    pass: Cell<usize>,
    remaining: Option<Vec<StopMember>>,
    vanish: Option<(usize, u32)>,
    vanished: Cell<Option<u32>>,
    exit_after_listing: Option<u32>,
    denied: Option<u32>,
    signals: RefCell<Vec<u32>>,
}

impl Tree {
    fn new(passes: Vec<Vec<StopMember>>) -> Self {
        Self {
            passes,
            ..Self::default()
        }
    }

    fn persistent(rows: Vec<StopMember>) -> Self {
        Self {
            remaining: Some(rows),
            ..Self::default()
        }
    }

    fn rows(&self) -> Option<&Vec<StopMember>> {
        self.passes.get(self.pass.get()).or(self.remaining.as_ref())
    }

    fn row(&self, value: u32) -> Option<&StopMember> {
        self.rows()?.iter().find(|row| row.process.pid == value)
    }

    fn confirm(&self, saved: &[StopMember], stop: bool) -> io::Result<bool> {
        confirm_tree(
            self,
            &process(10, 10, 10).process,
            stop.then_some(Duration::ZERO),
            saved,
            |_| Ok(()),
        )
    }
}

impl ProcessTable for Tree {
    fn owner(&self) -> io::Result<ProcessIdentity> {
        Ok(process(2, 2, 2).process)
    }
    fn list(&self, _uid: u32) -> io::Result<Vec<u32>> {
        let rows = self.rows().ok_or(Errno::ESRCH)?;
        Ok(rows.iter().map(|row| row.process.pid).collect())
    }

    fn read(&self, value: u32) -> io::Result<Option<ProcessMetadata>> {
        if self.denied == Some(value) {
            return Err(Errno::EPERM.into());
        }
        if self.vanished.get() == Some(value) {
            return lookup(Err(Errno::ESRCH.into()), || Err(Errno::ESRCH));
        }
        Ok(self.row(value).map(|row| ProcessMetadata {
            identity: row.process.clone(),
            parent_pid: row.parent,
            gid: 20,
        }))
    }

    fn location(&self, target: Pid) -> nix::Result<(Pid, Pid)> {
        let value = target.as_raw() as u32;
        if self.vanish == Some((self.pass.get(), value)) {
            self.vanished.set(Some(value));
            return Err(Errno::ESRCH);
        }
        let row = self.row(value).ok_or(Errno::ESRCH)?;
        if self.exit_after_listing == Some(value) {
            self.vanished.set(Some(value));
        }
        let pid = |value| Pid::from_raw(value as i32);
        Ok((pid(row.group), pid(row.session)))
    }

    fn signal(&self, pass: &Pass, _kill: bool) -> io::Result<()> {
        self.signals
            .borrow_mut()
            .extend(pass.members.iter().map(|member| member.identity.pid));
        Ok(())
    }

    fn wait(&self) {
        self.pass.set(self.pass.get() + 1);
    }
}

#[test]
fn child_exits_during_lookup_and_a_late_survivor_restarts_confirmation() -> io::Result<()> {
    let root = process(10, 10, 10);
    let mut child = process(11, 11, 11);
    child.parent = 10;
    let first = vec![root.clone(), child.clone()];
    let survivor = process(12, 12, 11);
    let tree = Tree {
        passes: vec![first, vec![child], vec![survivor], vec![], vec![]],
        vanish: Some((1, 11)),
        ..Tree::default()
    };
    let mut evidence = Vec::new();
    let record = |members: &[StopMember]| {
        evidence = members.to_vec();
        Ok(())
    };
    let grace = Some(Duration::ZERO);
    assert!(confirm_tree(&tree, &root.process, grace, &[], record)?);
    let mut signalled = tree.signals.into_inner();
    signalled.sort_unstable();
    assert_eq!(signalled, [10, 11]);
    assert!(!evidence.iter().any(|member| member.process.pid == 12));
    Ok(())
}

fn assert_unproven(result: io::Result<bool>) {
    assert!(
        result.is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock && unproven(&error))
    );
}

#[test]
fn repeated_stop_never_claims_processes_by_session_or_group_alone() -> io::Result<()> {
    let root = process(10, 10, 10);
    let saved = [root.clone(), process(11, 11, 11)];
    for (known, rows) in [
        (&[][..], vec![process(20, 20, 10), process(21, 20, 10)]),
        (&saved[..], vec![process(20, 20, 11)]),
        (&saved[..], vec![process(20, 11, 11)]),
    ] {
        let tree = Tree::persistent(rows);
        let mut evidence = Vec::new();
        let result = confirm_tree(
            &tree,
            &root.process,
            Some(Duration::ZERO),
            known,
            |members| {
                evidence.extend_from_slice(members);
                Ok(())
            },
        );
        assert_unproven(result);
        assert!(tree.signals.into_inner().is_empty());
        assert!(evidence.is_empty());
        assert!(Tree::new(vec![vec![], vec![]]).confirm(known, true)?);
    }
    let many = Tree::persistent((100..112).map(|id| process(id, 50, 10)).collect());
    let error = many.confirm(&[], true).err().ok_or_else(changed)?;
    let numbers: Vec<_> = error
        .to_string()
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse::<u32>().ok())
        .collect();
    assert_eq!(numbers.len(), 24);
    assert!(
        numbers
            .as_chunks::<3>()
            .0
            .iter()
            .all(|n| (100..112).contains(&n[0]) && n[1..] == [50, 10])
    );
    let tree = Tree::new(vec![vec![process(20, 20, 10)], vec![], vec![]]);
    assert!(tree.confirm(&[], true)?);
    assert!(tree.signals.into_inner().is_empty());
    Ok(())
}

#[test]
fn live_root_or_recorded_survivor_anchors_a_private_session() -> io::Result<()> {
    let mut descendant = process(13, 13, 13);
    descendant.parent = 12;
    for anchor in [process(10, 10, 10), process(14, 14, 10)] {
        let rows = vec![
            descendant.clone(),
            process(12, 12, 10),
            process(11, 10, 10),
            anchor.clone(),
        ];
        let tree = Tree::new(vec![rows, vec![], vec![]]);
        let known = if anchor.process.pid == 10 {
            &[][..]
        } else {
            std::slice::from_ref(&anchor)
        };
        assert!(tree.confirm(known, true)?);
        let mut signals = tree.signals.into_inner();
        signals.sort_unstable();
        let mut expected = [anchor.process.pid, 11, 12, 13];
        expected.sort_unstable();
        assert_eq!(signals, expected);
    }
    let sibling = process(22, 22, 50);
    let tree = Tree {
        passes: vec![vec![
            process(10, 10, 50),
            process(11, 10, 50),
            sibling.clone(),
        ]],
        ..Tree::persistent(vec![sibling])
    };
    assert!(tree.confirm(&[], true)?);
    assert_eq!(tree.signals.into_inner(), [10, 11]);
    Ok(())
}

#[test]
fn a_parent_that_exits_after_listing_proves_neither_child_nor_session() -> io::Result<()> {
    let mut child = process(11, 11, 11);
    child.parent = 10;
    let orphan = process(12, 12, 10);
    let tree = Tree {
        passes: vec![
            vec![process(10, 10, 10), child, orphan.clone()],
            vec![orphan],
            vec![],
            vec![],
        ],
        exit_after_listing: Some(10),
        ..Default::default()
    };
    assert!(tree.confirm(&[], true)?);
    assert!(
        !tree
            .signals
            .borrow()
            .iter()
            .any(|pid| *pid == 11 || *pid == 12)
    );
    Ok(())
}

#[test]
fn an_inconclusive_pass_saves_a_proven_child_for_the_next_stop() -> io::Result<()> {
    let parent = process(11, 11, 11);
    let mut child = process(12, 12, 12);
    child.parent = 11;
    let orphan = process(20, 20, 10);
    let tree = Tree {
        passes: vec![vec![child.clone(), parent.clone(), orphan.clone()]],
        ..Tree::persistent(vec![orphan])
    };
    let mut saved = Vec::new();
    let result = confirm_tree(
        &tree,
        &process(10, 10, 10).process,
        Some(Duration::ZERO),
        &[parent],
        |members| {
            saved = members.to_vec();
            Ok(())
        },
    );
    assert_unproven(result);
    assert!(saved.iter().any(|m| m.process == child.process));
    assert!(!saved.iter().any(|m| m.process.pid == 20));
    assert_eq!(tree.signals.into_inner(), [11, 12]);
    child.parent = 1;
    let retry = Tree::persistent(vec![child]);
    assert!(
        retry
            .confirm(&saved, true)
            .is_err_and(|error| error.kind() == io::ErrorKind::TimedOut)
    );
    assert!(retry.signals.borrow().contains(&12));
    assert!(Tree::new(vec![vec![], vec![]]).confirm(&saved, true)?);
    Ok(())
}

#[test]
fn two_complete_empty_passes_are_required_even_after_a_child_disappears() {
    let child = process(11, 10, 10);
    let tree = Tree {
        passes: vec![vec![child.clone()]],
        vanish: Some((0, 11)),
        ..Tree::default()
    };
    assert!(tree.confirm(&[child], true).is_err());
    assert!(tree.signals.into_inner().is_empty());
}

#[test]
fn passive_confirmation_finds_orphans_without_signalling() -> io::Result<()> {
    let saved = [process(11, 11, 11), process(14, 10, 10)];
    for orphan in [
        process(12, 12, 10),
        process(13, 11, 11),
        process(12, 12, 11),
    ] {
        let tree = Tree {
            passes: vec![vec![]],
            ..Tree::persistent(vec![orphan])
        };
        assert_unproven(tree.confirm(&saved, false));
        assert!(tree.signals.into_inner().is_empty());
    }
    let tree = Tree::new(vec![vec![], vec![process(14, 14, 14)]]);
    assert!(!tree.confirm(&saved, false)?);
    assert!(tree.signals.into_inner().is_empty());
    assert!(Tree::new(vec![vec![], vec![]]).confirm(&saved, false)?);
    Ok(())
}

#[test]
fn inaccessible_and_reused_pids_block_confirmation_and_signals() {
    let child = process(11, 11, 11);
    let mut reused = child.clone();
    reused.process.start = NativeStartIdentity::LinuxTicks(2);
    for tree in [
        Tree {
            passes: vec![vec![]],
            denied: Some(11),
            ..Tree::default()
        },
        Tree::new(vec![vec![reused, process(12, 12, 11)]]),
    ] {
        assert!(tree.confirm(std::slice::from_ref(&child), true).is_err());
        assert!(tree.signals.into_inner().is_empty());
    }
    for other in [process(20, 10, 20), process(11, 11, 11)] {
        let unknown = Tree::persistent(vec![other]);
        assert_unproven(unknown.confirm(&[process(12, 12, 11)], true));
        assert!(unknown.signals.into_inner().is_empty());
    }
    for error in [Errno::EPERM, Errno::EACCES, Errno::EIO] {
        assert!(lookup(Err(error.into()), || Err(Errno::ESRCH)).is_err());
    }
    let unreadable = io::Error::new(io::ErrorKind::NotFound, "missing metadata");
    assert!(lookup(Err(unreadable), || Err(Errno::ESRCH)).is_err());
    assert!(lookup(Err(Errno::ESRCH.into()), || Ok(Pid::from_raw(10))).is_err());
    assert!(lookup(Err(Errno::ESRCH.into()), || Err(Errno::EPERM)).is_err());
}

#[test]
fn failure_to_save_a_survivor_prevents_signalling() {
    let root = process(10, 10, 10);
    let mut child = process(11, 10, 10);
    child.parent = 10;
    let tree = Tree::new(vec![vec![root.clone(), child]]);
    let result = confirm_tree(&tree, &root.process, Some(Duration::ZERO), &[], |_| {
        Err(Errno::ESRCH.into())
    });
    assert!(result.is_err());
    assert!(tree.signals.into_inner().is_empty());
}

#[test]
fn same_boot_reconciliation_isolates_a_dead_pane_and_keeps_orphans_reserved()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::{
        host::tmux,
        paths::Paths,
        storage::{self, DbReply, DbRequest},
        units::{self, Reply, Request},
    };
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        sync::Arc,
    };
    let dir = std::env::temp_dir().join(units::new_launch_id()?);
    fs::create_dir(&dir)?;
    let paths = Paths::resolve(&dir.join("home"), fs::metadata(&dir)?.uid())?;
    let clock = Arc::new(storage::SystemClock);
    let writer = storage::Writer::open(paths.clone(), "fixture".into(), clock, Default::default())?;
    let writer = Arc::new(writer);
    let DbReply::Status(status) = writer.submit_blocking(DbRequest::ReadStatus)? else {
        return Err("missing status".into());
    };
    let request = |request| match writer.submit_blocking(DbRequest::Units(request))? {
        DbReply::Units(reply) => Ok(reply),
        _ => Err(storage::Error::Closed),
    };
    let start = |name, pid| -> storage::Result<_> {
        let mut begin = units::store::tests::begin_request(name)?;
        begin.slots = 3;
        begin.generation.clone_from(&status.cursor.generation);
        begin.key = crate::operations::RequestKey::generate(status.clock_floor)?;
        let Reply::Accepted { unit, .. } = request(Request::Begin(Box::new(begin)))? else {
            return Err(storage::Error::Closed);
        };
        let launch = unit.launch_id.clone();
        let root = serde_json::from_value(serde_json::json!({
            "unit_id":unit.id,"launch_id":launch,"pid":pid,"native_start":"ticks:1",
            "boot_id":"fixture-boot","uid":501,"gid":20,"oneshot":true,"read_only":false,"created_at":0
        }))?;
        request(Request::Receipt {
            launch: launch.clone(),
            pane: format!("%{pid}"),
            root,
        })?;
        request(Request::Released {
            launch: launch.clone(),
        })?;
        request(Request::Complete {
            unit: unit.id,
            operation: unit.operation_id,
            command: "start".into(),
            result: serde_json::json!({}),
        })?;
        Ok(launch)
    };
    let bad = std::process::id();
    let stamp = start("blocked", bad)?;
    let launch = start("missing", 10)?;
    let live = start("unrelated", 27)?;
    let Reply::Snapshot(snapshot) = request(Request::Read)? else {
        return Err("missing snapshot".into());
    };
    let missing = units::resolve_target(&snapshot.units, "missing").ok_or("missing unit")?;
    let root = |pid| {
        serde_json::json!({
            "unit_id":missing.id, "launch_id":launch, "pid":pid, "native_start":"ticks:1",
            "boot_id":"fixture-boot","uid":501,"gid":20,"oneshot":false,"read_only":false,"created_at":0
        })
    };
    let legacy = |pid| serde_json::json!({"root":root(pid),"group":pid,"session":pid,"parent":1});
    request(Request::StopEvidence {
        launch: launch.clone(),
        evidence: serde_json::json!([legacy(10), legacy(21)]),
    })?;
    drop(writer);
    {
        let _owner = paths.acquire_owner()?;
        let db = storage::open_connection(
            paths.database(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        let id = units::new_launch_id()?;
        let step = serde_json::json!({"revision":1,"unit_id":missing.id,"launch_id":launch,
            "key":"agent","session_id":"fixture","runtime":"fixture","phase":"running",
            "execution":{"id":id,"window":format!("step-{id}"),"directory":dir,
            "root":root(30),"members":[legacy(31)],"dispatching":true,"stopped":false}});
        db.execute(
            "INSERT INTO runner_steps VALUES(?1,'agent',1,?2,1,?3,1001)",
            rusqlite::params![missing.id, launch, step.to_string()],
        )?;
    }
    let writer = Arc::new(storage::Writer::open(
        paths.clone(),
        "fixture".into(),
        Arc::new(storage::SystemClock),
        Default::default(),
    )?);
    let request = |request| match writer.submit_blocking(DbRequest::Units(request))? {
        DbReply::Units(reply) => Ok(reply),
        _ => Err(storage::Error::Closed),
    };
    let terminal = dir.join("terminal");
    fs::write(
        &terminal,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n*list-panes*) echo '%{bad}|{bad}|fixture|1|0|blocked|worker|blocked|{stamp}||80|24'; echo '%27|27|fixture|0||unrelated|worker|unrelated|{live}||80|24';;\n*show-environment*) for arg do case \"$arg\" in =blocked) echo 'AIRSHIP_LAUNCH={stamp}';; =unrelated) echo 'AIRSHIP_LAUNCH={live}';; esac; done;;\nesac\n"
        ),
    )?;
    fs::set_permissions(&terminal, fs::Permissions::from_mode(0o700))?;
    let socket = tmux::Socket::Path(dir.join("private.sock"));
    let server = tmux::Client::new(terminal, socket, Default::default())?;
    let launcher = units::Launcher {
        writer: writer.clone(),
        paths,
        roots: Default::default(),
        server: server.managed(tmux::Hosting::Unregistered),
    };
    let Reply::StopEvidence(evidence) = request(Request::ReadStopEvidence { launch })? else {
        return Err("missing evidence".into());
    };
    let saved: Vec<units::step_exec::Member> = serde_json::from_value(evidence)?;
    let step = units::step_exec::current(&launcher, &missing.id)?
        .and_then(|s| s.execution)
        .ok_or("missing step")?;
    for (pid, members) in [(21, saved), (31, step.members)] {
        let known = units::step_exec::Member::load(missing, &members)?;
        let tree = Tree::persistent(vec![process(pid, pid, pid), process(pid + 1, pid, pid)]);
        assert_unproven(tree.confirm(&known, true));
        assert!(tree.signals.into_inner().is_empty());
        assert!(Tree::new(vec![vec![], vec![]]).confirm(&known, true)?);
    }
    let survivor = |pid, sid| {
        (
            Tree::persistent(vec![process(pid, pid, sid)]),
            "launch_unknown",
            2,
            Some(pid),
        )
    };
    for (tree, phase, held, survivor) in [
        survivor(31, 31),
        survivor(21, 21),
        survivor(11, 10),
        (Tree::new(vec![vec![]]), "launch_unknown", 2, None),
        (Tree::new(vec![vec![], vec![]]), "stopped", 1, None),
    ] {
        launcher.reconcile_with_table(|_, _, _| Ok(()), &tree)?;
        assert!(tree.signals.into_inner().is_empty());
        let Reply::Snapshot(saved) = request(Request::Read)? else {
            return Err("missing snapshot".into());
        };
        let unit = |name| units::resolve_target(&saved.units, name).ok_or("missing unit");
        assert_eq!(unit("blocked")?.phase, "launch_unknown");
        assert!(unit("blocked")?.diagnostic.is_some());
        assert_eq!(unit("missing")?.phase, phase);
        if let Some(pid) = survivor {
            assert!(
                unit("missing")?
                    .diagnostic
                    .as_ref()
                    .is_some_and(|d| d.contains(&pid.to_string()))
            );
        }
        assert_eq!(unit("unrelated")?.phase, "live");
        assert!(
            matches!(request(Request::Capacity)?, Reply::Capacity{used:1,reserved} if reserved==held)
        );
    }
    drop(launcher);
    drop(writer);
    fs::remove_dir_all(dir)?;
    Ok(())
}
