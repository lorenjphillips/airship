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
}
impl Stub {
    fn plan(&self, spec: &LaunchSpec, resume: bool) -> Result<LaunchPlan, AdapterError> {
        let adapter = Claude {
            capabilities: Capabilities {
                permission_modes: true,
                permission_prompts: true,
            },
            efforts: Vec::new(),
            effort_source: EffortSource::Explicit,
            hook_command: vec![
                self.executable.display().to_string(),
                "hook".into(),
                "stub".into(),
            ],
            statusline_settings: serde_json::Value::Null,
        };
        let mut input = spec.clone();
        input.env.remove("AIRSHIP_BIN");
        let mut plan = if resume {
            adapter.resume(&input)?
        } else {
            adapter.launch(&input)?
        };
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
    fn configure_environment(&self, directory: &Path, environment: &mut BTreeMap<String, String>) {
        environment.insert(
            "CLAUDE_CONFIG_DIR".into(),
            directory.join("runtime").display().to_string(),
        );
    }
    fn launch(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError> {
        self.plan(spec, false)
    }
    fn resume(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError> {
        self.plan(spec, true)
    }
    fn parse_exec_line(&self, _: &str) -> Option<ExecEvent> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
