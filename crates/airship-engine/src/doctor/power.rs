use super::{
    Check, Level,
    probe::{self, Runner},
};
use std::collections::BTreeMap;

pub struct Facts {
    pub battery: Option<bool>,
    pub settings: Option<BTreeMap<String, Option<u64>>>,
    pub filevault: Option<bool>,
    pub login: Option<Option<bool>>,
}

pub fn probe(runner: &dyn Runner, launchd: bool, user: &str) -> Facts {
    let battery = probe::text(runner, "/usr/bin/pmset", &["-g", "batt"]).and_then(|value| {
        if value.contains("InternalBattery") {
            Some(true)
        } else if value.contains("AC Power") || value.contains("Battery Power") {
            Some(false)
        } else {
            None
        }
    });
    let settings = probe::text(runner, "/usr/bin/pmset", &["-g"]).and_then(|value| {
        let settings: BTreeMap<_, _> = value
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let key = fields.next()?;
                ["sleep", "autorestart", "womp"].contains(&key).then(|| {
                    (
                        key.into(),
                        fields.next().and_then(|value| value.parse().ok()),
                    )
                })
            })
            .collect();
        (!settings.is_empty()).then_some(settings)
    });
    let filevault = probe::text(runner, "/usr/bin/fdesetup", &["status"]).and_then(|value| {
        match value.trim() {
            "FileVault is On." => Some(true),
            "FileVault is Off." => Some(false),
            _ => None,
        }
    });
    let login = launchd.then(|| {
        probe::text(
            runner,
            "/usr/bin/defaults",
            &["export", "/Library/Preferences/com.apple.loginwindow", "-"],
        )
        .and_then(|value| {
            if !value.contains("<dict>") || !value.contains("</dict>") {
                return None;
            }
            let Some((_, tail)) = value.split_once("<key>autoLoginUser</key>") else {
                return Some(false);
            };
            let name = tail
                .trim_start()
                .strip_prefix("<string>")?
                .split_once("</string>")?
                .0;
            Some(name == user)
        })
    });
    Facts {
        battery,
        settings,
        filevault,
        login,
    }
}

pub fn rows(facts: Facts) -> Vec<Check> {
    let warning = if facts.battery == Some(true) {
        Level::Info
    } else {
        Level::Warn
    };
    let mut rows = Vec::new();
    if facts.battery.is_none() {
        rows.push(Check::new(
            "power.battery",
            Level::Info,
            "Battery status could not be read",
        ));
    }
    if let Some(settings) = facts.settings {
        for (key, expected, positive, negative, level) in [
            (
                "sleep",
                0,
                "Never sleeps",
                "Sleeps when idle",
                warning.clone(),
            ),
            (
                "autorestart",
                1,
                "Restarts after power loss",
                "Doesn't restart after power loss",
                warning.clone(),
            ),
            (
                "womp",
                1,
                "Wakes for network access",
                "Doesn't wake for network access",
                Level::Info,
            ),
        ] {
            let id = format!("power.{key}");
            if let Some(value) = settings.get(key).copied().flatten() {
                let mut check = Check::new(
                    &id,
                    if value == expected {
                        Level::Pass
                    } else {
                        level
                    },
                    if value == expected {
                        positive
                    } else {
                        negative
                    },
                )
                .detail(format!("{key}: {value}"))
                .remedy(format!("sudo pmset -a {key} {expected}"));
                check.operator_only = check.remedy.is_some();
                rows.push(check);
            } else {
                rows.push(
                    Check::new(&id, Level::Info, format!("{key} setting could not be read"))
                        .detail("Setting could not be read"),
                );
            }
        }
    } else {
        rows.push(Check::new(
            "power.settings",
            Level::Info,
            "Power settings could not be read",
        ));
    }
    rows.push(match facts.filevault {
        Some(true) => Check::new("power.filevault", warning.clone(), "FileVault unlock needed after restart")
            .detail("After a power loss, the Mac waits at the FileVault unlock screen and Airship can't restart work")
            .remedy("unlock it after each restart, for example over Screen Sharing, or turn FileVault off with sudo fdesetup disable if you accept the risk"),
        Some(false) => Check::new("power.filevault", Level::Pass, "FileVault permits unattended restart"),
        None => Check::new("power.filevault", Level::Info, "FileVault status could not be read"),
    });
    if let Some(login) = facts.login {
        rows.push(match login {
            Some(true) => Check::new("scheduler.login", Level::Pass, "Logs in automatically after restart"),
            Some(false) => Check::new("scheduler.login", warning, "Doesn't log in automatically after restart")
                .detail("After a restart, Airship's services stay stopped until this user logs in. The scheduler and tmux service use launchd's GUI login session; SSH alone is insufficient")
                .remedy("turn on automatic login in System Settings → Users & Groups, or log in after each restart; FileVault prevents automatic login"),
            None => Check::new("scheduler.login", Level::Info, "Automatic login setting could not be read").detail("Setting could not be read"),
        });
    }
    for row in &mut rows {
        row.operator_only = row.remedy.is_some();
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_portable_and_unknown_are_independent() {
        for battery in [Some(true), Some(false), None] {
            let rows = rows(Facts {
                battery,
                settings: Some(BTreeMap::from([
                    ("sleep".into(), Some(1)),
                    ("autorestart".into(), Some(1)),
                    ("womp".into(), None),
                ])),
                filevault: Some(true),
                login: Some(Some(false)),
            });
            let find = |id: &str| rows.iter().find(|row| row.id == id);
            assert_eq!(
                find("power.sleep").map(|row| &row.level),
                Some(&if battery == Some(true) {
                    Level::Info
                } else {
                    Level::Warn
                })
            );
            assert_eq!(
                find("power.autorestart").map(|row| &row.level),
                Some(&Level::Pass)
            );
            assert!(find("power.autorestart").is_some_and(|row| row.remedy.is_none()));
            assert_eq!(find("power.womp").map(|row| &row.level), Some(&Level::Info));
            assert!(find("power.womp").is_some_and(|row| row.remedy.is_none()));
            assert_eq!(find("power.battery").is_some(), battery.is_none());
        }
    }

    #[test]
    fn failed_probes_do_not_fail_and_non_launchd_omits_login() {
        let report = super::super::Report::new(
            rows(Facts {
                battery: None,
                settings: None,
                filevault: None,
                login: None,
            }),
            true,
        );
        assert_eq!(report.verdict, "ok");
        assert!(report.checks.iter().all(|row| row.remedy.is_none()));
        assert!(!report.checks.iter().any(|row| row.id == "scheduler.login"));
    }
}
