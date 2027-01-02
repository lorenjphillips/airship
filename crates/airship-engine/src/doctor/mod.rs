pub mod power;
pub mod probe;
pub mod proposals;
pub mod ssh;
pub mod versions;

use airship_protocol::public::ErrorRecord;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Pass,
    Info,
    Warn,
    Wait,
    Fail,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Check {
    pub id: String,
    pub area: String,
    pub level: Level,
    pub title: String,
    pub detail: String,
    pub remedy: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub operator_only: bool,
}

impl Check {
    pub fn new(id: &str, level: Level, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            area: id.split('.').next().unwrap_or(id).into(),
            level,
            title: title.into(),
            detail: String::new(),
            remedy: None,
            operator_only: false,
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    pub fn remedy(mut self, remedy: impl Into<String>) -> Self {
        if self.level != Level::Pass {
            self.remedy = Some(remedy.into());
        }
        self
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Report {
    pub verdict: String,
    pub checks: Vec<Check>,
}

impl Report {
    pub fn new(mut checks: Vec<Check>, strict: bool) -> Self {
        if strict {
            for check in &mut checks {
                if check.level == Level::Warn {
                    check.level = Level::Fail;
                }
            }
        }
        let verdict = if checks.iter().any(|c| c.level == Level::Fail) {
            "fail"
        } else if checks.iter().any(|c| c.level == Level::Wait) {
            "wait"
        } else if checks.iter().any(|c| c.level == Level::Warn) {
            "warn"
        } else {
            "ok"
        };
        Self {
            verdict: verdict.into(),
            checks,
        }
    }

    pub fn failure(data: &Value) -> Option<ErrorRecord> {
        if data["verdict"] != "fail" {
            return None;
        }
        let failed: Vec<_> = data["checks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|check| check["level"] == "fail")
            .collect();
        let mut error = crate::config::document::error(
            "requirement_missing",
            format!("doctor found {} problem(s)", failed.len()),
        );
        error.details =
            json!({"failed":failed.iter().map(|check| &check["id"]).collect::<Vec<_>>()});
        error.hint = failed
            .iter()
            .find_map(|check| check["remedy"].as_str().map(String::from));
        Some(error)
    }

    pub fn value(self) -> Result<Value, ErrorRecord> {
        serde_json::to_value(self).map_err(|_| {
            crate::config::document::error("internal", "health report serialization failed")
        })
    }
}

pub fn version_at_least(value: &str, required: (u64, u64)) -> bool {
    let value = value.trim().strip_prefix("tmux ").unwrap_or(value.trim());
    let mut parts = value.split('.');
    let major = parts.next().and_then(|v| v.parse::<u64>().ok());
    let minor = parts
        .next()
        .and_then(|v| v.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|v| v.parse::<u64>().ok());
    matches!((major, minor), (Some(major), Some(minor)) if (major, minor) >= required)
}

pub fn operation_totals(home: &std::path::Path, host: &str, uid: u32) -> Option<Check> {
    let id = "storage.operation_totals";
    match crate::storage::operation_totals_match(home, uid) {
        Ok(true) => None,
        Ok(false) => Some(
            Check::new(
                id,
                Level::Fail,
                "Stored operation totals differ from recorded operations",
            )
            .remedy(format!("Stop the service on {host}, then run airship repair operation-totals --operator locally on that host")),
        ),
        Err(crate::storage::Error::OperationTotalsPending) => Some(
            Check::new("storage.operation_totals_pending", Level::Fail, "Operation totals are not set up yet")
                .remedy(format!("Start the host service once on {host} to initialize operation totals")),
        ),
        Err(failure) => Some(
            Check::new(id, Level::Fail, "Operation totals could not be checked")
                .detail(failure.to_string()),
        ),
    }
}

pub fn clock(lag: bool, floor: u64, now: u64) -> Check {
    Check::new(
        "clock.lag",
        if lag { Level::Warn } else { Level::Pass },
        if lag {
            "Wall clock trails the persisted clock by more than five minutes"
        } else {
            "Wall clock is current"
        },
    )
    .detail(format!("lag_seconds: {}", floor.saturating_sub(now)))
    .remedy("check the system clock and time synchronization")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_precedence_and_strict_keep_info_read_only() {
        let rows = vec![
            Check::new("a", Level::Warn, "warning"),
            Check::new("b", Level::Info, "information"),
        ];
        assert_eq!(Report::new(rows.clone(), false).verdict, "warn");
        let report = Report::new(rows, true);
        assert_eq!(report.verdict, "fail");
        assert_eq!(report.checks[1].level, Level::Info);
        assert_eq!(
            Report::new(
                vec![
                    Check::new("a", Level::Wait, "waiting"),
                    Check::new("b", Level::Warn, "warning")
                ],
                false
            )
            .verdict,
            "wait"
        );
    }

    #[test]
    fn failing_envelope_retains_report_and_failed_ids() -> Result<(), ErrorRecord> {
        let report = Report::new(
            vec![
                Check::new("missing", Level::Fail, "Missing prerequisite")
                    .remedy("install prerequisite"),
            ],
            false,
        )
        .value()?;
        let failure = Report::failure(&report);
        assert_eq!(failure.as_ref().map(|e| e.kind.code()), Some(6));
        assert_eq!(
            failure.as_ref().map(|e| &e.details),
            Some(&json!({"failed":["missing"]}))
        );
        Ok(())
    }

    #[test]
    fn tmux_suffix_and_clock_lag_are_explicit() {
        assert!(version_at_least("tmux 3.2a\n", (3, 2)));
        assert!(version_at_least("tmux 4.0", (3, 2)));
        assert!(!version_at_least("tmux 3.1", (3, 2)));
        assert!(!version_at_least("unreadable", (3, 2)));
        assert_eq!(clock(true, 1000, 600).level, Level::Warn);
    }
}
