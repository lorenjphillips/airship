use super::{Check, Level, Report, probe::Runner};
use airship_protocol::public::ErrorRecord;
use std::time::Duration;

pub struct RuntimeProbe {
    pub name: String,
    pub executable: String,
    pub version_argv: Vec<String>,
    pub status_script: String,
}

pub fn valid_alias(alias: &str) -> bool {
    !alias.is_empty()
        && alias.len() <= 255
        && !alias.starts_with('-')
        && alias
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-@:%[]".contains(&byte))
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn script(runtimes: &[RuntimeProbe]) -> String {
    let mut script = String::from(
        "PATH=\"$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\"; export PATH; LC_ALL=C; export LC_ALL; os=$(uname -s); arch=$(uname -m); case \"$os:$arch\" in Darwin:arm64|Darwin:x86_64|Linux:x86_64|Linux:aarch64) printf 'platform\\tpass\\n';; *) printf 'platform\\tfail\\n';; esac; if command -v tmux >/dev/null 2>&1; then v=$(tmux -V 2>/dev/null); case \"$v\" in 'tmux '[0-9]*.[0-9]*) v=${v#tmux }; major=${v%%.*}; minor=${v#*.}; minor=${minor%%[!0-9]*}; if [ \"$major\" -gt 3 ] 2>/dev/null || { [ \"$major\" = 3 ] && [ \"$minor\" -ge 2 ] 2>/dev/null; }; then printf 'tmux\\tpass\\n'; else printf 'tmux\\tfail\\n'; fi;; *) printf 'tmux\\tfail\\n';; esac; else printf 'tmux\\tfail\\n'; fi; case \"$os\" in Darwin) if command -v brew >/dev/null 2>&1; then printf 'packages\\tpass\\n'; else printf 'packages\\twarn\\n'; fi;; Linux) if systemctl --user show-environment >/dev/null 2>&1; then printf 'services\\tpass\\n'; else printf 'services\\twarn\\n'; fi; if [ \"$(loginctl show-user \"$(id -u)\" --property=Linger --value 2>/dev/null)\" = yes ]; then printf 'linger\\tpass\\n'; else printf 'linger\\twarn\\n'; fi;; esac; h=\"$HOME/.airship\"; if [ -L \"$h/bin/airship\" ] || [ -f \"$h/bin/airship.pyz\" ] || [ -f \"$h/lib/airship.pyz\" ]; then printf 'install\\tfail\\n'; elif [ -e \"$h/bin/airship\" ]; then case \"$(AIRSHIP_HOME=\"$h\" \"$h/bin/airship\" version --json 2>/dev/null)\" in *'\"python\":null'*) printf 'install\\tpass\\n';; *) printf 'install\\tfail\\n';; esac; elif [ -e \"$h/install.json\" ]; then printf 'install\\tfail\\n'; else printf 'install\\tpass\\n'; fi; ",
    );
    for runtime in runtimes {
        if runtime.name.is_empty()
            || !runtime
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            continue;
        }
        let version = runtime
            .version_argv
            .iter()
            .map(|part| quote(part))
            .collect::<Vec<_>>()
            .join(" ");
        script.push_str(&format!("if command -v {} >/dev/null 2>&1; then printf 'runtime.{}\\tpass\\n'; if {} >/dev/null 2>&1; then printf 'runtime.{}.version\\tpass\\n'; else printf 'runtime.{}.version\\tinfo\\n'; fi; printf 'runtime.{}.login\\t'; {}; else printf 'runtime.{}\\twarn\\n'; fi; ", quote(&runtime.executable), runtime.name, version, runtime.name, runtime.name, runtime.name, runtime.status_script, runtime.name));
    }
    script
}

pub fn check(
    runner: &dyn Runner,
    alias: &str,
    runtimes: &[RuntimeProbe],
) -> Result<Report, ErrorRecord> {
    if runtimes.iter().any(|runtime| {
        runtime.version_argv.is_empty()
            || runtime.executable.is_empty()
            || runtime.name.is_empty()
            || !runtime
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    }) {
        return Err(crate::config::document::error(
            "invalid_value",
            "invalid runtime prerequisite probe",
        ));
    }
    if !valid_alias(alias) {
        return Err(crate::config::document::error(
            "invalid_value",
            "invalid SSH alias",
        ));
    }
    let arguments = [
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "ConnectTimeout=10",
        "--",
        alias,
    ]
    .into_iter()
    .map(String::from)
    .chain(std::iter::once(script(runtimes)))
    .collect::<Vec<_>>();
    let output = runner
        .run("ssh", &arguments, Duration::from_secs(45))
        .map_err(|_| unreachable())?;
    if !output.success || output.stdout.len() > 65536 {
        return Err(unreachable());
    }
    let body = std::str::from_utf8(&output.stdout).map_err(|_| unreachable())?;
    let mut rows = vec![Check::new("ssh", Level::Pass, "Secure connection").detail(alias)];
    let mut seen = std::collections::BTreeSet::new();
    for line in body.lines() {
        let (id, finding) = line.split_once('\t').ok_or_else(unreachable)?;
        if !seen.insert(id) {
            return Err(unreachable());
        }
        let level = match finding {
            "pass" => Level::Pass,
            "warn" => Level::Warn,
            "info" => Level::Info,
            "fail" => Level::Fail,
            _ => return Err(unreachable()),
        };
        let (title, remedy) = match id {
            "platform" => (
                "Supported native platform".to_owned(),
                "use a supported macOS or Linux architecture".to_owned(),
            ),
            "tmux" => (
                "tmux 3.2 or newer".to_owned(),
                "install tmux 3.2 or newer".to_owned(),
            ),
            "install" => (
                "No older Airship install".to_owned(),
                "stop the work on this machine, back up its Airship home and uninstall it, then check again".to_owned(),
            ),
            "packages" => (
                "Homebrew is available".to_owned(),
                "install Homebrew using its official instructions".to_owned(),
            ),
            "services" => (
                "User service manager is available".to_owned(),
                "enable the user service manager".to_owned(),
            ),
            "linger" => (
                "User services survive logout".to_owned(),
                "ask an administrator to enable user lingering".to_owned(),
            ),
            _ => {
                let Some(runtime) = runtimes.iter().find(|runtime| {
                    id == format!("runtime.{}", runtime.name)
                        || id == format!("runtime.{}.login", runtime.name)
                        || id == format!("runtime.{}.version", runtime.name)
                }) else {
                    return Err(unreachable());
                };
                if id.ends_with(".version") {
                    (
                        format!("{} version probe", runtime.name),
                        format!(
                            "check the {} executable and its --version output",
                            runtime.name
                        ),
                    )
                } else if id.ends_with(".login") {
                    (
                        format!("{} shell-context sign-in", runtime.name),
                        format!(
                            "sign in to {} on the target; after deployment check the managed context",
                            runtime.name
                        ),
                    )
                } else {
                    (
                        format!("{} is installed", runtime.name),
                        format!("install {} on the target", runtime.name),
                    )
                }
            }
        };
        let title = if level == Level::Pass {
            title
        } else if id == "install" {
            "Older Airship install is present".to_owned()
        } else if level == Level::Info {
            format!("{title}: unknown")
        } else {
            format!("{title}: prerequisite is missing")
        };
        rows.push(Check::new(id, level, title).remedy(remedy));
    }
    if !seen.contains("platform")
        || !seen.contains("tmux")
        || !seen.contains("install")
        || runtimes
            .iter()
            .any(|runtime| !seen.contains(format!("runtime.{}", runtime.name).as_str()))
    {
        return Err(unreachable());
    }
    Ok(Report::new(rows, false))
}

fn unreachable() -> ErrorRecord {
    let mut error = crate::config::document::error(
        "unreachable",
        "SSH prerequisite probe failed or returned an invalid report",
    );
    error.hint = Some("verify the SSH alias, host fingerprint, key access and non-interactive shell startup files".into());
    error
}

#[cfg(test)]
mod tests {
    use super::super::probe::Output;
    use super::*;
    use std::{io, sync::Mutex};

    struct Fixture {
        arguments: Mutex<Vec<String>>,
        body: &'static str,
    }
    impl Runner for Fixture {
        fn run(
            &self,
            executable: &str,
            arguments: &[String],
            timeout: Duration,
        ) -> io::Result<Output> {
            assert_eq!(executable, "ssh");
            assert_eq!(timeout, Duration::from_secs(45));
            *self
                .arguments
                .lock()
                .map_err(|_| io::Error::other("fixture lock"))? = arguments.to_vec();
            Ok(Output {
                success: true,
                stdout: self.body.as_bytes().to_vec(),
            })
        }
    }

    #[test]
    fn injected_probe_preserves_failed_checks_without_exposing_remote_output()
    -> Result<(), Box<dyn std::error::Error>> {
        let runner = Fixture {
            arguments: Mutex::new(Vec::new()),
            body: "platform\tpass\ntmux\tfail\ninstall\tpass\nruntime.synthetic\twarn\n",
        };
        let runtimes = [RuntimeProbe {
            name: "synthetic".into(),
            executable: "fixture-runtime".into(),
            version_argv: vec!["fixture-runtime".into(), "--version".into()],
            status_script: "printf 'info\\n'".into(),
        }];
        let report = check(&runner, "box-b", &runtimes).map_err(|e| io::Error::other(e.message))?;
        assert_eq!(report.verdict, "fail");
        let arguments = runner
            .arguments
            .lock()
            .map_err(|_| io::Error::other("fixture lock"))?;
        assert!(arguments.iter().any(|value| value == "BatchMode=yes"));
        assert!(
            arguments
                .iter()
                .any(|value| value == "StrictHostKeyChecking=yes")
        );
        assert_eq!(arguments[arguments.len() - 2], "box-b");
        Ok(())
    }

    #[test]
    fn older_install_fails_the_probe_with_a_recovery_step() -> Result<(), Box<dyn std::error::Error>>
    {
        let runner = Fixture {
            arguments: Mutex::new(Vec::new()),
            body: "platform\tpass\ntmux\tpass\ninstall\tfail\n",
        };
        let report = check(&runner, "box-b", &[]).map_err(|e| io::Error::other(e.message))?;
        assert_eq!(report.verdict, "fail");
        let row = report
            .checks
            .iter()
            .find(|check| check.id == "install")
            .ok_or("install row")?;
        assert_eq!(row.title, "Older Airship install is present");
        assert!(row.remedy.as_deref().is_some_and(|r| r.contains("back up")));
        Ok(())
    }

    #[test]
    fn missing_install_row_is_refused() {
        let runner = Fixture {
            arguments: Mutex::new(Vec::new()),
            body: "platform\tpass\ntmux\tpass\n",
        };
        assert_eq!(
            check(&runner, "box-b", &[]).err().map(|e| e.code),
            Some("unreachable".into())
        );
    }

    #[test]
    fn malformed_or_extra_output_and_unsafe_aliases_are_refused() {
        for body in [
            "secret material",
            "platform\tpass\ntmux\tpass\ncredential\tpass\n",
            "platform\tpass\nplatform\tpass\ntmux\tpass\n",
        ] {
            let runner = Fixture {
                arguments: Mutex::new(Vec::new()),
                body,
            };
            assert_eq!(
                check(&runner, "box-b", &[]).err().map(|e| e.code),
                Some("unreachable".into())
            );
        }
        for alias in ["-option", "box; echo secret", "box\nother", ""] {
            assert!(!valid_alias(alias));
        }
    }
}
