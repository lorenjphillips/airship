mod inventory;
mod maintenance;
mod offline;
pub(crate) mod records;
pub use offline::{abort, apply, status};
pub mod selector;

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Blocker {
    pub reason: &'static str,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WriterEntrypoint {
    pub category: &'static str,
    pub required_action: &'static str,
    pub absence_verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SchedulerEntry {
    pub backend: String,
    pub label: Option<String>,
    pub path: Option<String>,
    pub recorded_digest: Option<String>,
    pub ownership_verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub path: String,
    pub bytes: u64,
    pub mode: u32,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UnitReference {
    pub name: String,
    pub session_id: Option<String>,
    pub recorded_pane_pid: Option<u32>,
    pub stop_verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MaintenancePlan {
    pub writer_entrypoints: Vec<WriterEntrypoint>,
    pub owned_schedulers: Vec<SchedulerEntry>,
    pub units: Vec<UnitReference>,
    pub authoritative_json: Vec<Record>,
    pub process_evidence: Vec<maintenance::ProcessEvidence>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Check {
    pub eligible: bool,
    pub blockers: Vec<Blocker>,
    pub plan: MaintenancePlan,
}

impl Check {
    fn block(&mut self, reason: &'static str, source: impl Into<String>) {
        let blocker = Blocker {
            reason,
            source: source.into(),
        };
        if !self.blockers.contains(&blocker) {
            self.blockers.push(blocker);
        }
    }
}

pub fn check(home: &Path, owner_uid: u32) -> Check {
    let mut report = inventory_check(home, owner_uid);
    maintenance::inspect(owner_uid, &mut report);
    report.eligible = report.blockers.is_empty();
    report
}

fn inventory_check(home: &Path, owner_uid: u32) -> Check {
    let categories = [
        (
            "managed_runtimes",
            "stop managed units without deleting their state; verify all runtime processes terminated",
        ),
        (
            "scheduler",
            "disable or remove unchanged owned legacy schedules through tracked installation maintenance",
        ),
        (
            "cli",
            "prevent new legacy CLI admission and drain already loaded CLI processes",
        ),
        (
            "runtime_hooks",
            "verify pinned hook executable paths and termination of loaded hook processes",
        ),
        (
            "statusline",
            "verify pinned StatusLine executable paths and termination of loaded collectors",
        ),
        (
            "tick",
            "verify termination of scheduled and manually started tick processes",
        ),
        (
            "clear",
            "verify termination of clear helpers, including paused processes",
        ),
        (
            "sign_in",
            "verify termination of sign-in helpers, including paused processes",
        ),
        (
            "adopt",
            "verify termination of adoption helpers, including paused processes",
        ),
        (
            "move",
            "resolve active moves and verify termination of all move drivers and helpers",
        ),
        (
            "app",
            "quit the app and prevent new legacy app CLI mutations",
        ),
        (
            "framework_callbacks",
            "drain framework callbacks and prevent new legacy callback admission",
        ),
        (
            "remote_callers",
            "prevent new legacy remote mutations and drain in-flight remote CLI processes",
        ),
    ];
    let mut report = Check {
        eligible: false,
        blockers: Vec::new(),
        plan: MaintenancePlan {
            writer_entrypoints: categories
                .into_iter()
                .map(|(category, required_action)| WriterEntrypoint {
                    category,
                    required_action,
                    absence_verified: false,
                })
                .collect(),
            owned_schedulers: Vec::new(),
            units: Vec::new(),
            authoritative_json: Vec::new(),
            process_evidence: Vec::new(),
        },
    };
    for (category, _) in categories {
        report.block("writer_absence_unverified", category);
    }
    inventory::inspect(home, owner_uid, &mut report);
    if serde_json::to_vec(&report.plan).map_or(true, |bytes| bytes.len() > 256 * 1024) {
        report.block("migration_journal_limit", "manifest");
    }
    if let Err(issue) = records::prepare(home, home, owner_uid, &report.plan.authoritative_json) {
        report.block(issue.reason, issue.source);
    }
    report
        .blockers
        .sort_by(|left, right| (&left.source, left.reason).cmp(&(&right.source, right.reason)));
    report
}

#[cfg(test)]
mod tests;
