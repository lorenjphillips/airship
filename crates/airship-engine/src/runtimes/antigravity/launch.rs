use super::{Antigravity, error, unsupported};
use crate::runtimes::{AdapterError, LaunchPlan, LaunchSpec, ReadAdapter};
use std::collections::BTreeMap;

const PROMPT_LIMIT: usize = 128 * 1024 - 1;

pub(in crate::runtimes) fn opening(brief: Option<&str>, prompt: Option<&str>) -> String {
    [brief, prompt]
        .into_iter()
        .flatten()
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

impl Antigravity {
    pub fn permission_argv(&self, mode: &str) -> Result<Vec<String>, AdapterError> {
        match mode {
            "unattended" => Ok(vec!["--dangerously-skip-permissions".into()]),
            "ask" => Ok(vec!["--mode".into(), "accept-edits".into()]),
            "auto" => Ok(vec!["--mode".into(), "auto".into()]),
            _ => Err(error("invalid_value", "invalid permission mode")),
        }
    }

    pub(super) fn plan(&self, spec: &LaunchSpec, resume: bool) -> Result<LaunchPlan, AdapterError> {
        if !matches!(spec.mode.as_str(), "tui" | "exec") {
            return Err(error("invalid_value", "invalid launch mode"));
        }
        if spec
            .env
            .get("AIRSHIP_ACCESS")
            .is_some_and(|value| value == "read")
        {
            return Err(error(
                "unsupported",
                "Antigravity cannot enforce read-only access. Select Claude or Codex for this read-only role, or choose a role that permits writes.",
            ));
        }
        if spec.provider.is_some()
            || !spec.allow.is_empty()
            || spec.env.keys().any(|key| key.ends_with("API_KEY"))
        {
            return Err(unsupported());
        }
        let home = ReadAdapter::Antigravity.config_home(&spec.env);
        if !home.is_absolute() {
            return Err(error("invalid_value", "GEMINI_HOME must be absolute"));
        }
        let session_id = if resume {
            Some(
                spec.resume_id
                    .as_deref()
                    .filter(|id| super::session::valid_id(id))
                    .ok_or_else(|| error("invalid_value", "resume requires an exact session id"))?
                    .to_owned(),
            )
        } else {
            None
        };
        let mut plan = LaunchPlan {
            argv: vec![
                "agy".into(),
                format!("--gemini_dir={}", home.display()),
                "--add-dir".into(),
                spec.cwd.clone(),
            ],
            env: spec.env.clone(),
            files: BTreeMap::new(),
            stdin: None,
            session_id,
            notes: Vec::new(),
            secret_env: BTreeMap::new(),
        };
        plan.env
            .extend(ReadAdapter::Antigravity.login_environment());
        plan.env
            .insert("GEMINI_HOME".into(), home.display().to_string());
        plan.argv.extend(self.permission_argv(&spec.permission)?);
        for dir in &spec.extra_dirs {
            plan.argv.extend(["--add-dir".into(), dir.clone()]);
        }
        if let Some(model) = &spec.model {
            plan.argv.extend(["--model".into(), model.clone()]);
        }
        if let Some(effort) = &spec.effort {
            if !["none", "low", "medium", "high", "xhigh", "max"].contains(&effort.as_str()) {
                return Err(AdapterError {
                    code: "invalid_effort".into(),
                    message: "valid efforts: none, low, medium, high, xhigh, max".into(),
                });
            }
            plan.argv.extend(["--effort".into(), effort.clone()]);
        }
        if let Some(id) = &plan.session_id {
            plan.argv.extend(["--conversation".into(), id.clone()]);
        }
        let prompt = opening(spec.brief.as_deref(), spec.prompt.as_deref());
        if prompt.len() > PROMPT_LIMIT {
            return Err(AdapterError {
                code: "invalid_value".into(),
                message: format!(
                    "Antigravity accepts at most {PROMPT_LIMIT} bytes of combined brief and prompt; this launch has {}. Shorten them or move the detail into a file the prompt names.",
                    prompt.len()
                ),
            });
        }
        if spec.mode == "exec" {
            if prompt.is_empty() {
                return Err(error(
                    "invalid_value",
                    "Antigravity exec launches require a brief or prompt",
                ));
            }
            plan.argv
                .extend(["-p".into(), prompt, "--output-format".into(), "text".into()]);
            plan.stdin = Some("/dev/null".into());
            plan.notes
                .push("Headless permission denials may exit successfully; inspect stderr".into());
        } else if !prompt.is_empty() {
            plan.argv.extend(["--prompt-interactive".into(), prompt]);
        }
        Ok(plan)
    }
}
