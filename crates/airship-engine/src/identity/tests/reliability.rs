use super::*;

#[test]
fn recycled_pids_of_dead_launches_never_refuse_an_external_caller() -> Result<(), CallerUnverified>
{
    let inspector = FakeInspector::normal();
    let mut roots = Vec::new();
    for pid in [1, 10, 20, 30] {
        let mut earlier = root(pid, &format!("closed-{pid}"));
        earlier.process.start = NativeStartIdentity::LinuxTicks(7);
        earlier.launch_id.clear();
        let mut rebooted = root(pid, &format!("rebooted-{pid}"));
        rebooted.process.boot_id = "87654321-1234-1234-1234-123456789abc".into();
        let mut member = root(999, &format!("member-{pid}"));
        member.known_descendants.push(earlier.process.clone());
        member.known_descendants.push(rebooted.process.clone());
        roots.extend([earlier, rebooted, member]);
    }
    let scope = managed(&roots);
    let mut caller = verify_local(peer(), &inspector, &scope)?;
    assert!(matches!(caller.principal(), Principal::External { .. }));
    assert_eq!(caller.restrictions(), &Restrictions::default());
    caller.admit_privileged_mutation(&inspector, &scope)?;
    let mut login = FakeInspector::normal();
    login
        .processes
        .get_mut(&20)
        .ok_or(CallerUnverified)?
        .identity
        .uid = 0;
    login.commands.insert(20, "login".into());
    let caller = verify_local(peer(), &login, &scope)?;
    assert!(matches!(caller.principal(), Principal::External { .. }));
    login.full_denied = Some(20);
    let caller = verify_local(peer(), &login, &scope)?;
    assert_eq!(caller.refusal(), Some(Refusal::ManagedLaunch));
    let previous: Vec<_> = roots
        .iter()
        .filter(|root| root.unit_id.starts_with("rebooted"))
        .cloned()
        .collect();
    let caller = verify_local(peer(), &login, &managed(&previous))?;
    assert!(matches!(caller.principal(), Principal::External { .. }));
    Ok(())
}

#[test]
fn live_unit_stays_a_unit_beside_recycled_records() -> Result<(), CallerUnverified> {
    let inspector = FakeInspector::normal();
    let mut stale = root(30, "closed");
    stale.process.start = NativeStartIdentity::LinuxTicks(7);
    let mut restricted = root(20, "unit-a");
    restricted.restrictions.read_only = true;
    let roots = [stale, restricted];
    let scope = managed(&roots);
    let mut caller = verify_local(peer(), &inspector, &scope)?;
    assert!(matches!(caller.principal(), Principal::Unit { unit_id, .. } if unit_id == "unit-a"));
    assert!(caller.restrictions().read_only);
    caller.revalidate(&inspector, &scope)?;
    let mut escaped = FakeInspector::normal();
    escaped.processes.insert(30, snapshot(30, 1));
    assert!(caller.revalidate(&escaped, &scope).is_err());
    assert_eq!(caller.refusal(), Some(Refusal::Changed));
    assert!(!caller.verified());
    Ok(())
}

#[test]
fn external_caller_survives_a_parent_that_exits() -> Result<(), CallerUnverified> {
    let scope_roots = [root(999, "elsewhere")];
    let scope = managed(&scope_roots);
    let mut during = FakeInspector::normal();
    during.change = Some((30, snapshot(30, 1)));
    let caller = verify_local(peer(), &during, &scope)?;
    assert!(matches!(caller.principal(), Principal::External { .. }));
    assert_eq!(caller.evidence()?.ancestry.len(), 1);
    let mut caller = verify_local(peer(), &FakeInspector::normal(), &scope)?;
    assert_eq!(caller.evidence()?.ancestry.len(), 3);
    let mut after = FakeInspector::normal();
    after.processes.remove(&20);
    after.processes.insert(30, snapshot(30, 1));
    caller.revalidate(&after, &scope)?;
    let mut moved = FakeInspector::normal();
    moved
        .processes
        .get_mut(&10)
        .ok_or(CallerUnverified)?
        .executable = Some("/fixture/renamed-process".into());
    caller.revalidate(&moved, &scope)?;
    caller.admit_privileged_mutation(&after, &scope)?;
    assert!(caller.verified());
    assert_eq!(caller.unverified_reason(), None);
    Ok(())
}

#[test]
fn refusals_name_their_cause() -> Result<(), CallerUnverified> {
    let inspector = FakeInspector::normal();
    let absent = verify_local(
        PeerCredentials {
            pid: Some(99),
            ..peer()
        },
        &inspector,
        &managed(&[]),
    )?;
    assert_eq!(absent.refusal(), Some(Refusal::PeerUnavailable));
    let mut denied = FakeInspector::normal();
    denied.denied = Some(10);
    assert_eq!(
        verify_local(peer(), &denied, &managed(&[]))?.refusal(),
        Some(Refusal::AncestryUnreadable)
    );
    let mut remote = FakeInspector::normal();
    remote
        .processes
        .get_mut(&10)
        .ok_or(CallerUnverified)?
        .executable = Some("/usr/sbin/sshd".into());
    assert_eq!(
        verify_local(peer(), &remote, &managed(&[]))?.refusal(),
        Some(Refusal::RemoteLogin)
    );
    let mut closed = root(20, "unit-a");
    closed.launch_id.clear();
    assert_eq!(
        verify_local(peer(), &inspector, &managed(&[closed]))?.refusal(),
        Some(Refusal::ManagedLaunch)
    );
    let mut spent = verify_local(peer(), &inspector, &managed(&[]))?;
    assert_eq!(spent.refusal(), None);
    spent.admit_privileged_mutation(&inspector, &managed(&[]))?;
    assert!(
        spent
            .admit_privileged_mutation(&inspector, &managed(&[]))
            .is_err()
    );
    assert_eq!(spent.refusal(), Some(Refusal::Spent));
    let mut hinted = verify_local(peer(), &inspector, &managed(&[]))?;
    hinted.narrow(&CallerHints {
        unit_id: Some("unit-a".into()),
        ..Default::default()
    });
    assert_eq!(hinted.refusal(), Some(Refusal::Hints));
    for refusal in [
        Refusal::PeerUnavailable,
        Refusal::AncestryUnreadable,
        Refusal::RemoteLogin,
        Refusal::ManagedLaunch,
        Refusal::Changed,
        Refusal::Spent,
        Refusal::Hints,
    ] {
        assert!(refusal.message().contains(';'), "{refusal:?}");
    }
    Ok(())
}

#[test]
fn unavailable_executable_keeps_recorded_root_and_fences() -> Result<(), CallerUnverified> {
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
        let other = verify_local(peer(), &inspector, &managed(&[wrong]))?;
        match field {
            "start" | "boot" | "pid" => {
                assert!(
                    matches!(other.principal(), Principal::External { .. }),
                    "{field}"
                )
            }
            "detached" => assert!(
                matches!(other.principal(), Principal::Unit { unit_id, .. } if unit_id == "unit-a"),
                "{field}"
            ),
            _ => {
                assert!(!other.verified(), "{field}");
                assert_eq!(other.refusal(), Some(Refusal::ManagedLaunch), "{field}");
            }
        }
    }
    let unowned = verify_local(peer(), &inspector, &managed(&[]))?;
    assert!(matches!(unowned.principal(), Principal::External { .. }));
    assert_eq!(unowned.evidence()?.coverage, Coverage::Complete);
    assert_eq!(unowned.unverified_reason(), None);
    assert!(caller.revalidate(&inspector, &managed(&[])).is_err());
    assert_eq!(caller.refusal(), Some(Refusal::Changed));
    Ok(())
}

#[test]
fn tracked_pid_reuse_is_ignored_and_account_change_refuses() -> Result<(), CallerUnverified> {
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
        assert_eq!(caller.verified(), !foreign);
        assert_eq!(caller.refusal(), foreign.then_some(Refusal::ManagedLaunch));
        assert_eq!(
            matches!(caller.principal(), Principal::Unit { unit_id, .. } if unit_id == "tracked"),
            !foreign
        );
        assert_eq!(
            caller
                .admit_privileged_mutation(&inspector, &managed)
                .is_err(),
            foreign
        );
    }
    Ok(())
}

#[test]
fn disappearance_or_reuse_at_either_inspection_ends_verification() -> Result<(), CallerUnverified> {
    for after in [0, 1, 4] {
        let mut inspector = FakeInspector::normal();
        let mut caller = verify_local(peer(), &inspector, &managed(&[]))?;
        let mut lookup = PeerLookup::new(Some(caller.evidence()?));
        let mut scope = managed(&[]);
        scope.lookup = Some(&lookup);
        inspector.reads.borrow_mut().clear();
        let mut reused = snapshot(30, 20);
        reused.identity.start = NativeStartIdentity::LinuxTicks(4000);
        inspector.change = Some((30, reused));
        inspector.change_after = after;
        inspector.missing = Some((30, after));
        if after == 4 {
            assert!(caller.admit_with_helpers(&inspector, &scope, &[]).is_err());
        } else {
            caller = verify_local(peer(), &inspector, &scope)?;
        }
        assert_eq!(caller.refusal(), Some(Refusal::PeerUnavailable));
        assert!(!lookup.retry());
    }
    Ok(())
}
