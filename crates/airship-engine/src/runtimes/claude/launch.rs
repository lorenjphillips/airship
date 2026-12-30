use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use super::super::{AdapterError, ExecEvent, LaunchPlan, LaunchSpec, Runtime};
use super::{error, hook_settings, json_spaced, session, string, text};

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Capabilities {
    #[serde(default)]
    pub permission_modes: bool,
    #[serde(default)]
    pub permission_prompts: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EffortSource {
    Explicit,
    Derived,
}

#[derive(Clone, Debug)]
pub struct Claude {
    pub capabilities: Capabilities,
    pub efforts: Vec<String>,
    pub effort_source: EffortSource,
    pub hook_command: Vec<String>,
    pub statusline_settings: Value,
}

impl Claude {
    pub fn permission_argv(
        &self,
        permission: &str,
        exec: bool,
    ) -> Result<Vec<String>, AdapterError> {
        let args: &[&str] = match permission {
            "unattended" => &["--dangerously-skip-permissions"],
            "ask" if exec => &["--permission-mode", "dontAsk"],
            "ask" => &["--permission-mode", "acceptEdits"],
            "auto"
                if !self.capabilities.permission_modes
                    || (exec && !self.capabilities.permission_prompts) =>
            {
                return Err(error(
                    "requirement_missing",
                    "installed CLI does not support auto permissions",
                ));
            }
            "auto" if exec => &["--permission-mode", "auto", "--permission-prompts", "none"],
            "auto" => &["--permission-mode", "auto"],
            _ => return Err(error("invalid_value", "invalid permission mode")),
        };
        Ok(args.iter().map(|s| (*s).into()).collect())
    }

    fn plan(&self, spec: &LaunchSpec, resume: bool) -> Result<LaunchPlan, AdapterError> {
        let mut env = spec.env.clone();
        let mut secret_env = BTreeMap::new();
        if let Some(value) = &spec.provider {
            let provider: super::super::providers::Provider = serde_json::from_value(value.clone())
                .map_err(|_| error("invalid_value", "invalid provider metadata"))?;
            super::super::providers::require_support(super::super::ReadAdapter::Claude, &provider)
                .and_then(|()| provider.validate())
                .map_err(|failure| error(&failure.code, failure.message))?;
            env.extend(super::ENDPOINT.environment(&provider));
            let model = spec.model.as_ref().filter(|model| !model.is_empty()).ok_or_else(|| {
                error("invalid_value", "Claude custom providers require a model; select one with --model MODEL or models use claude MODEL --provider ID")
            })?;
            for name in [
                "ANTHROPIC_MODEL",
                "ANTHROPIC_DEFAULT_HAIKU_MODEL",
                "ANTHROPIC_SMALL_FAST_MODEL",
                "ANTHROPIC_DEFAULT_SONNET_MODEL",
                "ANTHROPIC_DEFAULT_OPUS_MODEL",
                "CLAUDE_CODE_SUBAGENT_MODEL",
            ] {
                env.insert(name.into(), model.clone());
            }
            secret_env.insert(super::ENDPOINT.key_env.into(), provider.id);
        }

        let exec = match spec.mode.as_str() {
            "exec" => true,
            "tui" => false,
            _ => return Err(error("invalid_value", "invalid launch mode")),
        };
        let sid = if resume {
            spec.resume_id.clone()
        } else {
            spec.session_id.clone()
        }
        .filter(|s| super::session::valid_id(s))
        .ok_or_else(|| error("invalid_value", "launch requires an exact session id"))?;
        let mut argv = vec!["claude".into()];
        if exec {
            argv.extend(["-p", "--output-format", "stream-json", "--verbose"].map(String::from));
        }
        argv.extend([
            if resume { "--resume" } else { "--session-id" }.into(),
            sid.clone(),
        ]);
        let path = |name: &str| {
            Path::new(&spec.unit_dir)
                .join(name)
                .to_string_lossy()
                .into_owned()
        };
        let mut files = BTreeMap::new();
        let hook_command = if let Some(bin) = spec.env.get("AIRSHIP_BIN") {
            vec![bin.clone(), "hook".into(), "claude".into()]
        } else {
            self.hook_command.clone()
        };
        if hook_command.is_empty() {
            return Err(error("invalid_value", "native hook command is required"));
        }
        let settings = hook_settings(&spec.permission, &hook_command, &self.statusline_settings);
        files.insert(path("settings.json"), format!("{settings}\n"));
        argv.extend(["--settings".into(), path("settings.json")]);
        if let Some(brief) = &spec.brief {
            files.insert(path("brief.md"), brief.clone());
            argv.extend(["--append-system-prompt-file".into(), path("brief.md")]);
        }
        let mut directories = Vec::new();
        let own = exec.then_some(&spec.unit_dir);
        for directory in own.into_iter().chain(&spec.extra_dirs) {
            if !directories.contains(directory) {
                argv.extend(["--add-dir".into(), directory.clone()]);
                directories.push(directory.clone());
            }
        }
        if let Some(directory) = &spec.skills_dir
            && !(exec && spec.lean)
        {
            argv.extend(["--plugin-dir".into(), directory.clone()]);
        }
        if let Some(model) = &spec.model {
            argv.extend(["--model".into(), model.clone()]);
        }
        let mut notes = Vec::new();
        if let Some(effort) = &spec.effort {
            let chosen = if self.efforts.is_empty() || self.efforts.contains(effort) {
                effort.clone()
            } else if self.effort_source == EffortSource::Derived {
                let levels = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
                let rank = levels
                    .iter()
                    .position(|e| e == effort)
                    .ok_or_else(|| error("invalid_effort", "unknown effort"))?;
                let selected = self
                    .efforts
                    .iter()
                    .filter_map(|s| {
                        levels
                            .iter()
                            .position(|e| *e == s)
                            .map(|i| (i.abs_diff(rank), i, s))
                    })
                    .min()
                    .map(|(_, _, s)| s.clone())
                    .ok_or_else(|| error("invalid_effort", "no supported effort"))?;
                notes.push("effort_clamped".into());
                selected
            } else {
                return Err(error(
                    "invalid_effort",
                    format!("invalid effort; valid: {}", self.efforts.join(", ")),
                ));
            };
            argv.extend(["--effort".into(), chosen]);
        }
        if !exec && !crate::titles::placeholder(&spec.unit) {
            argv.extend(["-n".into(), spec.unit.clone()]);
        }
        argv.extend(self.permission_argv(&spec.permission, exec)?);
        let read_only = spec.env.get("AIRSHIP_ACCESS").is_some_and(|s| s == "read");
        if read_only || exec && spec.lean {
            argv.push("--disallowedTools".into());
            if read_only {
                argv.extend(["Edit", "Write", "NotebookEdit"].map(String::from));
            }
            if exec && spec.lean {
                argv.extend(
                    [
                        "Agent",
                        "Workflow",
                        "ScheduleWakeup",
                        "ReportFindings",
                        "ListAgents",
                    ]
                    .map(String::from),
                );
            }
        }
        if exec && (spec.permission == "ask" || read_only) {
            argv.extend(["--allowedTools", "Read", "Glob", "Grep"].map(String::from));
            if !read_only {
                argv.extend(["Edit", "Write"].map(String::from));
            }
            argv.extend(spec.allow.iter().map(|s| format!("Bash({s}:*)")));
        }
        if exec && spec.lean {
            argv.extend(["--strict-mcp-config", "--disable-slash-commands"].map(String::from));
        }
        let stdin = if exec && !resume {
            files.insert(path("prompt.md"), spec.prompt.clone().unwrap_or_default());
            Some(path("prompt.md"))
        } else {
            if let Some(prompt) = &spec.prompt {
                argv.extend(["--".into(), prompt.clone()]);
            }
            exec.then(|| "/dev/null".into())
        };
        Ok(LaunchPlan {
            argv,
            env,
            files,
            stdin,
            session_id: Some(sid),
            notes,
            secret_env,
        })
    }

    pub fn parse_observed(&self, argv: &[String]) -> Value {
        let end = argv.iter().position(|s| s == "--").unwrap_or(argv.len());
        let argv = &argv[..end];
        let value = |flag: &str| argv.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone());
        let mode = value("--permission-mode");
        let permission = if argv.iter().any(|s| s == "--dangerously-skip-permissions")
            || mode.as_deref() == Some("bypassPermissions")
        {
            "unattended"
        } else if mode.as_deref() == Some("auto") {
            "auto"
        } else {
            "ask"
        };
        json!({"model": value("--model"), "effort": value("--effort"), "permission": permission})
    }
}

fn exec_result(value: &Value) -> (&'static str, String) {
    let errors = text(&value["errors"]);
    if !errors.trim().is_empty() {
        return ("error", errors);
    }
    let result = string(&value["result"]);
    let subtype = value.get("subtype").map_or("success", string);
    let terminal = value.get("terminal_reason").map_or("completed", string);
    let stop = &value["stop_reason"];
    let reason = if subtype != "success" {
        subtype
    } else if value["is_error"] == true {
        result
    } else if terminal != "completed" {
        terminal
    } else if !stop.is_null() && stop != "end_turn" && stop != "stop_sequence" {
        string(stop)
    } else if value.get("is_error").is_none_or(Value::is_boolean) && !result.trim().is_empty() {
        return ("done", result.into());
    } else {
        ""
    };
    if reason.trim().is_empty() {
        return ("error", "Invalid Claude result".into());
    }
    ("error", reason.into())
}

impl Runtime for Claude {
    fn allocate_session(&self) -> Result<Option<String>, AdapterError> {
        let hex = crate::operations::random_hex(16)
            .map_err(|_| error("internal", "session allocation failed"))?;
        Ok(Some(format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        )))
    }

    fn launch(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError> {
        self.plan(spec, false)
    }
    fn resume(&self, spec: &LaunchSpec) -> Result<LaunchPlan, AdapterError> {
        self.plan(spec, true)
    }
    fn parse_exec_line(&self, line: &str) -> Option<ExecEvent> {
        let value: Value = serde_json::from_str(line).ok()?;
        let denials = &value["permission_denials"];
        let (kind, text) = match string(&value["type"]) {
            "system" if value["subtype"] == "init" => ("session", String::new()),
            "assistant" if value["error"].is_null() => {
                let text = session::assistant_text(&value["message"]["content"])?;
                (if text.is_empty() { "tool" } else { "message" }, text)
            }
            "result" if value["error"].is_null() => exec_result(&value),
            "assistant" | "error" | "result" => {
                let message = [
                    &value["error"]["message"],
                    &value["error"],
                    &value["message"],
                ]
                .into_iter()
                .filter_map(Value::as_str)
                .find(|s| !s.trim().is_empty())
                .unwrap_or("Claude stream error");
                ("error", message.into())
            }
            _ if value["usage"].is_object() => ("tokens", String::new()),
            _ => return None,
        };
        let (kind, text, outcome) =
            if value["type"] == "result" && denials.as_array().is_some_and(|a| !a.is_empty()) {
                ("denied", json_spaced(denials), Some((kind, text)))
            } else {
                (kind, text, None)
            };
        Some(ExecEvent {
            session_id: value["session_id"].as_str().map(String::from),
            kind: kind.into(),
            text,
            tokens: session::usage_tokens(&value["usage"], false),
            outcome,
        })
    }
}
