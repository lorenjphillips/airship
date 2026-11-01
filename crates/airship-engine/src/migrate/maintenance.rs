use super::{Check, SchedulerEntry};
use crate::{
    host::process::{NativeProcessInspector, ProcessInspector},
    install::manager::{Backend, OwnedDefinition},
};
use serde::Serialize;
use std::{io, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProcessEvidence {
    pub unit: String,
    pub pid: u32,
    pub state: &'static str,
    pub executable: Option<PathBuf>,
    pub boot_id: Option<String>,
    pub native_start: Option<String>,
}

trait Schedules {
    fn ownership(&self, entry: &SchedulerEntry, uid: u32) -> io::Result<()>;
}

struct NativeSchedules;

impl Schedules for NativeSchedules {
    fn ownership(&self, entry: &SchedulerEntry, uid: u32) -> io::Result<()> {
        let backend = match entry.backend.as_str() {
            "launchd" => Backend::Launchd,
            "systemd" => Backend::Systemd,
            _ => return Err(io::Error::other("scheduler backend cannot be inspected")),
        };
        OwnedDefinition {
            path: entry
                .path
                .as_ref()
                .ok_or_else(|| io::Error::other("missing definition path"))?
                .into(),
            label: entry
                .label
                .clone()
                .ok_or_else(|| io::Error::other("missing scheduler label"))?,
            digest: entry
                .recorded_digest
                .clone()
                .ok_or_else(|| io::Error::other("missing definition digest"))?,
            uid,
            backend,
        }
        .validate()
    }
}

pub(super) fn inspect(uid: u32, report: &mut Check) {
    inspect_with(uid, report, &NativeProcessInspector, &NativeSchedules);
}

fn inspect_with(
    uid: u32,
    report: &mut Check,
    processes: &dyn ProcessInspector,
    schedules: &dyn Schedules,
) {
    let units = report.plan.units.clone();
    for unit in units {
        let Some(pid) = unit.recorded_pane_pid else {
            report.block("unit_process_identity_missing", unit.name);
            continue;
        };
        let mut evidence = ProcessEvidence {
            unit: unit.name.clone(),
            pid,
            state: "unverified",
            executable: None,
            boot_id: None,
            native_start: None,
        };
        match processes.inspect(pid) {
            Ok(snapshot) => {
                evidence.state = if snapshot.identity.uid == uid {
                    "live_or_paused"
                } else {
                    "pid_reused_by_other_account"
                };
                evidence.executable = snapshot.executable;
                evidence.boot_id = Some(snapshot.identity.boot_id);
                evidence.native_start = Some(format!("{:?}", snapshot.identity.start));
                report.block("recorded_process_present", &unit.name);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                evidence.state = "recorded_pid_absent";
                report.block("unit_process_tree_unverified", &unit.name);
            }
            Err(_) => report.block("unit_process_inspection_unavailable", &unit.name),
        }
        report.plan.process_evidence.push(evidence);
    }
    for index in 0..report.plan.owned_schedulers.len() {
        let entry = &mut report.plan.owned_schedulers[index];
        entry.ownership_verified = schedules.ownership(entry, uid).is_ok();
        let source = entry.label.clone().unwrap_or_else(|| entry.backend.clone());
        report.block("scheduler_loaded_state_unverified", source);
    }
    for (reason, source) in [
        ("process_inventory_unavailable", "loaded_and_paused_helpers"),
        (
            "legacy_admission_fence_unavailable",
            "cli_app_and_remote_callers",
        ),
        (
            "pinned_hook_paths_unverified",
            "runtime_hooks_and_statusline",
        ),
    ] {
        report.block(reason, source);
    }
    report
        .blockers
        .sort_by(|a, b| (&a.source, a.reason).cmp(&(&b.source, b.reason)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::process::{
        BoundaryProcess, NativeStartIdentity, ProcessIdentity, ProcessSnapshot,
    };

    struct Processes(bool);
    impl ProcessInspector for Processes {
        fn inspect(&self, pid: u32) -> io::Result<ProcessSnapshot> {
            if !self.0 {
                return Err(io::ErrorKind::NotFound.into());
            }
            Ok(ProcessSnapshot {
                identity: ProcessIdentity {
                    boot_id: "fixture-boot".into(),
                    pid,
                    start: NativeStartIdentity::LinuxTicks(1),
                    uid: 123,
                },
                parent_pid: 1,
                gid: 123,
                executable: Some("/fixture/runtime".into()),
            })
        }
        fn inspect_boundary(&self, _: u32) -> io::Result<BoundaryProcess> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
    struct Manager;
    impl Schedules for Manager {
        fn ownership(&self, _: &SchedulerEntry, _: u32) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn partial_host_observations_never_establish_offline_admission() {
        for live in [false, true] {
            let mut report = super::super::inventory_check(std::path::Path::new("relative"), 123);
            report.plan.units.push(super::super::UnitReference {
                name: "sample".into(),
                session_id: Some("kept".into()),
                recorded_pane_pid: Some(42),
                stop_verified: false,
            });
            report.plan.owned_schedulers.push(SchedulerEntry {
                backend: "systemd".into(),
                label: Some("fixture.timer".into()),
                path: None,
                recorded_digest: None,
                ownership_verified: false,
            });
            inspect_with(123, &mut report, &Processes(live), &Manager);
            assert_eq!(
                report.plan.process_evidence[0].state,
                if live {
                    "live_or_paused"
                } else {
                    "recorded_pid_absent"
                }
            );
            assert!(report.plan.owned_schedulers[0].ownership_verified);
            assert!(!report.plan.units[0].stop_verified);
            assert!(
                report
                    .blockers
                    .iter()
                    .any(|b| b.reason == "scheduler_loaded_state_unverified")
            );
            assert!(
                report
                    .blockers
                    .iter()
                    .any(|b| b.reason == "legacy_admission_fence_unavailable")
            );
            assert!(!report.eligible);
        }
    }
}
