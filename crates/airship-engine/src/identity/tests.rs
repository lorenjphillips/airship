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
            executable: value.executable.is_absolute().then_some(value.executable),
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
        executable: "/usr/bin/test-process".into(),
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
        assert_eq!(caller.evidence().coverage, Coverage::Incomplete);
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
    assert_eq!(caller.evidence().ancestry.len(), MAX_ANCESTRY_DEPTH);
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
    ] {
        let mut inspector = FakeInspector::normal();
        let mut ancestor = snapshot(10, 1);
        ancestor.executable = executable.into();
        inspector.processes.insert(10, ancestor);
        for roots in [vec![], vec![root(20, "unit-a")]] {
            let managed = managed(&roots);
            let mut caller = verify_local(peer(), &inspector, &managed)?;
            assert_eq!(caller.evidence().coverage, Coverage::Complete);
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
        ancestor.executable = executable.into();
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
    let mut inspector = FakeInspector::normal();
    inspector.denied = Some(10);
    let caller = verify_local(peer(), &inspector, &managed(&[]))?;
    assert_eq!(caller.evidence().coverage, Coverage::Incomplete);
    assert!(!caller.verified());
    let mut inspector = FakeInspector::normal();
    let mut ancestor = snapshot(10, 1);
    ancestor.executable.clear();
    inspector.processes.insert(10, ancestor);
    assert_eq!(
        verify_local(peer(), &inspector, &managed(&[]))?
            .evidence()
            .coverage,
        Coverage::Incomplete
    );
    Ok(())
}

#[test]
fn executable_changes_invalidate_sample_and_existing_connection() -> Result<(), CallerUnverified> {
    let mut inspector = FakeInspector::normal();
    let mut ancestor = snapshot(10, 1);
    ancestor.executable = "/usr/sbin/sshd".into();
    inspector.change = Some((10, ancestor.clone()));
    assert_eq!(
        verify_local(peer(), &inspector, &managed(&[]))?
            .evidence()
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
    boundary.executable.clear();
    inspector.processes.insert(10, boundary);
    inspector.commands.insert(10, "login".into());
    inspector.full_denied = Some(10);
    let mut caller = verify_local(peer(), &inspector, &managed(&[]))?;
    assert!(matches!(caller.principal(), Principal::External { .. }));
    assert_eq!(caller.evidence().ancestry.len(), 2);
    assert_eq!(
        caller
            .evidence()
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
        assert_eq!(caller.evidence().coverage, Coverage::Complete);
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
    assert_eq!(caller.evidence().coverage, Coverage::Incomplete);
    assert!(!caller.verified());
    Ok(())
}

#[test]
fn pid_one_is_boundary_even_in_same_account() -> Result<(), CallerUnverified> {
    let mut inspector = FakeInspector::normal();
    inspector.full_denied = Some(1);
    let caller = verify_local(peer(), &inspector, &managed(&[]))?;
    assert!(caller.verified());
    assert_eq!(caller.evidence().coverage, Coverage::Complete);
    assert_eq!(
        caller
            .evidence()
            .boundary
            .as_ref()
            .map(|value| value.identity.pid),
        Some(1)
    );
    assert_eq!(caller.evidence().ancestry.len(), 3);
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
        assert_eq!(caller.evidence().coverage, Coverage::Incomplete);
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
    assert_eq!(caller.evidence().coverage, Coverage::Complete);
    assert_eq!(caller.evidence().other_accounts.len(), 1);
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
    assert_eq!(caller.evidence().coverage, Coverage::Incomplete);
    assert!(!caller.verified());
    Ok(())
}

#[test]
fn other_account_system_executable_detects_ssh_with_generic_command() -> Result<(), CallerUnverified>
{
    let mut inspector = FakeInspector::normal();
    let ancestor = inspector.processes.get_mut(&20).ok_or(CallerUnverified)?;
    ancestor.identity.uid = 0;
    ancestor.executable = "/usr/libexec/sshd-session".into();
    let caller = verify_local(peer(), &inspector, &managed(&[]))?;
    assert_eq!(caller.evidence().coverage, Coverage::Complete);
    assert!(!caller.verified());
    Ok(())
}
