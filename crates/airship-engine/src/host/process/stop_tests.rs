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
    evidence: RefCell<Vec<StopMember>>,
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

    fn stop(&self, saved: &[StopMember]) -> io::Result<Vec<u32>> {
        assert!(self.confirm(saved, true)?);
        let mut signalled = self.signals.take();
        signalled.sort_unstable();
        Ok(signalled)
    }

    fn confirm(&self, saved: &[StopMember], stop: bool) -> io::Result<bool> {
        confirm_tree(
            self,
            &process(10, 10, 10).process,
            stop.then_some(Duration::ZERO),
            saved,
            |members| {
                *self.evidence.borrow_mut() = members.to_vec();
                Ok(())
            },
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

    fn signal(&self, members: &[Member], _known: &[Member], _kill: bool) -> io::Result<()> {
        self.signals
            .borrow_mut()
            .extend(members.iter().map(|member| member.identity.pid));
        Ok(())
    }

    fn wait(&self) {
        self.pass.set(self.pass.get() + 1);
    }
}

#[test]
fn neither_a_reused_session_nor_a_lone_orphan_proves_membership() -> io::Result<()> {
    for rows in [
        vec![process(20, 20, 10), process(21, 20, 10)],
        vec![process(11, 10, 10)],
    ] {
        let tree = Tree::persistent(rows);
        assert!(tree.stop(&[])?.is_empty());
        assert!(tree.evidence.into_inner().is_empty());
    }
    Ok(())
}

#[test]
fn a_live_root_or_saved_member_proves_ownership_across_groups() -> io::Result<()> {
    let survivor = process(14, 14, 10);
    for (witness, saved, expected) in [
        (process(10, 10, 10), vec![], [10, 11, 12]),
        (survivor.clone(), vec![survivor], [11, 12, 14]),
    ] {
        let rows = vec![process(11, 10, 10), process(12, 12, 10), witness];
        let tree = Tree::new(vec![rows, vec![], vec![]]);
        assert_eq!(tree.stop(&saved)?, expected);
    }
    Ok(())
}

#[test]
fn a_descendants_session_needs_a_live_member_on_each_pass() -> io::Result<()> {
    let mut leader = process(11, 11, 11);
    leader.parent = 10;
    let child = process(12, 12, 11);
    let tree = Tree {
        passes: vec![
            vec![child.clone(), leader, process(10, 10, 10)],
            vec![process(13, 13, 11), child],
        ],
        ..Tree::persistent(vec![process(14, 14, 11)])
    };
    assert_eq!(tree.stop(&[])?, [10, 11, 12, 12, 13]);
    assert!(!tree.evidence.borrow().iter().any(|m| m.process.pid == 14));
    Ok(())
}

#[test]
fn a_member_in_an_inherited_session_cannot_claim_its_peers() -> io::Result<()> {
    let member = process(11, 11, 50);
    let sibling = process(12, 11, 50);
    let tree = Tree {
        passes: vec![vec![member.clone(), sibling.clone()]],
        ..Tree::persistent(vec![sibling])
    };
    assert_eq!(tree.stop(&[member])?, [11]);
    Ok(())
}

#[test]
fn a_root_in_an_inherited_session_is_refused_before_signalling_its_group() {
    let tree = Tree::new(vec![
        vec![process(10, 10, 50), process(11, 10, 50)],
        vec![],
        vec![],
    ]);
    assert!(tree.confirm(&[], true).is_err());
    assert!(tree.signals.into_inner().is_empty());
    assert!(tree.evidence.into_inner().is_empty());
}

#[cfg(target_os = "macos")]
#[test]
fn macos_signals_each_owned_group_once_only_with_a_live_leader() -> io::Result<()> {
    let root = process(10, 10, 10);
    let tree = Tree::persistent(vec![
        root.clone(),
        process(11, 10, 10),
        process(12, 12, 10),
        process(13, 12, 10),
        process(14, 14, 10),
        process(15, 14, 10),
        process(16, 17, 10),
    ]);
    let mut known = Vec::new();
    let members = scan(&tree, &root.process, &mut known)?;
    tree.vanished.set(Some(14));
    let mut groups = Vec::new();
    signal_groups(&tree, &members, &known, false, |group, _signal| {
        groups.push(group.as_raw());
        Ok(())
    })?;
    groups.sort_unstable();
    assert_eq!(groups, [10, 12]);
    Ok(())
}

#[test]
fn a_witness_that_exits_during_listing_cannot_prove_the_session() -> io::Result<()> {
    let tree = Tree {
        passes: vec![vec![process(10, 10, 10), process(11, 11, 10)]],
        exit_after_listing: Some(10),
        ..Tree::persistent(vec![process(11, 11, 10)])
    };
    assert!(!tree.stop(&[])?.contains(&11));
    assert!(!tree.evidence.borrow().iter().any(|m| m.process.pid == 11));
    Ok(())
}

#[test]
fn legacy_members_grant_no_trust_and_do_not_block_pid_reuse() -> io::Result<()> {
    let mut saved = process(11, 11, 11);
    saved.proven = false;
    for start in [1, 2] {
        let mut stranger = saved.clone();
        stranger.process.start = NativeStartIdentity::LinuxTicks(start);
        let tree = Tree::persistent(vec![stranger, process(12, 11, 11)]);
        assert!(tree.stop(std::slice::from_ref(&saved))?.is_empty());
        assert!(tree.evidence.into_inner().is_empty());
    }
    Ok(())
}

#[test]
fn a_legacy_child_can_be_proved_and_saved_again() -> io::Result<()> {
    let mut child = process(11, 11, 11);
    child.parent = 10;
    child.proven = false;
    let tree = Tree::new(vec![
        vec![process(10, 10, 10), child.clone()],
        vec![],
        vec![],
    ]);
    assert_eq!(tree.stop(std::slice::from_ref(&child))?, [10, 11]);
    let saved = tree.evidence.into_inner();
    assert_eq!(saved.len(), 2);
    assert!(saved[0].process == child.process && saved[0].proven);
    Ok(())
}

#[test]
fn child_exits_during_lookup_and_a_late_survivor_restarts_confirmation() -> io::Result<()> {
    let child = process(11, 10, 10);
    let witness = process(14, 14, 10);
    let survivor = process(12, 12, 10);
    let tree = Tree {
        passes: vec![
            vec![process(10, 10, 10), child.clone(), witness.clone()],
            vec![child],
            vec![survivor.clone(), witness],
            vec![],
            vec![survivor, process(13, 13, 10)],
            vec![],
            vec![],
        ],
        vanish: Some((1, 11)),
        ..Tree::default()
    };
    assert_eq!(tree.stop(&[])?, [10, 11, 12, 12, 13, 14, 14]);
    let evidence = tree.evidence.into_inner();
    assert!(evidence.iter().any(|member| member.process.pid == 12));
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
fn passive_confirmation_finds_only_proven_orphans_without_signalling() -> io::Result<()> {
    let saved = [process(11, 11, 11), process(14, 10, 10)];
    for orphan in [
        process(12, 12, 10),
        process(13, 11, 11),
        process(12, 12, 11),
    ] {
        let tree = Tree::persistent(vec![orphan.clone()]);
        assert!(tree.confirm(&saved, false)?);
        assert!(tree.evidence.into_inner().is_empty());
        let tree = Tree::new(vec![
            vec![],
            vec![orphan.clone(), saved[0].clone(), saved[1].clone()],
        ]);
        assert!(!tree.confirm(&saved, false)?);
        let evidence = tree.evidence.into_inner();
        assert!(evidence.iter().any(|m| m.process == orphan.process));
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
        Tree::new(vec![vec![process(20, 10, 20)]]),
    ] {
        assert!(tree.confirm(std::slice::from_ref(&child), true).is_err());
        assert!(tree.signals.into_inner().is_empty());
    }
    let unknown = Tree::new(vec![vec![process(11, 11, 11)]]);
    assert!(unknown.confirm(&[process(12, 12, 11)], true).is_err());
    assert!(unknown.signals.into_inner().is_empty());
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
    let tree = Tree::new(vec![vec![root.clone(), process(11, 10, 10)]]);
    let result = confirm_tree(&tree, &root.process, Some(Duration::ZERO), &[], |_| {
        Err(Errno::ESRCH.into())
    });
    assert!(result.is_err());
    let mut old = process(12, 12, 12);
    old.proven = false;
    assert!(tree.confirm(&vec![old; 8192], true).is_err());
    assert!(tree.evidence.into_inner().is_empty());
    assert!(tree.signals.into_inner().is_empty());
}

#[test]
fn reconciliation_after_upgrade_proves_step_and_launch_members_independently()
-> Result<(), Box<dyn std::error::Error>> {
    reconcile_legacy(false)
}

#[test]
fn a_legacy_execution_near_one_mib_can_stop() -> Result<(), Box<dyn std::error::Error>> {
    reconcile_legacy(true)
}

fn reconcile_legacy(large: bool) -> Result<(), Box<dyn std::error::Error>> {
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
        evidence: serde_json::json!([legacy(11), legacy(21)]),
    })?;
    drop(writer);
    let mut old_members = String::from("[");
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
            "root":root(30),"members":[legacy(31), legacy(41)],"dispatching":true,"stopped":false}});
        let mut payload = step.to_string();
        if large {
            let mut member: storage::LaunchRoot = serde_json::from_value(root(10000))?;
            let limit = 1024 * 1024 - step["execution"].to_string().len();
            while old_members.len() < limit {
                let root = serde_json::to_string(&member)?;
                let row = format!(r#"{{"root":{root},"parent":30,"group":30,"session":30}}"#);
                old_members.push_str(&row);
                old_members.push(',');
                member.pid += 1;
            }
            old_members.pop();
            old_members.push(']');
            payload = payload.replace(&step["execution"]["members"].to_string(), &old_members);
        }
        db.execute(
            "INSERT INTO runner_steps VALUES(?1,'agent',1,?2,1,?3,1001)",
            rusqlite::params![missing.id, launch, payload],
        )?;
    }
    let clock = Arc::new(storage::SystemClock);
    let writer = storage::Writer::open(paths.clone(), "fixture".into(), clock, Default::default())?;
    let writer = Arc::new(writer);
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

    if large {
        launcher.reconcile_with_table(|_, _, _| Ok(()), &Tree::persistent(vec![]))?;
        let saved = units::step_exec::current(&launcher, &missing.id)?
            .and_then(|step| step.execution)
            .ok_or("missing step")?;
        assert!(saved.stopped);
        assert!(serde_json::to_string(&saved.members)? == old_members);
        drop(launcher);
        drop(writer);
        fs::remove_dir_all(dir)?;
        return Ok(());
    }
    let with_strangers = |mut rows: Vec<StopMember>| {
        rows.extend([process(21, 21, 21), process(41, 41, 41)]);
        Tree::persistent(rows)
    };
    let family = |pid, live| {
        let mut rows = vec![process(pid + 1, pid + 1, pid)];
        if live {
            rows[0].parent = pid;
            rows.push(process(pid, pid, pid));
        }
        with_strangers(rows)
    };
    for (tree, phase, held) in [
        (family(30, true), "launch_unknown", 2),
        (family(30, false), "launch_unknown", 2),
        (family(10, true), "launch_unknown", 2),
        (family(10, false), "launch_unknown", 2),
        (Tree::new(vec![vec![]]), "launch_unknown", 2),
        (with_strangers(vec![process(12, 12, 10)]), "stopped", 1),
    ] {
        launcher.reconcile_with_table(|_, _, _| Ok(()), &tree)?;
        assert!(tree.signals.borrow().is_empty());
        for pid in [30, 10].into_iter().filter(|&pid| tree.row(pid).is_some()) {
            let detached = pid + 11;
            let roots = launcher.verification_roots(units::RootQuery::Pids(vec![detached]))?;
            let child = process(detached, detached, detached).process;
            let owner = roots.iter().find(|r| r.process.pid == pid).ok_or("root")?;
            assert!(owner.known_descendants.contains(&child));
        }
        let Reply::Snapshot(saved) = request(Request::Read)? else {
            return Err("missing snapshot".into());
        };
        let unit = |name| units::resolve_target(&saved.units, name).ok_or("missing unit");
        assert_eq!(unit("blocked")?.phase, "launch_unknown");
        assert!(unit("blocked")?.diagnostic.is_some());
        assert_eq!(unit("missing")?.phase, phase);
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
