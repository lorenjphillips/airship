use crate::runtimes::{
    AdapterError, ExecEvent, LaunchPlan, LaunchSpec, ReadAdapter, Runtime, RuntimeRead,
    claude::{Capabilities, Claude, EffortSource},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub struct Stub {
    pub executable: PathBuf,
}
impl RuntimeRead for Stub {
    fn read_adapter(&self) -> ReadAdapter {
        ReadAdapter::Claude
    }
    fn capabilities(&self) -> std::collections::BTreeSet<String> {
        self.adapter().capabilities()
    }
}
impl Stub {
    fn adapter(&self) -> Claude {
        Claude {
            capabilities: Capabilities {
                permission_modes: true,
                permission_prompts: true,
            },
            efforts: ["minimal", "low", "medium", "high", "xhigh", "max"]
                .into_iter()
                .map(String::from)
                .collect(),
            effort_source: EffortSource::Explicit,
            hook_command: vec![
                self.executable.display().to_string(),
                "hook".into(),
                "stub".into(),
            ],
            statusline_settings: serde_json::Value::Null,
        }
    }
    fn plan(&self, spec: &LaunchSpec, resume: bool) -> Result<LaunchPlan, AdapterError> {
        let adapter = self.adapter();
        let mut input = spec.clone();
        input.env.remove("AIRSHIP_BIN");
        let mut plan = if resume {
            adapter.resume(&input)?
        } else {
            adapter.launch(&input)?
        };
        for flag in ["--allowedTools", "--disallowedTools"] {
            if let Some(index) = plan.argv.iter().position(|argument| argument == flag) {
                let end = plan.argv[index + 1..]
                    .iter()
                    .position(|argument| argument.starts_with('-'))
                    .map_or(plan.argv.len(), |offset| index + 1 + offset);
                let tools = plan.argv[index + 1..end].join(",");
                plan.argv.splice(index + 1..end, [tools]);
            }
        }
        plan.argv.splice(
            0..1,
            [
                self.executable.display().to_string(),
                "_stub-tui".into(),
                "--emulate".into(),
                "claude".into(),
            ],
        );
        Ok(plan)
    }
}
impl Runtime for Stub {
    fn move_trust_probe(
        &self,
        _env: &BTreeMap<String, String>,
        _cwd: &Path,
        _created: bool,
    ) -> Result<(), AdapterError> {
        Ok(())
    }
    fn move_trust_prepare(
        &self,
        _env: &BTreeMap<String, String>,
        _cwd: &Path,
        _created: bool,
        _journal: &Path,
    ) -> Result<Vec<serde_json::Value>, AdapterError> {
        Ok(Vec::new())
    }

    fn probe_argv(&self, kind: &str) -> Vec<String> {
        let mut argv = self.adapter().probe_argv(kind);
        if !argv.is_empty() {
            argv.splice(
                0..1,
                [self.executable.display().to_string(), "_stub-tui".into()],
            );
        }
        argv
    }
    fn configure_environment(&self, directory: &Path, environment: &mut BTreeMap<String, String>) {
        for (key, suffix) in [
            ("HOME", "home"),
            ("CODEX_HOME", "codex"),
            ("GEMINI_HOME", "gemini"),
            ("XDG_CONFIG_HOME", "xdg/config"),
            ("XDG_CACHE_HOME", "xdg/cache"),
            ("XDG_DATA_HOME", "xdg/data"),
            ("XDG_STATE_HOME", "xdg/state"),
            ("XDG_RUNTIME_DIR", "xdg/run"),
        ] {
            environment.insert(key.into(), directory.join(suffix).display().to_string());
        }
        if !environment.contains_key(super::accounts::VARIABLE) {
            environment.insert(
                "CLAUDE_CONFIG_DIR".into(),
                directory.join("runtime").display().to_string(),
            );
        }
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError> {
        self.plan(spec, false)
    }
    fn resume(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError> {
        self.plan(spec, true)
    }
    fn parse_exec_line(&self, line: &str) -> Option<ExecEvent> {
        self.adapter().parse_exec_line(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tool_probes_use_the_bundled_runtime() {
        let adapter = Stub {
            executable: "/fixture/airship".into(),
        };
        for (kind, arguments) in [
            ("version", vec!["--version"]),
            ("status", vec!["auth", "status", "--json"]),
            ("help", vec!["--help"]),
        ] {
            let expected: Vec<_> = ["/fixture/airship", "_stub-tui"]
                .into_iter()
                .chain(arguments)
                .collect();
            assert_eq!(adapter.probe_argv(kind), expected);
        }
        assert!(adapter.probe_argv("unknown").is_empty());
    }
    #[test]
    fn stub_uses_native_executable_and_private_runtime_root()
    -> Result<(), Box<dyn std::error::Error>> {
        let adapter = Stub {
            executable: "/fixture/airship".into(),
        };
        let mut environment =
            BTreeMap::from([("CLAUDE_CONFIG_DIR".into(), "/fixture/unrelated".into())]);
        adapter.configure_environment(Path::new("/fixture/unit"), &mut environment);
        assert_eq!(environment["CLAUDE_CONFIG_DIR"], "/fixture/unit/runtime");
        assert_eq!(environment["HOME"], "/fixture/unit/home");
        assert_eq!(environment["CODEX_HOME"], "/fixture/unit/codex");
        let spec: LaunchSpec = serde_json::from_value(
            serde_json::json!({"unit":"tour-fixture","cwd":"/fixture","unit_dir":"/fixture/unit","mode":"tui","model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,"session_id":"12345678-1234-4234-8234-123456789abc","resume_id":null,"skills_dir":null,"extra_dirs":[],"env":environment}),
        )?;
        let plan = adapter.launch(&spec)?;
        assert_eq!(
            &plan.argv[..4],
            ["/fixture/airship", "_stub-tui", "--emulate", "claude"]
        );
        assert!(plan.files.values().any(|body| body.contains("stub")));
        Ok(())
    }
}
