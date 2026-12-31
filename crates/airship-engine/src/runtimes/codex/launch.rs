use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{Codex, EffortSource, error};
use crate::runtimes::{AdapterError, LaunchPlan, LaunchSpec, ReadAdapter};
use serde_json::{Value, json};

pub const APP_SERVER_TURN: &str = "_codex-app-server-turn";
pub(super) const APP_SERVER: &str = "app-server";

#[derive(Clone, Debug, Default)]
pub struct Context {
    pub limit: Option<u64>,
    pub window: Option<u64>,
    pub max_window: Option<u64>,
    pub compact_fraction: Option<f64>,
}

impl Codex {
    pub fn permission_argv(
        &self,
        mode: &str,
        unit_mode: &str,
    ) -> Result<Vec<String>, AdapterError> {
        let flags: Vec<&str> = match mode {
            "unattended" => vec!["--dangerously-bypass-approvals-and-sandbox"],
            "auto" if unit_mode != "exec_resume" => {
                if !self.capabilities.approve_for_me {
                    return Err(error(
                        "unsupported",
                        "installed CLI does not support auto approvals",
                    ));
                }
                vec!["--approve-for-me"]
            }
            "ask" | "auto" if unit_mode != "tui" => vec![
                "-c",
                "sandbox_mode=\"workspace-write\"",
                "-c",
                "approval_policy=\"never\"",
            ],
            "ask" => vec!["-s", "workspace-write", "-a", "on-request"],
            _ => return Err(error("invalid_value", "invalid permission mode")),
        };
        Ok(flags.into_iter().map(String::from).collect())
    }

    pub(super) fn plan(
        &self,
        spec: &LaunchSpec,
        resuming: bool,
    ) -> Result<LaunchPlan, AdapterError> {
        let server = spec.mode == APP_SERVER;
        if spec.recovery_turn.as_deref().is_some_and(|id| {
            !server || !resuming || spec.session_id.is_none() || !super::valid_turn_id(id)
        }) || server
            && (resuming != spec.resume_id.is_some()
                || spec.session_id.is_some() && spec.session_id != spec.resume_id)
        {
            return Err(error(
                "invalid_value",
                "Codex App Server requires an exact matching resume id",
            ));
        }
        if !["tui", "exec", APP_SERVER].contains(&spec.mode.as_str()) {
            return Err(error("invalid_value", "invalid launch mode"));
        }
        let mut plan = LaunchPlan {
            argv: if server {
                app_server_argv(spec)?
            } else {
                vec!["codex".into()]
            },
            env: spec.env.clone(),
            files: BTreeMap::new(),
            stdin: None,
            session_id: if resuming {
                spec.resume_id.clone()
            } else {
                None
            },
            notes: Vec::new(),
            secret_env: BTreeMap::new(),
        };
        if server {
            plan.env.remove("AIRSHIP_RECOVERY_TURN");
            plan.env.remove("AIRSHIP_CONTINUE_AFTER_TURN");
        }
        let exec = spec.mode == "exec";
        let file = |name| {
            Path::new(&spec.unit_dir)
                .join(name)
                .to_string_lossy()
                .into_owned()
        };
        if exec {
            plan.argv.push("exec".into());
            if resuming {
                plan.argv.push("resume".into());
            }
            plan.argv
                .extend(["--json".into(), "-o".into(), file("last-message.txt")]);
            if !resuming {
                plan.argv.extend(["-C".into(), spec.cwd.clone()]);
                for dir in &spec.extra_dirs {
                    plan.argv.extend(["--add-dir".into(), dir.clone()]);
                }
            }
        }
        if let Some(brief) = &spec.brief {
            plan.files.insert(file("brief.md"), brief.clone());
            config(
                &mut plan.argv,
                "developer_instructions",
                Value::String(brief.clone()),
            );
        }
        if let Some(provider) = &spec.provider {
            if provider["wire_api"] != "responses" {
                return Err(error(
                    "provider_unsupported",
                    "Codex custom providers require the Responses API; use a Responses-compatible gateway such as LiteLLM/OpenRouter",
                ));
            }
            let metadata: super::super::providers::Provider =
                serde_json::from_value(provider.clone())
                    .map_err(|_| error("invalid_value", "invalid provider metadata"))?;
            super::super::providers::require_support(super::super::ReadAdapter::Codex, &metadata)
                .map_err(|failure| error(&failure.code, failure.message))?;
            let required = |key: &str| {
                provider[key]
                    .as_str()
                    .ok_or_else(|| error("invalid_value", "invalid provider metadata"))
            };
            let id = required("id")?;
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return Err(error("invalid_value", "invalid provider id"));
            }
            let name = format!("airship_{}", id.replace('-', "_"));
            config(
                &mut plan.argv,
                "model_provider",
                Value::String(name.clone()),
            );
            for (key, value) in [
                ("name", Value::String(required("name")?.into())),
                ("base_url", Value::String(required("base_url")?.into())),
                ("env_key", Value::String(super::ENDPOINT.key_env.into())),
                ("wire_api", Value::String("responses".into())),
                ("requires_openai_auth", Value::Bool(false)),
            ] {
                config(
                    &mut plan.argv,
                    &format!("model_providers.{name}.{key}"),
                    value,
                );
            }
            if let Some(headers) = provider["headers"].as_object() {
                for (key, value) in headers {
                    config(
                        &mut plan.argv,
                        &format!(
                            "model_providers.{name}.http_headers.{}",
                            Value::String(key.clone())
                        ),
                        value.clone(),
                    );
                }
            }
            plan.secret_env
                .insert(super::ENDPOINT.key_env.into(), id.into());
        }
        if !server && let Some(model) = &spec.model {
            plan.argv.extend(["-m".into(), model.clone()]);
        }
        if let Some(effort) = &spec.effort {
            let mut selected = effort.as_str();
            if spec.provider.is_none() && !self.efforts.is_empty() && !self.efforts.contains(effort)
            {
                if self.effort_source == EffortSource::Explicit {
                    return Err(error(
                        "invalid_effort",
                        format!("invalid effort; valid: {}", self.efforts.join(", ")),
                    ));
                }
                let order = ["minimal", "low", "medium", "high", "xhigh", "max"];
                let rank = |e: &str| order.iter().position(|v| *v == e).unwrap_or(2);
                selected = self
                    .efforts
                    .iter()
                    .min_by_key(|e| rank(e).abs_diff(rank(effort)))
                    .map(String::as_str)
                    .ok_or_else(|| error("invalid_effort", "no supported effort"))?;
                plan.notes
                    .push(format!("effort_clamped: {effort} -> {selected}"));
            }
            config(
                &mut plan.argv,
                "model_reasoning_effort",
                Value::String(selected.into()),
            );
        }
        config(
            &mut plan.argv,
            "check_for_update_on_startup",
            Value::Bool(false),
        );
        plan.argv
            .extend(ReadAdapter::Codex.account_arguments(&spec.env));
        if let Some((window, limit)) = size_window(&self.context)? {
            config(&mut plan.argv, "model_context_window", window.into());
            config(
                &mut plan.argv,
                "model_auto_compact_token_limit",
                limit.into(),
            );
            if self.context.window.is_none() {
                plan.notes.push("window_source: assumed".into());
            }
        }
        if self.capabilities.trust_override && spec.move_trust.is_none() {
            let root = trust_root(Path::new(&spec.cwd));
            config(
                &mut plan.argv,
                &format!(
                    "projects.{}.trust_level",
                    Value::String(root.to_string_lossy().into_owned())
                ),
                Value::String("trusted".into()),
            );
        }
        let mode = if exec && resuming {
            "exec_resume"
        } else {
            &spec.mode
        };
        if !server && spec.env.get("AIRSHIP_ACCESS").is_some_and(|s| s == "read") {
            config(
                &mut plan.argv,
                "sandbox_mode",
                Value::String("read-only".into()),
            );
            config(
                &mut plan.argv,
                "approval_policy",
                Value::String(if exec { "never" } else { "on-request" }.into()),
            );
        } else if !server {
            plan.argv
                .extend(self.permission_argv(&spec.permission, mode)?);
        }
        if spec.permission == "auto" && mode == "exec_resume" {
            plan.notes
                .push("auto unsupported for exec resume: ask".into());
        }
        if resuming && !server {
            if !exec {
                config(
                    &mut plan.argv,
                    "tui.resume_cwd",
                    Value::String("current".into()),
                );
                plan.argv.push("resume".into());
            }
            plan.argv.push(
                spec.resume_id
                    .clone()
                    .ok_or_else(|| error("invalid_value", "resume requires an exact session id"))?,
            );
        }
        if spec.recovery_turn.is_some() {
            plan.stdin = Some("/dev/null".into());
        } else if server || exec && !resuming {
            if exec {
                plan.argv.push("-".into());
            }
            let path = file("prompt.md");
            plan.files
                .insert(path.clone(), spec.prompt.clone().unwrap_or_default());
            plan.stdin = Some(path);
        } else {
            if exec {
                plan.stdin = Some("/dev/null".into());
            }
            if let Some(prompt) = &spec.prompt {
                plan.argv.extend(["--".into(), prompt.clone()]);
            }
        }
        Ok(plan)
    }
}

fn app_server_argv(spec: &LaunchSpec) -> Result<Vec<String>, AdapterError> {
    let access = spec.env.get("AIRSHIP_ACCESS").map(String::as_str);
    let sandbox = match (access, spec.permission.as_str()) {
        _ if spec.recovery_turn.is_some() => "read-only",
        (Some("read"), _) => "read-only",
        (Some("write"), "ask") => "workspace-write",
        (Some("write"), "unattended") => "danger-full-access",
        (Some("write"), "auto") => {
            return Err(error(
                "unsupported",
                "Codex App Server does not support auto approvals",
            ));
        }
        _ => return Err(error("invalid_value", "invalid permission mode")),
    };
    let bin = spec
        .env
        .get("AIRSHIP_BIN")
        .ok_or_else(|| error("invalid_value", "runner executable missing"))?;
    let mut params =
        json!({"cwd":spec.cwd,"model":spec.model,"sandbox":sandbox,"approvalPolicy":"never"});
    if let Some(id) = &spec.resume_id {
        params["threadId"] = json!(id);
        if let Some(turn) = &spec.recovery_turn {
            params["recoverTurn"] = json!(turn);
        } else if spec.session_id.is_none()
            && let Some(after) = spec.env.get("AIRSHIP_CONTINUE_AFTER_TURN")
        {
            params["continueAfter"] = json!(after);
        }
    }
    if sandbox == "workspace-write" {
        params["allowedRoots"] = json!(spec.extra_dirs);
    }
    let mut argv = vec![bin.clone(), APP_SERVER_TURN.into(), params.to_string()];
    if sandbox == "workspace-write" {
        for key in ["exclude_slash_tmp", "exclude_tmpdir_env_var"] {
            config(
                &mut argv,
                &format!("sandbox_workspace_write.{key}"),
                json!(true),
            );
        }
        config(
            &mut argv,
            "sandbox_workspace_write.writable_roots",
            json!(spec.extra_dirs),
        );
    }
    Ok(argv)
}

fn config(argv: &mut Vec<String>, key: &str, value: Value) {
    argv.extend(["-c".into(), format!("{key}={value}")]);
}

pub fn size_window(context: &Context) -> Result<Option<(u64, u64)>, AdapterError> {
    let Some(limit) = context.limit else {
        return Ok(None);
    };
    let base = context.window.filter(|n| *n > 0).unwrap_or(272000);
    let top = context.max_window.unwrap_or(base).max(base);
    let pct = context.compact_fraction.unwrap_or(0.95);
    if !pct.is_finite() || pct <= 0.0 || pct > 1.0 {
        return Err(error("invalid_ctx_limit", "invalid compact fraction"));
    }
    let upper = ((top as f64 * pct) as u64).saturating_sub(30000);
    if !(50000..=upper).contains(&limit) {
        return Err(error(
            "invalid_ctx_limit",
            format!("context limit must be between 50000 and {upper}"),
        ));
    }
    let window = top.min(base.max(((limit as f64 / pct) as u64).saturating_add(60000)));
    Ok(Some((
        window,
        limit.min(((window as f64 * pct) as u64).saturating_sub(30000)),
    )))
}

pub fn trust_root(cwd: &Path) -> PathBuf {
    let fallback = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    for ancestor in fallback.ancestors() {
        let dot = ancestor.join(".git");
        if dot.is_dir() {
            return ancestor.to_path_buf();
        }
        if dot.is_file() {
            let resolved = (|| {
                let data = std::fs::read_to_string(&dot).ok()?;
                let admin = ancestor
                    .join(data.trim().strip_prefix("gitdir:")?.trim())
                    .canonicalize()
                    .ok()?;
                let backlink = std::fs::read_to_string(admin.join("gitdir")).ok()?;
                if admin.join(backlink.trim()).canonicalize().ok()? != dot.canonicalize().ok()? {
                    return None;
                }
                let common = std::fs::read_to_string(admin.join("commondir")).ok()?;
                let common = admin.join(common.trim()).canonicalize().ok()?;
                if common.file_name()? != ".git" {
                    return None;
                }
                Some(common.parent()?.to_path_buf())
            })();
            return resolved.unwrap_or(fallback);
        }
    }
    fallback
}
