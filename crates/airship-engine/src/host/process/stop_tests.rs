use super::*;
use crate::host::process::NativeStartIdentity;
use std::cell::{Cell, RefCell};

fn process(value: u32, group: u32, session: u32) -> StopMember {
    StopMember {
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
    vanish: Option<(usize, u32)>,
    vanished: Cell<Option<u32>>,
    denied: Option<u32>,
    list_failure: Option<usize>,
    signals: RefCell<Vec<u32>>,
}

impl Tree {
    fn rows(&self) -> &[StopMember] {
        &self.passes[self.pass.get()]
    }

    fn confirm(&self, saved: &[StopMember], stop: bool) -> io::Result<bool> {
        confirm_current_tree(
            self,
            &process(10, 10, 10).process,
            stop.then_some(Duration::ZERO),
            saved,
            |_| Ok(()),
        )
    }
}

impl ProcessTable for Tree {
    fn list(&self, _uid: u32) -> io::Result<Vec<u32>> {
        if self.list_failure == Some(self.pass.get()) {
            return Err(Errno::ESRCH.into());
        }
        Ok(self.rows().iter().map(|row| row.process.pid).collect())
    }

    fn read(&self, value: u32) -> io::Result<Option<ProcessMetadata>> {
        if self.denied == Some(value) {
            return Err(Errno::EPERM.into());
        }
        if self.vanished.get() == Some(value) {
            return lookup(Err(Errno::ESRCH.into()), || Err(Errno::ESRCH));
        }
        Ok(self
            .rows()
            .iter()
            .find(|row| row.process.pid == value)
            .map(|row| ProcessMetadata {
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
        let row = self
            .rows()
            .iter()
            .find(|row| row.process.pid == value)
            .ok_or(Errno::ESRCH)?;
        Ok((
            Pid::from_raw(row.group as i32),
            Pid::from_raw(row.session as i32),
        ))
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
fn child_exits_during_lookup_and_a_late_survivor_restarts_confirmation() -> io::Result<()> {
    let root = process(10, 10, 10);
    let mut child = process(11, 11, 11);
    child.parent = 10;
    let survivor = process(12, 11, 11);
    let tree = Tree {
        passes: vec![
            vec![root.clone(), child.clone()],
            vec![child],
            vec![survivor],
            vec![],
            vec![],
        ],
        vanish: Some((1, 11)),
        ..Tree::default()
    };
    let mut evidence = Vec::new();
    assert!(confirm_current_tree(
        &tree,
        &root.process,
        Some(Duration::ZERO),
        &[],
        |members| {
            evidence = members.to_vec();
            Ok(())
        }
    )?);
    let mut signalled = tree.signals.into_inner();
    signalled.sort_unstable();
    assert_eq!(signalled, [10, 11, 12]);
    assert!(evidence.iter().any(|member| member.process.pid == 12));
    Ok(())
}

#[test]
fn two_complete_empty_passes_are_required_even_after_a_child_disappears() {
    let child = process(11, 10, 10);
    let tree = Tree {
        passes: vec![vec![child.clone()], vec![]],
        vanish: Some((0, 11)),
        list_failure: Some(1),
        ..Tree::default()
    };
    assert!(tree.confirm(&[child], true).is_err());
    assert!(tree.signals.into_inner().is_empty());
}

#[test]
fn passive_confirmation_finds_orphans_without_signalling() -> io::Result<()> {
    let saved = process(11, 11, 11);
    for orphan in [
        process(12, 12, 10),
        process(13, 11, 11),
        process(11, 14, 14),
    ] {
        let tree = Tree {
            passes: vec![vec![], vec![orphan]],
            ..Tree::default()
        };
        assert!(!tree.confirm(std::slice::from_ref(&saved), false)?);
        assert!(tree.signals.into_inner().is_empty());
    }
    let tree = Tree {
        passes: vec![vec![], vec![]],
        ..Tree::default()
    };
    assert!(tree.confirm(&[saved], false)?);
    Ok(())
}

#[test]
fn inaccessible_and_reused_pids_block_confirmation_and_signals() {
    let child = process(11, 10, 10);
    let mut reused = child.clone();
    reused.process.start = NativeStartIdentity::LinuxTicks(2);
    for tree in [
        Tree {
            passes: vec![vec![]],
            denied: Some(11),
            ..Tree::default()
        },
        Tree {
            passes: vec![vec![reused]],
            ..Tree::default()
        },
        Tree {
            passes: vec![vec![process(20, 10, 20)]],
            ..Tree::default()
        },
    ] {
        assert!(tree.confirm(std::slice::from_ref(&child), true).is_err());
        assert!(tree.signals.into_inner().is_empty());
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
    let tree = Tree {
        passes: vec![vec![root.clone(), process(11, 10, 10)]],
        ..Tree::default()
    };
    let result = confirm_current_tree(&tree, &root.process, Some(Duration::ZERO), &[], |_| {
        Err(Errno::ESRCH.into())
    });
    assert!(result.is_err());
    assert!(tree.signals.into_inner().is_empty());
}
