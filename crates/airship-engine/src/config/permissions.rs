use airship_protocol::public::ErrorRecord;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Ask,
    Auto,
    Unattended,
}

impl Mode {
    pub fn parse(value: &str) -> Result<Self, ErrorRecord> {
        match value {
            "ask" => Ok(Self::Ask),
            "auto" => Ok(Self::Auto),
            "unattended" => Ok(Self::Unattended),
            _ => Err(super::document::error(
                "invalid_value",
                "invalid permission mode",
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Auto => "auto",
            Self::Unattended => "unattended",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "Asks first",
            Self::Auto => "Auto-review",
            Self::Unattended => "Full Access",
        }
    }

    pub fn effective(self, requested: Option<Self>) -> Result<Self, ErrorRecord> {
        if requested.is_some_and(|mode| mode > self) {
            return Err(super::document::error(
                "permissions_exceed_host",
                "requested permission mode exceeds host policy",
            ));
        }
        Ok(requested.unwrap_or(self))
    }
}

pub struct Change<'a> {
    pub host: &'a str,
    pub from: Mode,
    pub to: Mode,
    pub apply: Option<&'a str>,
    pub confirmation: Option<&'a str>,
    pub dry_run: bool,
}

impl Change<'_> {
    pub fn plan(
        &self,
        caller: &crate::identity::VerifiedCaller,
        units: &[PolicyUnit],
    ) -> Result<Value, ErrorRecord> {
        if !matches!(
            caller.principal(),
            crate::identity::Principal::External { .. }
        ) {
            return Err(super::document::error(
                "operator_only",
                "permission changes require an external caller",
            ));
        }
        self.external_plan(units)
    }

    pub(crate) fn external_plan(&self, units: &[PolicyUnit]) -> Result<Value, ErrorRecord> {
        if !super::valid_id(self.host) {
            return Err(super::document::error("invalid_value", "invalid host id"));
        }
        let apply = self.apply.unwrap_or(if self.to < self.from {
            "idle"
        } else {
            "next-restart"
        });
        if !["next-restart", "idle", "now"].contains(&apply) {
            return Err(super::document::error(
                "invalid_value",
                "invalid permission apply mode",
            ));
        }
        let phrase = format!("{} {}", self.to.name(), self.host);
        let undo = format!(
            "airship host set {} --permissions {}",
            self.host,
            self.from.name()
        );
        let affected: Vec<_> = units
            .iter()
            .filter(|unit| unit.mode != self.to)
            .map(|unit| unit.id.as_str())
            .collect();
        if !self.dry_run && self.to > self.from && self.confirmation != Some(phrase.as_str()) {
            let mut failure = super::document::error(
                "confirmation_required",
                format!(
                    "switching {} to {} needs confirmation",
                    self.host,
                    self.to.label()
                ),
            );
            failure.hint = Some(format!("add --confirm \"{phrase}\""));
            failure.details = json!({"from":self.from,"to":self.to,"phrase":phrase,"affected_units":affected,"explanation":self.explanation(),"undo":undo});
            return Err(failure);
        }
        let will_restart: Vec<_> = units
            .iter()
            .filter(|unit| {
                !unit.adopted_in_place && unit.mode != self.to && apply != "next-restart"
            })
            .map(|unit| unit.id.as_str())
            .collect();
        let unchanged: Vec<_> = units
            .iter()
            .filter(|unit| {
                !unit.adopted_in_place && (unit.mode == self.to || apply == "next-restart")
            })
            .map(|unit| unit.id.as_str())
            .collect();
        let skipped: Vec<_> = units
            .iter()
            .filter(|unit| unit.adopted_in_place)
            .map(|unit| json!({"unit":unit.id,"reason":"adopted in place"}))
            .collect();
        let mut plan = json!({"host":self.host,"from":self.from,"to":self.to,"apply":apply,"will_restart":will_restart,"unchanged":unchanged,"skipped":skipped,"undo":undo,"policy_stale":false});
        if self.dry_run {
            plan["affected_units"] = json!(affected);
        }
        Ok(plan)
    }

    fn explanation(&self) -> String {
        match self.to {
            Mode::Ask => format!(
                "new sessions on {} ask before commands outside their allowed working directory",
                self.host
            ),
            Mode::Auto => format!(
                "the runtime reviewer approves routine actions on {} and asks about risky ones",
                self.host
            ),
            Mode::Unattended => format!(
                "new sessions on {} run every command without asking and without a sandbox",
                self.host
            ),
        }
    }
}

pub struct PolicyUnit {
    pub id: String,
    pub mode: Mode,
    pub adopted_in_place: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        host::process::{
            BoundaryProcess, NativeStartIdentity, ProcessIdentity, ProcessInspector,
            ProcessSnapshot, PublicProcessIdentity,
        },
        identity::{self, ManagedRoot, ManagedRoots, PeerCredentials, Restrictions},
    };

    struct Inspector;
    impl ProcessInspector for Inspector {
        fn inspect(&self, pid: u32) -> std::io::Result<ProcessSnapshot> {
            Ok(ProcessSnapshot {
                identity: ProcessIdentity {
                    boot_id: "fixture-boot".into(),
                    pid,
                    start: NativeStartIdentity::LinuxTicks(u64::from(pid)),
                    uid: 1000,
                },
                parent_pid: if pid == 2 { 1 } else { 0 },
                gid: 1000,
                executable: "/fixture/process".into(),
            })
        }
        fn inspect_boundary(&self, pid: u32) -> std::io::Result<BoundaryProcess> {
            let process = self.inspect(pid)?;
            Ok(BoundaryProcess {
                identity: PublicProcessIdentity::from(&process.identity),
                parent_pid: process.parent_pid,
                command: "fixture-process".into(),
                executable: Some(process.executable),
            })
        }
    }

    #[test]
    fn verified_unit_is_refused_before_confirmation_and_dry_run()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = ManagedRoot {
            process: Inspector.inspect(2)?.identity,
            unit_id: "box-a:worker".into(),
            launch_id: "fixture-launch".into(),
            restrictions: Restrictions::default(),
            known_descendants: Vec::new(),
        };
        let roots = [root];
        let managed = ManagedRoots {
            origin_host: "box-a",
            owner_uid: 1000,
            roots: &roots,
        };
        let caller = identity::verify_local(
            PeerCredentials {
                uid: 1000,
                gid: 1000,
                pid: Some(2),
            },
            &Inspector,
            &managed,
        )
        .map_err(|_| std::io::Error::other("fixture caller verification failed"))?;
        assert!(matches!(
            caller.principal(),
            identity::Principal::Unit { .. }
        ));
        for dry_run in [false, true] {
            let change = Change {
                host: "box-a",
                from: Mode::Ask,
                to: Mode::Unattended,
                apply: None,
                confirmation: None,
                dry_run,
            };
            assert_eq!(
                change.plan(&caller, &[]).err().map(|e| e.code),
                Some("operator_only".into())
            );
        }
        Ok(())
    }

    #[test]
    fn confirmation_is_host_specific_and_only_required_when_loosening() {
        for from in [Mode::Ask, Mode::Auto, Mode::Unattended] {
            for to in [Mode::Ask, Mode::Auto, Mode::Unattended] {
                let phrase = format!("{} box-a", to.name());
                let mut change = Change {
                    host: "box-a",
                    from,
                    to,
                    apply: None,
                    confirmation: None,
                    dry_run: false,
                };
                let plan = change.external_plan(&[]);
                if to > from {
                    assert_eq!(
                        plan.err().map(|e| e.code),
                        Some("confirmation_required".into())
                    );
                    change.confirmation = Some("unattended box-b");
                    assert!(change.external_plan(&[]).is_err());
                    change.confirmation = Some(&phrase);
                    assert!(change.external_plan(&[]).is_ok());
                } else {
                    assert!(plan.is_ok());
                }
                change.dry_run = true;
                change.confirmation = None;
                assert!(change.external_plan(&[]).is_ok());
            }
        }
    }

    #[test]
    fn tightening_schedules_resumable_units_and_skips_adoptees() -> Result<(), ErrorRecord> {
        let change = Change {
            host: "box-a",
            from: Mode::Unattended,
            to: Mode::Ask,
            apply: None,
            confirmation: None,
            dry_run: false,
        };
        let units = [
            PolicyUnit {
                id: "box-a:worker".into(),
                mode: Mode::Unattended,
                adopted_in_place: false,
            },
            PolicyUnit {
                id: "box-a:adopted".into(),
                mode: Mode::Unattended,
                adopted_in_place: true,
            },
        ];
        let plan = change.external_plan(&units)?;
        assert_eq!(plan["apply"], "idle");
        assert_eq!(plan["will_restart"], json!(["box-a:worker"]));
        assert_eq!(plan["skipped"][0]["unit"], "box-a:adopted");
        assert_eq!(
            Mode::Ask.effective(Some(Mode::Auto)).err().map(|e| e.code),
            Some("permissions_exceed_host".into())
        );
        Ok(())
    }
}
