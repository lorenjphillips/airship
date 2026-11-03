use std::{cell::RefCell, collections::BTreeMap};

use super::*;

struct FakeInspector {
    processes: BTreeMap<u32, ProcessSnapshot>,
    reads: RefCell<BTreeMap<u32, usize>>,
    change: Option<(u32, ProcessSnapshot)>,
    change_after: usize,
    denied: Option<u32>,
    full_denied: Option<u32>,
    commands: BTreeMap<u32, String>,
    command_change: Option<(u32, String)>,
}

impl FakeInspector {
    fn normal() -> Self {
        Self {
            processes: [
                (1, snapshot(1, 0)),
                (10, snapshot(10, 1)),
                (20, snapshot(20, 10)),
                (30, snapshot(30, 20)),
            ]
            .into(),
            reads: RefCell::new(BTreeMap::new()),
            change: None,
            change_after: 2,
            denied: None,
            full_denied: None,
            commands: BTreeMap::new(),
            command_change: None,
        }
    }
}

impl FakeInspector {
    fn read(&self, pid: u32) -> io::Result<ProcessSnapshot> {
        if self.denied == Some(pid) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        let mut reads = self.reads.borrow_mut();
        let count = reads.entry(pid).or_default();
        *count += 1;
        if let Some((changed_pid, changed)) = &self.change
            && *changed_pid == pid
            && *count > self.change_after
        {
            return Ok(changed.clone());
        }
        self.processes
            .get(&pid)
            .cloned()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }
}

impl ProcessInspector for FakeInspector {
    fn inspect(&self, pid: u32) -> io::Result<ProcessSnapshot> {
        if self.full_denied == Some(pid) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        self.read(pid)
    }

    fn inspect_boundary(&self, pid: u32) -> io::Result<BoundaryProcess> {
        let value = self.read(pid)?;
        Ok(BoundaryProcess {
            identity: PublicProcessIdentity::from(&value.identity),
            executable: value.executable,
            parent_pid: value.parent_pid,
            command: self
                .command_change
                .as_ref()
                .filter(|(changed_pid, _)| {
                    *changed_pid == pid && self.reads.borrow().get(&pid).copied().unwrap_or(0) > 1
                })
                .map(|(_, command)| command.clone())
                .or_else(|| self.commands.get(&pid).cloned())
                .unwrap_or_else(|| "test-process".into()),
        })
    }
}

fn snapshot(pid: u32, parent_pid: u32) -> ProcessSnapshot {
    ProcessSnapshot {
        identity: ProcessIdentity {
            boot_id: "12345678-1234-1234-1234-123456789abc".into(),
            pid,
            start: NativeStartIdentity::LinuxTicks(u64::from(pid) * 100),
            uid: 501,
        },
        parent_pid,
        gid: 20,
        executable: Some("/usr/bin/test-process".into()),
    }
}

fn peer() -> PeerCredentials {
    PeerCredentials {
        uid: 501,
        gid: 20,
        pid: Some(30),
    }
}

fn root(pid: u32, unit: &str) -> ManagedRoot {
    ManagedRoot {
        process: snapshot(pid, 0).identity,
        unit_id: unit.into(),
        launch_id: format!("launch-{unit}"),
        restrictions: Restrictions::default(),
        known_descendants: Vec::new(),
    }
}

fn managed(roots: &[ManagedRoot]) -> ManagedRoots<'_> {
    ManagedRoots {
        origin_host: "test-host",
        owner_uid: 501,
        roots,
    }
}

#[test]
fn complete_external_and_absent_peer_pid() -> Result<(), CallerUnverified> {
    let inspector = FakeInspector::normal();
    let external = verify_local(peer(), &inspector, &managed(&[]))?;
    assert!(matches!(external.principal(), Principal::External { .. }));
    assert!(external.verified());
    let absent = verify_local(
        PeerCredentials {
            pid: None,
            ..peer()
        },
        &inspector,
        &managed(&[]),
    )?;
    assert!(!absent.verified());
    assert!(absent.restrictions().read_only);
    assert!(absent.require_verified().is_err());
    Ok(())
}

#[test]
fn missing_and_denied_links_never_external() -> Result<(), CallerUnverified> {
    for denied in [false, true] {
        let mut inspector = FakeInspector::normal();
        if denied {
            inspector.denied = Some(10);
        } else {
            inspector.processes.remove(&10);
        }
        let caller = verify_local(peer(), &inspector, &managed(&[root(20, "unit-a")]))?;
        assert!(!caller.verified());
        assert_eq!(caller.evidence()?.coverage, Coverage::Incomplete);
    }
    Ok(())
}

#[test]
fn sample_reread_detects_pid_reuse_ppid_uid_gid_and_boot_changes() -> Result<(), CallerUnverified> {
    for field in 0..5 {
        let mut inspector = FakeInspector::normal();
        let mut changed = snapshot(20, 10);
        match field {
            0 => changed.identity.start = NativeStartIdentity::LinuxTicks(99999),
            1 => changed.parent_pid = 1,
            2 => changed.identity.uid = 502,
            3 => changed.gid = 21,
            _ => changed.identity.boot_id = "87654321-1234-1234-1234-123456789abc".into(),
        }
        inspector.change = Some((20, changed));
        let caller = verify_local(peer(), &inspector, &managed(&[]))?;
        assert!(!caller.verified(), "field {field}");
    }
    Ok(())
}

#[test]
fn nested_roots_choose_deepest_and_intersect_restrictions() -> Result<(), CallerUnverified> {
    let mut outer = root(10, "outer");
    outer.restrictions = Restrictions {
        oneshot: true,
        capabilities: Some(["ask".into(), "send".into()].into()),
        read_only: false,
    };
    let mut inner = root(20, "inner");
    inner.restrictions.capabilities = Some(["send".into(), "inbox".into()].into());
    let roots = [outer, inner];
    let mut caller = verify_local(peer(), &FakeInspector::normal(), &managed(&roots))?;
    assert!(matches!(caller.principal(), Principal::Unit { unit_id, .. } if unit_id == "inner"));
    assert!(caller.restrictions().oneshot);
    assert_eq!(
        caller.restrictions().capabilities,
        Some(["send".into()].into())
    );
    caller.narrow(&CallerHints::default());
    assert!(caller.restrictions().oneshot);
    Ok(())
}

#[test]
fn peer_itself_can_be_an_adopted_root() -> Result<(), CallerUnverified> {
    let roots = [root(30, "adopted")];
    let caller = verify_local(peer(), &FakeInspector::normal(), &managed(&roots))?;
    assert!(matches!(caller.principal(), Principal::Unit { unit_id, .. } if unit_id == "adopted"));
    Ok(())
}

#[test]
fn hints_never_promote_or_change_unit_and_clearing_keeps_ancestry() -> Result<(), CallerUnverified>
{
    let roots = [root(20, "unit-a")];
    let inspector = FakeInspector::normal();
    let mut caller = verify_local(peer(), &inspector, &managed(&roots))?;
    caller.narrow(&CallerHints::default());
    assert!(matches!(caller.principal(), Principal::Unit { unit_id, .. } if unit_id == "unit-a"));
    caller.narrow(&CallerHints {
        unit_id: Some("forged".into()),
        ..CallerHints::default()
    });
    assert!(!caller.verified());
    assert!(caller.revalidate(&inspector, &managed(&[])).is_err());
    let mut external = verify_local(peer(), &inspector, &managed(&[]))?;
    external.narrow(&CallerHints {
        unit_id: Some("unit-a".into()),
        ..CallerHints::default()
    });
    assert!(!external.verified());
    let mut unit = verify_local(peer(), &inspector, &managed(&roots))?;
    unit.narrow(&CallerHints {
        launch_id: Some("forged".into()),
        ..CallerHints::default()
    });
    assert!(!unit.verified());
    Ok(())
}

#[test]
fn disappearing_or_changed_launch_never_promotes_connection() -> Result<(), CallerUnverified> {
    let roots = [root(20, "unit-a")];
    let inspector = FakeInspector::normal();
    let mut caller = verify_local(peer(), &inspector, &managed(&roots))?;
    assert!(caller.revalidate(&inspector, &managed(&[])).is_err());
    assert!(!caller.verified());
    assert!(caller.revalidate(&inspector, &managed(&roots)).is_err());
    let mut caller = verify_local(peer(), &inspector, &managed(&roots))?;
    let mut changed = roots.clone();
    changed[0].launch_id = "replacement".into();
    assert!(caller.revalidate(&inspector, &managed(&changed)).is_err());
    let mut caller = verify_local(peer(), &inspector, &managed(&roots))?;
    let mut disappeared = FakeInspector::normal();
    disappeared.processes.remove(&20);
    assert!(caller.revalidate(&disappeared, &managed(&roots)).is_err());
    Ok(())
}

#[test]
fn mutation_checks_original_peer_start_and_parent() -> Result<(), CallerUnverified> {
    let original = FakeInspector::normal();
    for change in 0..3 {
        let mut caller = verify_local(peer(), &original, &managed(&[]))?;
        let mut inspector = FakeInspector::normal();
        match change {
            0 => {
                inspector.processes.remove(&30);
            }
            1 => {
                inspector.processes.insert(
                    30,
                    ProcessSnapshot {
                        identity: ProcessIdentity {
                            start: NativeStartIdentity::LinuxTicks(99999),
                            ..snapshot(30, 20).identity
                        },
                        ..snapshot(30, 20)
                    },
                );
            }
            _ => {
                inspector.processes.insert(30, snapshot(30, 1));
            }
        }
        assert!(caller.revalidate(&inspector, &managed(&[])).is_err());
    }
    Ok(())
}

#[test]
fn privileged_connection_is_single_request() -> Result<(), CallerUnverified> {
    let inspector = FakeInspector::normal();
    let mut caller = verify_local(peer(), &inspector, &managed(&[]))?;
    caller.admit_privileged_mutation(&inspector, &managed(&[]))?;
    assert!(
        caller
            .admit_privileged_mutation(&inspector, &managed(&[]))
            .is_err()
    );
    assert!(!caller.verified());
    Ok(())
}

#[test]
fn stale_root_pid_conflicting_records_and_wrong_owner_fail_closed() -> Result<(), CallerUnverified>
{
    let inspector = FakeInspector::normal();
    let mut stale = root(20, "unit-a");
    stale.process.start = NativeStartIdentity::LinuxTicks(1);
    assert!(!verify_local(peer(), &inspector, &managed(&[stale]))?.verified());
    assert!(
        !verify_local(
            peer(),
            &inspector,
            &managed(&[root(20, "unit-a"), root(20, "unit-b")])
        )?
        .verified()
    );
    assert!(
        verify_local(
            PeerCredentials { uid: 502, ..peer() },
            &inspector,
            &managed(&[])
        )
        .is_err()
    );
    assert!(
        !verify_local(
            PeerCredentials { gid: 21, ..peer() },
            &inspector,
            &managed(&[])
        )?
        .verified()
    );
    Ok(())
}

#[test]
fn known_detached_descendant_remains_managed() -> Result<(), CallerUnverified> {
    let mut inspector = FakeInspector::normal();
    inspector.processes.insert(30, snapshot(30, 1));
    let mut tracked = root(20, "unit-a");
    tracked.known_descendants.push(snapshot(30, 1).identity);
    let roots = [tracked];
    let mut caller = verify_local(peer(), &inspector, &managed(&roots))?;
    assert!(matches!(caller.principal(), Principal::Unit { .. }));
    inspector.processes.remove(&20);
    assert!(caller.revalidate(&inspector, &managed(&roots)).is_err());
    assert!(!verify_local(peer(), &inspector, &managed(&roots))?.verified());
    Ok(())
}

#[test]
fn policy_and_hint_restrictions_only_tighten() -> Result<(), CallerUnverified> {
    let mut roots = [root(20, "unit-a")];
    let inspector = FakeInspector::normal();
    let mut caller = verify_local(peer(), &inspector, &managed(&roots))?;
    caller.narrow(&CallerHints {
        restrictions: Restrictions {
            oneshot: true,
            ..Restrictions::default()
        },
        ..CallerHints::default()
    });
    roots[0].restrictions.read_only = true;
    caller.revalidate(&inspector, &managed(&roots))?;
    assert!(caller.restrictions().read_only);
    assert!(caller.restrictions().oneshot);
    roots[0].restrictions.read_only = false;
    caller.revalidate(&inspector, &managed(&roots))?;
    assert!(caller.restrictions().read_only);
    Ok(())
}

#[test]
fn loops_depth_and_non_init_parent_zero_are_incomplete() -> Result<(), CallerUnverified> {
    for parent in [0, 30] {
        let mut inspector = FakeInspector::normal();
        inspector.processes.insert(10, snapshot(10, parent));
        assert!(!verify_local(peer(), &inspector, &managed(&[]))?.verified());
    }
    let mut inspector = FakeInspector::normal();
    for pid in 2..=70 {
        inspector.processes.insert(pid, snapshot(pid, pid - 1));
    }
    let deep = PeerCredentials {
        pid: Some(70),
        ..peer()
    };
    let caller = verify_local(deep, &inspector, &managed(&[]))?;
    assert!(!caller.verified());
    assert_eq!(caller.evidence()?.ancestry.len(), MAX_ANCESTRY_DEPTH);
    Ok(())
}

#[test]
fn parent_start_after_child_and_foreign_boot_are_incomplete() -> Result<(), CallerUnverified> {
    for foreign_boot in [false, true] {
        let mut inspector = FakeInspector::normal();
        let mut parent = snapshot(10, 1);
        if foreign_boot {
            parent.identity.boot_id = "87654321-1234-1234-1234-123456789abc".into();
        } else {
            parent.identity.start = NativeStartIdentity::LinuxTicks(9000);
        }
        inspector.processes.insert(10, parent);
        assert!(!verify_local(peer(), &inspector, &managed(&[]))?.verified());
    }
    Ok(())
}

#[test]
fn macos_microseconds_are_part_of_start_identity() -> Result<(), CallerUnverified> {
    let mut inspector = FakeInspector::normal();
    for snapshot in inspector.processes.values_mut() {
        snapshot.identity.start = NativeStartIdentity::MacOs {
            seconds: 100,
            microseconds: u64::from(snapshot.identity.pid),
        };
    }
    let mut changed = snapshot(30, 20);
    changed.identity.start = NativeStartIdentity::MacOs {
        seconds: 100,
        microseconds: 31,
    };
    inspector.change = Some((30, changed));
    assert!(!verify_local(peer(), &inspector, &managed(&[]))?.verified());
    Ok(())
}

#[test]
fn system_ssh_daemon_and_helpers_refuse_privileged_and_unit_identity()
-> Result<(), CallerUnverified> {
    for executable in [
        "/usr/sbin/sshd",
        "/sbin/sshd",
        "/usr/libexec/sshd-session",
        "/usr/libexec/sshd-auth",
        "/usr/lib/openssh/sshd-session",
        "/usr/libexec/openssh/sshd-auth",
        "/usr/lib/ssh/sshd-auth",
        "/usr/sbin/sshd (deleted)",
        "/usr/libexec/sshd-session (deleted)",
        "/usr/libexec/openssh/sshd-auth (deleted)",
    ] {
        let mut inspector = FakeInspector::normal();
        let mut ancestor = snapshot(10, 1);
        ancestor.executable = Some(executable.into());
        inspector.processes.insert(10, ancestor);
        for roots in [vec![], vec![root(20, "unit-a")]] {
            let managed = managed(&roots);
            let mut caller = verify_local(peer(), &inspector, &managed)?;
            assert_eq!(caller.evidence()?.coverage, Coverage::Complete);
            assert!(!caller.verified(), "{executable}");
            assert!(caller.restrictions().read_only);
            assert!(
                caller
                    .admit_privileged_mutation(&inspector, &managed)
                    .is_err()
            );
        }
    }
    Ok(())
}

#[test]
fn non_system_ssh_names_do_not_match() -> Result<(), CallerUnverified> {
    for executable in [
        "/tmp/sshd",
        "/tmp/sshd-session",
        "/tmp/sshd-auth",
        "/usr/sbin/sshd-other",
        "/usr/libexec/custom/sshd-session",
    ] {
        let mut inspector = FakeInspector::normal();
        let mut ancestor = snapshot(10, 1);
        ancestor.executable = Some(executable.into());
        inspector.processes.insert(10, ancestor);
        let caller = verify_local(peer(), &inspector, &managed(&[]))?;
        assert!(
            matches!(caller.principal(), Principal::External { .. }),
            "{executable}"
        );
    }
    Ok(())
}

#[test]
fn unreadable_ancestor_executable_is_incomplete() -> Result<(), CallerUnverified> {
    for roots in [vec![], vec![root(20, "unit-a")]] {
        let mut inspector = FakeInspector::normal();
        inspector.denied = Some(10);
        let caller = verify_local(peer(), &inspector, &managed(&roots))?;
        assert_eq!(caller.evidence()?.coverage, Coverage::Incomplete);
        assert!(!caller.verified());
        let mut inspector = FakeInspector::normal();
        let mut ancestor = snapshot(10, 1);
        ancestor.executable = None;
        inspector.processes.insert(10, ancestor);
        let caller = verify_local(peer(), &inspector, &managed(&roots))?;
        assert_eq!(caller.evidence()?.coverage, Coverage::Incomplete);
        assert!(!caller.verified());
    }
    Ok(())
}

#[test]
fn unavailable_executable_requires_exact_recorded_root() -> Result<(), CallerUnverified> {
    let mut inspector = FakeInspector::normal();
    inspector
        .processes
        .get_mut(&20)
        .ok_or(CallerUnverified)?
        .executable = None;
    let mut caller = verify_local(peer(), &inspector, &managed(&[root(20, "unit-a")]))?;
    assert!(matches!(caller.principal(), Principal::Unit { unit_id, .. } if unit_id == "unit-a"));
    assert_eq!(caller.evidence()?.coverage, Coverage::Complete);
    assert_eq!(caller.evidence()?.unavailable_executables.len(), 1);
    caller.admit_privileged_mutation(&inspector, &managed(&[root(20, "unit-a")]))?;
    for field in ["start", "boot", "uid", "pid", "unit", "launch", "detached"] {
        let mut wrong = root(20, "unit-a");
        match field {
            "start" => wrong.process.start = NativeStartIdentity::LinuxTicks(2001),
            "boot" => wrong.process.boot_id = "other-boot".into(),
            "uid" => wrong.process.uid += 1,
            "pid" => wrong.process.pid += 1,
            "unit" => wrong.unit_id.clear(),
            "launch" => wrong.launch_id.clear(),
            "detached" => {
                wrong.known_descendants.push(wrong.process.clone());
                wrong.process = snapshot(10, 1).identity;
            }
            _ => unreachable!(),
        }
        assert!(
            !verify_local(peer(), &inspector, &managed(&[wrong]))?.verified(),
            "{field}"
        );
    }
    let unowned = verify_local(peer(), &inspector, &managed(&[]))?;
    assert!(!unowned.verified());
    assert_eq!(unowned.evidence()?.coverage, Coverage::Incomplete);
    assert_eq!(
        unowned.unverified_reason(),
        Some("caller executable evidence unavailable outside verified recorded ownership")
    );
    assert!(caller.revalidate(&inspector, &managed(&[])).is_err());
    Ok(())
}

#[test]
fn unreadable_ssh_ancestry_never_uses_recorded_root_exception() -> Result<(), CallerUnverified> {
    for pid in [10, 20, 30] {
        for command in ["sshd", "sshd-session", "sshd-auth"] {
            for roots in [vec![], vec![root(20, "unit-a")], vec![root(pid, "unit-a")]] {
                let mut inspector = FakeInspector::normal();
                inspector
                    .processes
                    .get_mut(&pid)
                    .ok_or(CallerUnverified)?
                    .executable = None;
                inspector.commands.insert(pid, command.into());
                let caller = verify_local(peer(), &inspector, &managed(&roots))?;
                assert!(!caller.verified(), "{pid} {command}");
                assert_eq!(caller.evidence()?.coverage, Coverage::Incomplete);
                assert!(caller.unverified_reason().is_some());
            }
        }
    }
    Ok(())
}

#[test]
fn unavailable_root_revalidation_keeps_ancestry_and_ssh_fences() -> Result<(), CallerUnverified> {
    let mut inspector = FakeInspector::normal();
    inspector
        .processes
        .get_mut(&20)
        .ok_or(CallerUnverified)?
        .executable = None;
    let roots = [root(20, "unit-a")];
    let scope = managed(&roots);
    for field in ["parent", "start", "ssh", "ancestor", "command"] {
        let mut caller = verify_local(peer(), &inspector, &scope)?;
        assert!(caller.verified());
        let mut changed = FakeInspector::normal();
        changed
            .processes
            .get_mut(&20)
            .ok_or(CallerUnverified)?
            .executable = None;
        match field {
            "parent" => {
                changed
                    .processes
                    .get_mut(&20)
                    .ok_or(CallerUnverified)?
                    .parent_pid = 1
            }
            "start" => {
                changed
                    .processes
                    .get_mut(&20)
                    .ok_or(CallerUnverified)?
                    .identity
                    .start = NativeStartIdentity::LinuxTicks(2001)
            }
            "ssh" => {
                changed
                    .processes
                    .get_mut(&10)
                    .ok_or(CallerUnverified)?
                    .executable = Some("/usr/sbin/sshd".into())
            }
            "ancestor" => {
                changed
                    .processes
                    .get_mut(&10)
                    .ok_or(CallerUnverified)?
                    .executable = None
            }
            "command" => {
                changed.commands.insert(20, "sshd-session".into());
            }
            _ => unreachable!(),
        }
        assert!(caller.revalidate(&changed, &scope).is_err(), "{field}");
    }
    let mut changed = FakeInspector::normal();
    changed
        .processes
        .get_mut(&20)
        .ok_or(CallerUnverified)?
        .executable = None;
    changed.command_change = Some((20, "sshd".into()));
    assert!(!verify_local(peer(), &changed, &scope)?.verified());
    Ok(())
}

#[test]
fn executable_changes_invalidate_sample_and_existing_connection() -> Result<(), CallerUnverified> {
    let mut inspector = FakeInspector::normal();
    let mut ancestor = snapshot(10, 1);
    ancestor.executable = Some("/usr/sbin/sshd".into());
    inspector.change = Some((10, ancestor.clone()));
    assert_eq!(
        verify_local(peer(), &inspector, &managed(&[]))?
            .evidence()?
            .coverage,
        Coverage::Incomplete
    );
    let mut caller = verify_local(peer(), &FakeInspector::normal(), &managed(&[]))?;
    inspector.change = None;
    inspector.processes.insert(10, ancestor);
    assert!(caller.revalidate(&inspector, &managed(&[])).is_err());
    Ok(())
}

#[test]
fn root_login_continues_to_pid_one_without_full_inspection() -> Result<(), CallerUnverified> {
    let mut inspector = FakeInspector::normal();
    let mut boundary = snapshot(10, 1);
    boundary.identity.uid = 0;
    #[cfg(target_os = "linux")]
    {
        boundary.executable = None;
    }
    inspector.processes.insert(10, boundary);
    inspector.commands.insert(10, "login".into());
    inspector.full_denied = Some(10);
    let mut caller = verify_local(peer(), &inspector, &managed(&[]))?;
    assert!(matches!(caller.principal(), Principal::External { .. }));
    assert_eq!(caller.evidence()?.ancestry.len(), 2);
    assert_eq!(
        caller
            .evidence()?
            .boundary
            .as_ref()
            .map(|value| value.identity.pid),
        Some(1)
    );
    assert!(inspector.reads.borrow().contains_key(&1));
    caller.admit_privileged_mutation(&inspector, &managed(&[]))?;
    Ok(())
}

#[test]
fn root_ssh_boundary_and_helpers_are_unverified() -> Result<(), CallerUnverified> {
    for command in ["sshd", "sshd-session", "sshd-auth"] {
        let mut inspector = FakeInspector::normal();
        let mut boundary = snapshot(10, 1);
        boundary.identity.uid = 0;
        inspector.processes.insert(10, boundary);
        inspector.commands.insert(10, command.into());
        inspector.full_denied = Some(10);
        let mut caller = verify_local(peer(), &inspector, &managed(&[root(20, "unit-a")]))?;
        assert_eq!(caller.evidence()?.coverage, Coverage::Complete);
        assert!(!caller.verified());
        assert!(caller.restrictions().read_only);
        assert!(
            caller
                .admit_privileged_mutation(&inspector, &managed(&[]))
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn unreadable_boundary_is_incomplete() -> Result<(), CallerUnverified> {
    let mut inspector = FakeInspector::normal();
    let mut boundary = snapshot(10, 1);
    boundary.identity.uid = 0;
    inspector.processes.insert(10, boundary);
    inspector.denied = Some(10);
    let caller = verify_local(peer(), &inspector, &managed(&[]))?;
    assert_eq!(caller.evidence()?.coverage, Coverage::Incomplete);
    assert!(!caller.verified());
    Ok(())
}

#[test]
fn pid_one_is_boundary_even_in_same_account() -> Result<(), CallerUnverified> {
    let mut inspector = FakeInspector::normal();
    inspector.full_denied = Some(1);
    let caller = verify_local(peer(), &inspector, &managed(&[]))?;
    assert!(caller.verified());
    assert_eq!(caller.evidence()?.coverage, Coverage::Complete);
    assert_eq!(
        caller
            .evidence()?
            .boundary
            .as_ref()
            .map(|value| value.identity.pid),
        Some(1)
    );
    assert_eq!(caller.evidence()?.ancestry.len(), 3);
    Ok(())
}

#[test]
fn same_account_command_name_does_not_replace_executable_proof() -> Result<(), CallerUnverified> {
    let mut inspector = FakeInspector::normal();
    inspector.commands.insert(10, "sshd".into());
    let caller = verify_local(peer(), &inspector, &managed(&[]))?;
    assert!(caller.verified());
    inspector.full_denied = Some(10);
    assert!(!verify_local(peer(), &inspector, &managed(&[]))?.verified());
    Ok(())
}

#[test]
fn boundary_changes_invalidate_sample_and_connection() -> Result<(), CallerUnverified> {
    for field in 0..2 {
        let mut inspector = FakeInspector::normal();
        let mut boundary = snapshot(10, 1);
        boundary.identity.uid = 0;
        inspector.processes.insert(10, boundary.clone());
        let mut caller = verify_local(peer(), &inspector, &managed(&[]))?;
        match field {
            0 => boundary.identity.uid = 502,
            _ => boundary.parent_pid = 2,
        }
        inspector.processes.insert(10, boundary.clone());
        assert!(caller.revalidate(&inspector, &managed(&[])).is_err());
        inspector = FakeInspector::normal();
        let mut original = snapshot(10, 1);
        original.identity.uid = 0;
        inspector.processes.insert(10, original);
        inspector.change = Some((10, boundary));
        inspector.change_after = 1;
        let caller = verify_local(peer(), &inspector, &managed(&[]))?;
        assert_eq!(caller.evidence()?.coverage, Coverage::Incomplete);
        assert!(!caller.verified());
    }
    Ok(())
}

#[test]
fn sudo_between_caller_and_managed_root_remains_unit() -> Result<(), CallerUnverified> {
    let mut inspector = FakeInspector::normal();
    inspector
        .processes
        .get_mut(&20)
        .ok_or(CallerUnverified)?
        .identity
        .uid = 0;
    inspector.commands.insert(20, "sudo".into());
    inspector.full_denied = Some(20);
    let caller = verify_local(peer(), &inspector, &managed(&[root(10, "unit-a")]))?;
    assert!(matches!(caller.principal(), Principal::Unit {unit_id, ..} if unit_id == "unit-a"));
    assert_eq!(caller.evidence()?.coverage, Coverage::Complete);
    assert_eq!(caller.evidence()?.other_accounts.len(), 1);
    Ok(())
}

#[test]
fn other_account_command_changes_invalidate_evidence() -> Result<(), CallerUnverified> {
    let mut inspector = FakeInspector::normal();
    inspector
        .processes
        .get_mut(&20)
        .ok_or(CallerUnverified)?
        .identity
        .uid = 0;
    inspector.command_change = Some((20, "changed".into()));
    let caller = verify_local(peer(), &inspector, &managed(&[]))?;
    assert_eq!(caller.evidence()?.coverage, Coverage::Incomplete);
    assert!(!caller.verified());
    Ok(())
}

#[test]
fn other_account_system_executable_detects_ssh_with_generic_command() -> Result<(), CallerUnverified>
{
    let mut inspector = FakeInspector::normal();
    let ancestor = inspector.processes.get_mut(&20).ok_or(CallerUnverified)?;
    ancestor.identity.uid = 0;
    ancestor.executable = Some("/usr/libexec/sshd-session".into());
    let caller = verify_local(peer(), &inspector, &managed(&[]))?;
    assert_eq!(caller.evidence()?.coverage, Coverage::Complete);
    assert!(!caller.verified());
    Ok(())
}

#[test]
fn changed_account_root_refuses_fresh_connections() -> Result<(), CallerUnverified> {
    for outer in [false, true] {
        for denied in [false, true] {
            let mut inspector = FakeInspector::normal();
            inspector
                .processes
                .get_mut(&20)
                .ok_or(CallerUnverified)?
                .identity
                .uid = 0;
            inspector.commands.insert(20, "sudo".into());
            inspector.full_denied = denied.then_some(20);
            let mut inner = root(20, "inner");
            inner.restrictions.oneshot = true;
            inner.restrictions.capabilities = Some(BTreeSet::new());
            let mut roots = vec![inner];
            if outer {
                roots.push(root(10, "outer"));
            }
            let managed = managed(&roots);
            let mut caller = verify_local(peer(), &inspector, &managed)?;
            assert_eq!(caller.evidence()?.coverage, Coverage::Complete);
            assert!(matches!(caller.principal(), Principal::Unverified { .. }));
            assert!(caller.restrictions().oneshot);
            assert_eq!(caller.restrictions().capabilities, Some(BTreeSet::new()));
            assert!(
                caller
                    .admit_privileged_mutation(&inspector, &managed)
                    .is_err()
            );
        }
    }
    Ok(())
}

#[test]
fn tracked_pid_identity_collision_refuses_fresh_connections() -> Result<(), CallerUnverified> {
    for foreign in [false, true] {
        let mut inspector = FakeInspector::normal();
        let mut tracked = root(10, "tracked");
        tracked.known_descendants.push(snapshot(20, 10).identity);
        let changed = inspector.processes.get_mut(&20).ok_or(CallerUnverified)?;
        if foreign {
            changed.identity.uid = 0;
        } else {
            changed.identity.start = NativeStartIdentity::LinuxTicks(2001);
        }
        let roots = [tracked];
        let managed = managed(&roots);
        let mut caller = verify_local(peer(), &inspector, &managed)?;
        assert!(!caller.verified());
        assert!(
            caller
                .admit_privileged_mutation(&inspector, &managed)
                .is_err()
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn macos_missing_or_relative_public_executable_is_incomplete() -> Result<(), CallerUnverified> {
    for pid in [1, 10, 20] {
        for path in ["", "relative/login"] {
            let mut inspector = FakeInspector::normal();
            let ancestor = inspector.processes.get_mut(&pid).ok_or(CallerUnverified)?;
            ancestor.identity.uid = 0;
            ancestor.executable = Some(path.into());
            inspector.commands.insert(pid, "login".into());
            inspector.full_denied = Some(pid);
            let mut caller = verify_local(peer(), &inspector, &managed(&[]))?;
            assert_eq!(caller.evidence()?.coverage, Coverage::Incomplete);
            assert!(!caller.verified());
            assert!(
                caller
                    .admit_privileged_mutation(&inspector, &managed(&[]))
                    .is_err()
            );
        }
    }
    Ok(())
}

fn socket_fixture() -> io::Result<std::path::PathBuf> {
    if std::env::var_os("AIRSHIP_TEST_NO_SERVICES").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return Err(io::Error::other(
            "socket test requires contained identity harness",
        ));
    }
    let home = std::path::PathBuf::from(
        std::env::var_os("AIRSHIP_HOME").ok_or_else(|| io::Error::other("missing fixture home"))?,
    );
    if std::fs::read(home.join("identity-contained"))? != b"socket admission" {
        return Err(io::Error::other(
            "socket test requires contained identity harness",
        ));
    }
    Ok(home.join("peer.sock"))
}

#[test]
#[ignore = "requires contained xtask test-identity harness"]
fn native_socket_child() -> io::Result<()> {
    use std::io::{Read, Write};
    let mut stream = std::os::unix::net::UnixStream::connect(socket_fixture()?)?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    let own = crate::host::process::NativeProcessInspector.inspect(std::process::id())?;
    let start = match own.identity.start {
        NativeStartIdentity::LinuxTicks(ticks) => format!("{ticks}"),
        NativeStartIdentity::MacOs {
            seconds,
            microseconds,
        } => format!("{seconds}:{microseconds}"),
    };
    writeln!(
        stream,
        "{} {} {} {} {}",
        own.identity.pid, own.identity.uid, own.gid, own.identity.boot_id, start
    )?;
    let mut done = [0];
    stream.read_exact(&mut done)?;
    if done != [1] {
        return Err(io::Error::other("invalid socket test completion"));
    }
    Ok(())
}

struct SocketChild(std::process::Child);

impl Drop for SocketChild {
    fn drop(&mut self) {
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires contained xtask test-identity harness"]
fn native_socket_admission() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{BufRead, Write};
    use std::os::unix::net::UnixListener;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let socket = socket_fixture()?;
    let listener = UnixListener::bind(&socket)?;
    listener.set_nonblocking(true)?;
    let mut child = SocketChild(
        Command::new(std::env::current_exe()?)
            .args([
                "--ignored",
                "--exact",
                "identity::tests::native_socket_child",
                "--nocapture",
            ])
            .stdin(Stdio::null())
            .spawn()?,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let (mut stream, _) = loop {
        match listener.accept() {
            Ok(value) => break value,
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(error.into()),
        }
    };
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()?;
    let peer = {
        let _entered = runtime.enter();
        let cloned = stream.try_clone()?;
        cloned.set_nonblocking(true)?;
        let native = tokio::net::UnixStream::from_std(cloned)?;
        PeerCredentials::from_stream(&native)?
    };
    stream.set_nonblocking(false)?;
    let inspector = crate::host::process::NativeProcessInspector;
    let snapshot = inspector.inspect(child.0.id())?;
    assert_eq!(peer.pid, Some(child.0.id()));
    assert_eq!(peer.uid, snapshot.identity.uid);
    assert_eq!(peer.gid, snapshot.gid);
    let start = match snapshot.identity.start {
        NativeStartIdentity::LinuxTicks(ticks) => format!("{ticks}"),
        NativeStartIdentity::MacOs {
            seconds,
            microseconds,
        } => format!("{seconds}:{microseconds}"),
    };
    let mut child_record = String::new();
    std::io::BufReader::new(&stream).read_line(&mut child_record)?;
    assert_eq!(
        child_record,
        format!(
            "{} {} {} {} {}\n",
            child.0.id(),
            peer.uid,
            peer.gid,
            snapshot.identity.boot_id,
            start
        )
    );
    let roots = [ManagedRoot {
        process: snapshot.identity.clone(),
        unit_id: "socket-unit".into(),
        launch_id: "socket-launch".into(),
        restrictions: Restrictions {
            oneshot: true,
            ..Restrictions::default()
        },
        known_descendants: Vec::new(),
    }];
    for managed_case in [false, true] {
        let managed = ManagedRoots {
            origin_host: "fixture",
            owner_uid: peer.uid,
            roots: if managed_case { &roots } else { &[] },
        };
        let mut caller = verify_local(peer, &inspector, &managed)?;
        assert_eq!(caller.evidence()?.coverage, Coverage::Complete);
        assert_eq!(caller.evidence()?.ancestry.first(), Some(&snapshot));
        if managed_case {
            assert!(
                matches!(caller.principal(), Principal::Unit { unit_id, .. } if unit_id == "socket-unit")
            );
            assert!(caller.restrictions().oneshot);
        } else {
            assert!(matches!(caller.principal(), Principal::External { .. }));
        }
        caller.admit_privileged_mutation(&inspector, &managed)?;
        let mut absent = verify_local(PeerCredentials { pid: None, ..peer }, &inspector, &managed)?;
        assert!(!absent.verified());
        assert!(
            absent
                .admit_privileged_mutation(&inspector, &managed)
                .is_err()
        );
    }
    stream.write_all(&[1])?;
    assert!(child.0.wait()?.success());
    std::fs::write(
        socket.with_extension("receipt"),
        b"kernel peer admission verified",
    )?;
    std::fs::remove_file(socket)?;
    Ok(())
}

fn helper_root() -> HelperRoot {
    HelperRoot {
        job_id: "job-fixture".into(),
        process: snapshot(20, 10).identity,
        restrictions: Restrictions::default(),
        active: true,
        scope: CallbackScope {
            framework_label: "fixture".into(),
            served: Some(ServedUnit {
                origin_host: None,
                unit_id: "unit-a".into(),
                launch_id: "launch-unit-a".into(),
                parent: Some("immutable-parent".into()),
            }),
        },
    }
}
#[test]
fn helper_scope_is_kernel_bound_and_exhaustive() -> Result<(), Box<dyn std::error::Error>> {
    use crate::operations::authorize_callback;
    use airship_protocol::{CommandId, ipc::Invocation};
    let inspector = FakeInspector::normal();
    let helper = helper_root();
    let caller = verify_local_with_helpers(
        peer(),
        &inspector,
        &managed(&[]),
        std::slice::from_ref(&helper),
    )?;
    assert!(matches!(caller.principal(),Principal::Helper {job_id} if job_id=="job-fixture"));
    let allowed = [
        CommandId::Status,
        CommandId::Ls,
        CommandId::Show,
        CommandId::Whoami,
        CommandId::Guide,
        CommandId::Transcript,
        CommandId::DecisionsLs,
        CommandId::DecisionsGet,
        CommandId::Ask,
    ];
    for command in CommandId::ALL {
        let invocation = Invocation {
            command: *command,
            arguments: Default::default(),
            options: Default::default(),
        };
        assert_eq!(
            authorize_callback(&caller, &invocation, None).is_ok(),
            allowed.contains(command),
            "{}",
            command.wire()
        );
    }
    let mut send = Invocation {
        command: CommandId::Send,
        arguments: serde_json::json!({"queue":true})
            .as_object()
            .ok_or("arguments")?
            .clone(),
        options: Default::default(),
    };
    assert!(authorize_callback(&caller, &send, Some("unit-a")).is_ok());
    assert!(authorize_callback(&caller, &send, Some("unit-b")).is_err());
    send.arguments.clear();
    assert!(authorize_callback(&caller, &send, Some("unit-a")).is_err());
    let mut revoked = helper.clone();
    revoked.active = false;
    let mut caller = verify_local_with_helpers(
        peer(),
        &inspector,
        &managed(&[]),
        std::slice::from_ref(&helper),
    )?;
    assert!(
        caller
            .revalidate_with_helpers(&inspector, &managed(&[]), std::slice::from_ref(&revoked))
            .is_err()
    );
    assert!(!verify_local_with_helpers(peer(), &inspector, &managed(&[]), &[revoked])?.verified());
    for restriction in [
        Restrictions {
            oneshot: true,
            ..Default::default()
        },
        Restrictions {
            capabilities: Some(["ask".into()].into()),
            ..Default::default()
        },
        Restrictions {
            capabilities: Some(["inbox".into()].into()),
            ..Default::default()
        },
        Restrictions {
            read_only: true,
            ..Default::default()
        },
    ] {
        let restricted = HelperRoot {
            restrictions: restriction,
            ..helper.clone()
        };
        let caller = verify_local_with_helpers(peer(), &inspector, &managed(&[]), &[restricted])?;
        assert!(
            authorize_callback(
                &caller,
                &Invocation {
                    command: CommandId::Ask,
                    arguments: Default::default(),
                    options: Default::default()
                },
                None
            )
            .is_err()
        );
    }
    let mut caller = verify_local_with_helpers(peer(), &inspector, &managed(&[]), &[helper])?;
    caller.narrow(&CallerHints {
        unit_id: Some("forged".into()),
        ..Default::default()
    });
    assert!(!caller.verified());
    Ok(())
}
#[test]
fn runners_keep_unit_launch_step_and_session() -> Result<(), Box<dyn std::error::Error>> {
    use crate::operations::{RunnerRoute, RunnerStep, authorize_runner};
    let inspector = FakeInspector::normal();
    let caller = verify_local(peer(), &inspector, &managed(&[root(20, "unit-a")]))?;
    let step = RunnerStep {
        unit_id: "unit-a".into(),
        launch_id: "launch-unit-a".into(),
        key: "agent-step".into(),
        session_id: "native-session".into(),
        unfinished: true,
        provider: Some("fixture".into()),
    };
    for route in [
        RunnerRoute::Exec { key: "agent-step" },
        RunnerRoute::Rehydrate,
        RunnerRoute::Finish { key: "agent-step" },
        RunnerRoute::Dependency { key: "agent-step" },
        RunnerRoute::ProviderStep {
            key: "agent-step",
            provider: "fixture",
        },
    ] {
        assert_eq!(
            authorize_runner(&caller, &step, "unit-a", route)?.session_id,
            "native-session"
        );
        assert!(authorize_runner(&caller, &step, "unit-b", route).is_err());
        assert!(
            authorize_runner(
                &caller,
                &RunnerStep {
                    launch_id: "stale".into(),
                    ..step.clone()
                },
                "unit-a",
                route
            )
            .is_err()
        );
        assert!(
            authorize_runner(
                &caller,
                &RunnerStep {
                    unfinished: false,
                    ..step.clone()
                },
                "unit-a",
                route
            )
            .is_err()
        );
    }
    assert!(
        authorize_runner(&caller, &step, "unit-a", RunnerRoute::Exec { key: "other" }).is_err()
    );
    assert!(
        authorize_runner(
            &caller,
            &step,
            "unit-a",
            RunnerRoute::ProviderStep {
                key: "agent-step",
                provider: "other"
            }
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn fan_out_copy_reverifies_local_callers_and_keeps_restrictions() -> Result<(), CallerUnverified> {
    let inspector = FakeInspector::normal();
    let mut origin = verify_local(peer(), &inspector, &managed(&[]))?;
    origin.narrow(&CallerHints {
        restrictions: Restrictions {
            read_only: true,
            ..Default::default()
        },
        ..Default::default()
    });
    let copy = origin
        .fan_out_copy(&inspector, &managed(&[]), &[])
        .map_err(|_| CallerUnverified)?;
    assert!(copy.verified());
    assert_eq!(copy.principal(), origin.principal());
    assert!(copy.restrictions().read_only);
    let roots = [root(20, "unit-a")];
    assert_eq!(
        origin.fan_out_copy(&inspector, &managed(&roots), &[]).err(),
        Some(FanOutRefusal::Changed)
    );
    Ok(())
}

#[test]
fn fan_out_copy_refuses_onward_forwarding_for_delegated_callers()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::{
        paths::Paths,
        transport::{DelegatedCaller, Enrollment, ServiceIdentity, TrustStore},
    };
    use airship_protocol::{
        CommandId,
        ipc::{
            CallerBinding, ChannelBinding, DelegatedPrincipal, DelegatedRequest,
            DelegatedRestrictions, Invocation, ProcessStart, RequestKey, TargetScope,
        },
    };
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    struct Fixture(std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let fixture = Fixture(std::env::temp_dir().join(format!(
        "airship-fan-out-{}",
        crate::operations::random_hex(12)?
    )));
    std::fs::DirBuilder::new().mode(0o700).create(&fixture.0)?;
    let uid = std::fs::metadata(&fixture.0)?.uid();
    let a = ServiceIdentity::generate(
        &Paths::resolve(&fixture.0.join("a"), uid)?,
        "box-a",
        "generation-a",
    )?;
    let b = ServiceIdentity::generate(
        &Paths::resolve(&fixture.0.join("b"), uid)?,
        "box-b",
        "generation-b",
    )?;
    let trust = TrustStore::new(&b);
    trust.enroll(Enrollment {
        endpoint: a.endpoint().clone(),
        certificate: a.certificate(),
    })?;
    let authority = trust.lease(&b, &a.endpoint().identity)?;
    let mut request = DelegatedRequest {
        binding: ChannelBinding {
            origin: a.endpoint().clone(),
            destination: b.endpoint().clone(),
            connection_id: "a".repeat(32),
            minor: 0,
        },
        sequence: 1,
        scope: TargetScope {
            host: "box-b".into(),
            unit: None,
        },
        remaining_ms: 5000,
        hop_count: 1,
        caller: CallerBinding {
            principal: DelegatedPrincipal::External {
                origin_host: "box-a".into(),
                boot_id: "fixture-boot".into(),
                pid: 20,
                uid,
                start: ProcessStart::Linux { ticks: 1 },
            },
            restrictions: DelegatedRestrictions::default(),
            evidence_digest: "b".repeat(64),
            policy_revision: 0,
        },
        request_key: RequestKey {
            random: "c".repeat(32),
            issued_at: 1,
        },
        invocation: Invocation {
            command: CommandId::MoveCheck,
            arguments: serde_json::Map::from_iter([
                ("target".into(), serde_json::json!("box-b:unit")),
                ("to".into(), serde_json::json!("all")),
            ]),
            options: Default::default(),
        },
        body: None,
        request_hash: String::new(),
    };
    request.request_hash = crate::transport::request_hash(&request)?;
    let delegated = DelegatedCaller::for_test(
        request,
        authority,
        std::time::Instant::now() + std::time::Duration::from_secs(5),
    );
    let caller = verify_delegate(&delegated, &Restrictions::default())?;
    assert!(caller.verified());
    assert!(caller.evidence().is_err());
    let inspector = FakeInspector::normal();
    assert_eq!(
        caller.fan_out_copy(&inspector, &managed(&[]), &[]).err(),
        Some(FanOutRefusal::Onward)
    );
    Ok(())
}

#[test]
fn delegated_helper_reads_keep_remote_served_attribution() -> Result<(), Box<dyn std::error::Error>>
{
    use crate::{
        operations::authorize_callback,
        paths::Paths,
        transport::{DelegatedCaller, Enrollment, ServiceIdentity, TrustStore},
    };
    use airship_protocol::{
        CommandId,
        ipc::{
            ChannelBinding, DelegatedPrincipal, DelegatedRequest, Invocation, RequestKey,
            TargetScope,
        },
    };
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    struct Fixture(std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let fixture = Fixture(std::env::temp_dir().join(format!(
        "delegated-helper-{}",
        crate::operations::random_hex(12)?
    )));
    std::fs::DirBuilder::new().mode(0o700).create(&fixture.0)?;
    let uid = std::fs::metadata(&fixture.0)?.uid();
    let helper_host = ServiceIdentity::generate(
        &Paths::resolve(&fixture.0.join("helper"), uid)?,
        "test-host",
        "generation-helper",
    )?;
    let mut root = helper_root();
    root.scope.served.as_mut().ok_or("served unit")?.origin_host = Some("served-host".into());
    root.restrictions.read_only = true;
    root.restrictions.oneshot = true;
    let local = verify_local_with_helpers(
        peer(),
        &FakeInspector::normal(),
        &managed(&[]),
        std::slice::from_ref(&root),
    )?;
    let reads = [
        CommandId::Status,
        CommandId::Ls,
        CommandId::Show,
        CommandId::Whoami,
        CommandId::Guide,
        CommandId::Transcript,
        CommandId::DecisionsLs,
        CommandId::DecisionsGet,
    ];
    for host in ["served-host", "third-host"] {
        let destination = ServiceIdentity::generate(
            &Paths::resolve(&fixture.0.join(host), uid)?,
            host,
            "generation-destination",
        )?;
        let trust = TrustStore::new(&destination);
        trust.enroll(Enrollment {
            endpoint: helper_host.endpoint().clone(),
            certificate: helper_host.certificate(),
        })?;
        let authority = trust.lease(&destination, &helper_host.endpoint().identity)?;
        let mut request = DelegatedRequest {
            binding: ChannelBinding {
                origin: helper_host.endpoint().clone(),
                destination: destination.endpoint().clone(),
                connection_id: "a".repeat(32),
                minor: 0,
            },
            sequence: 1,
            scope: TargetScope {
                host: host.into(),
                unit: None,
            },
            remaining_ms: 5000,
            hop_count: 1,
            caller: local.delegation_binding("test-host", 4)?,
            request_key: RequestKey {
                random: "c".repeat(32),
                issued_at: 1,
            },
            invocation: Invocation {
                command: CommandId::Status,
                arguments: Default::default(),
                options: Default::default(),
            },
            body: None,
            request_hash: String::new(),
        };
        let verify = |request| {
            verify_delegate(
                &DelegatedCaller::for_test(
                    request,
                    authority.clone(),
                    std::time::Instant::now() + std::time::Duration::from_secs(5),
                ),
                &Restrictions::default(),
            )
        };
        let mut caller = verify(request.clone())?;
        assert_eq!(caller.origin_host, "test-host");
        assert!(matches!(caller.principal(), Principal::Helper { .. }));
        assert_eq!(caller.callback_scope(), Some(&root.scope));
        assert!(caller.restrictions().read_only && caller.restrictions().oneshot);
        assert!(caller.delegated_served_unit().is_err());
        assert!(caller.delegation_binding(host, 4).is_err());
        for command in CommandId::ALL {
            let mut invocation = Invocation {
                command: *command,
                arguments: Default::default(),
                options: Default::default(),
            };
            invocation
                .arguments
                .insert("queue".into(), serde_json::json!(true));
            assert_eq!(
                authorize_callback(&caller, &invocation, Some("unit-a")).is_ok(),
                reads.contains(command),
                "{}",
                command.wire()
            );
            invocation
                .arguments
                .insert("operator".into(), serde_json::json!(true));
            assert!(authorize_callback(&caller, &invocation, Some("unit-a")).is_err());
        }
        for field in [
            "helper_origin",
            "served_origin",
            "unit",
            "launch",
            "allowed",
        ] {
            let mut forged = request.clone();
            let DelegatedPrincipal::Helper {
                origin_host,
                served_unit: Some(served),
                allowed,
                ..
            } = &mut forged.caller.principal
            else {
                return Err("helper binding missing".into());
            };
            match field {
                "helper_origin" => *origin_host = "served-host".into(),
                "served_origin" => served.origin_host.clear(),
                "unit" => served.unit_id.clear(),
                "launch" => served.launch_id.clear(),
                _ => {
                    allowed.insert(CommandId::Send.wire().into());
                }
            }
            assert!(verify(forged).is_err(), "{field}");
        }
        let DelegatedPrincipal::Helper { allowed, .. } = &mut request.caller.principal else {
            return Err("helper binding missing".into());
        };
        allowed.remove(CommandId::Status.wire());
        let narrowed = verify(request.clone())?;
        assert!(authorize_callback(&narrowed, &request.invocation, None).is_err());
        trust.revoke(&helper_host.endpoint().identity)?;
        assert!(
            caller
                .revalidate(&FakeInspector::normal(), &managed(&[]))
                .is_err()
        );
        assert!(authorize_callback(&caller, &request.invocation, None).is_err());
    }
    Ok(())
}

#[test]
fn delegated_unit_metadata_requires_current_origin_launch_and_preserves_restrictions()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::{
        paths::Paths,
        transport::{DelegatedCaller, Enrollment, ServiceIdentity, TrustStore},
    };
    use airship_protocol::{
        CommandId,
        ipc::{
            ChannelBinding, DelegatedPrincipal, DelegatedRequest, Invocation, RequestKey,
            TargetScope,
        },
    };
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    struct Fixture(std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let fixture = Fixture(std::env::temp_dir().join(format!(
        "delegated-unit-{}",
        crate::operations::random_hex(12)?
    )));
    std::fs::DirBuilder::new().mode(0o700).create(&fixture.0)?;
    let uid = std::fs::metadata(&fixture.0)?.uid();
    let a = ServiceIdentity::generate(
        &Paths::resolve(&fixture.0.join("a"), uid)?,
        "test-host",
        "generation-a",
    )?;
    let b = ServiceIdentity::generate(
        &Paths::resolve(&fixture.0.join("b"), uid)?,
        "destination",
        "generation-b",
    )?;
    let trust = TrustStore::new(&b);
    trust.enroll(Enrollment {
        endpoint: a.endpoint().clone(),
        certificate: a.certificate(),
    })?;
    let authority = trust.lease(&b, &a.endpoint().identity)?;
    let inspector = FakeInspector::normal();
    let mut roots = [root(20, "unit-a")];
    roots[0].restrictions = Restrictions {
        capabilities: Some(["ask".into(), "inbox".into()].into()),
        oneshot: true,
        read_only: false,
    };
    let mut origin = verify_local(peer(), &inspector, &managed(&roots))?;
    let served = ServedUnit {
        origin_host: Some("test-host".into()),
        unit_id: "unit-a".into(),
        launch_id: "launch-unit-a".into(),
        parent: Some("parent-a".into()),
    };
    for field in ["host", "unit", "launch"] {
        let mut forged = served.clone();
        match field {
            "host" => forged.origin_host = Some("foreign".into()),
            "unit" => forged.unit_id = "unknown".into(),
            _ => forged.launch_id = "stale".into(),
        }
        assert!(origin.bind_served_unit(forged).is_err());
    }
    origin.bind_served_unit(served.clone())?;
    let request = DelegatedRequest {
        binding: ChannelBinding {
            origin: a.endpoint().clone(),
            destination: b.endpoint().clone(),
            connection_id: "a".repeat(32),
            minor: 0,
        },
        sequence: 1,
        scope: TargetScope {
            host: "destination".into(),
            unit: None,
        },
        remaining_ms: 5000,
        hop_count: 1,
        caller: origin.delegation_binding("test-host", 4)?,
        request_key: RequestKey {
            random: "c".repeat(32),
            issued_at: 1,
        },
        invocation: Invocation {
            command: CommandId::Start,
            arguments: Default::default(),
            options: Default::default(),
        },
        body: None,
        request_hash: String::new(),
    };
    let destination_restrictions = Restrictions {
        capabilities: Some(["inbox".into()].into()),
        read_only: true,
        oneshot: false,
    };
    let verified = verify_delegate(
        &DelegatedCaller::for_test(
            request.clone(),
            authority.clone(),
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        ),
        &destination_restrictions,
    )?;
    assert_eq!(verified.delegated_served_unit()?, &served);
    assert_eq!(
        verified.restrictions().capabilities,
        destination_restrictions.capabilities
    );
    assert!(verified.restrictions().oneshot && verified.restrictions().read_only);
    for field in ["host", "unit", "launch"] {
        let mut forged = request.clone();
        let DelegatedPrincipal::Unit {
            served_unit: Some(served),
            ..
        } = &mut forged.caller.principal
        else {
            return Err("served identity missing".into());
        };
        match field {
            "host" => served.origin_host = "foreign".into(),
            "unit" => served.unit_id = "unknown".into(),
            _ => served.launch_id = "stale".into(),
        }
        assert!(
            verify_delegate(
                &DelegatedCaller::for_test(
                    forged,
                    authority.clone(),
                    std::time::Instant::now() + std::time::Duration::from_secs(5)
                ),
                &Restrictions::default()
            )
            .is_err()
        );
    }
    assert!(
        verify_delegate(
            &DelegatedCaller::for_test(request, authority, std::time::Instant::now()),
            &Restrictions::default()
        )
        .is_err()
    );
    for stale in [false, true] {
        let mut caller = verify_local(peer(), &inspector, &managed(&roots))?;
        caller.bind_served_unit(served.clone())?;
        let mut current = roots.to_vec();
        if stale {
            current[0].launch_id = "replacement".into();
        } else {
            current.clear();
        }
        assert!(caller.revalidate(&inspector, &managed(&current)).is_err());
        assert!(caller.delegation_binding("test-host", 4).is_err());
    }
    trust.revoke(&a.endpoint().identity)?;
    assert!(verified.delegated_served_unit().is_err());
    Ok(())
}
