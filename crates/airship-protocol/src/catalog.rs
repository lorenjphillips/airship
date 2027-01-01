use crate::{CommandId, FRAMEWORK_API, MOVE_API, SCHEMA, VERSION};
use serde::Serialize;
use serde_json::{Value, json};
#[path = "catalog_data.rs"]
mod data;
pub use data::{COMMANDS, GLOBAL_FLAGS, GROUPS};

pub const MOBILE_GROUPS: &[&str] = &[
    "conversation-send",
    "dialog-read",
    "dialog-reply",
    "launch-read",
    "folders-read",
    "framework-read",
    "lane",
    "start",
    "queue-write",
    "live-settings",
    "session-title",
    "session-restart",
    "session-stop",
    "session-close",
    "transcript",
    "usage",
    "providers",
    "unit-commands",
    "interrupt",
    "refresh",
    "auto",
    "history-read",
    "history-resume",
    "search",
    "inspect",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ArgType {
    String,
    Int,
    Bool,
    Target,
    Host,
    Duration,
    Tokens,
    Enum,
    Json,
    Path,
    Argv,
    Flags,
}
#[derive(Clone, Copy, Debug)]
pub enum DefaultValue {
    None,
    String(&'static str),
    Integer(i64),
    Bool(bool),
    Strings(&'static [&'static str]),
}
impl DefaultValue {
    pub fn value(self) -> Option<Value> {
        match self {
            Self::None => None,
            Self::String(v) => Some(json!(v)),
            Self::Integer(v) => Some(json!(v)),
            Self::Bool(v) => Some(json!(v)),
            Self::Strings(v) => Some(json!(v)),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    Read,
    Write,
    Interactive,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Local,
    Remote,
    Fanout,
    Controller,
    Auto,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostFlag {
    Route,
    Param,
    None,
}
#[derive(Clone, Copy, Debug)]
pub enum Streaming {
    Never,
    Always,
    Flag(&'static str),
}
#[derive(Clone, Copy, Debug)]
pub struct ArgSpec {
    pub name: &'static str,
    pub flags: &'static [&'static str],
    pub kind: ArgType,
    pub required: bool,
    pub repeatable: bool,
    pub choices: Option<&'static [&'static str]>,
    pub dynamic_choices: Option<&'static str>,
    pub help: &'static str,
    pub default: DefaultValue,
    pub metavar: Option<&'static str>,
    pub nargs: Option<&'static str>,
    pub group: Option<&'static str>,
    pub operator_only: bool,
    pub operator_only_values: &'static [&'static str],
    pub agent_safe: bool,
}
impl ArgSpec {
    pub fn document(&self) -> Value {
        let mut value = json!({"name": self.name, "flags": self.flags, "type": self.kind, "required": self.required, "repeatable": self.repeatable, "help": self.help});
        if let Some(v) = self.choices {
            value["choices"] = json!(v);
        }
        if let Some(v) = self.dynamic_choices {
            value["dynamic_choices"] = json!(v);
        }
        if let Some(v) = self.default.value() {
            value["default"] = v;
        }
        if let Some(v) = self.group {
            value["group"] = json!(v);
        }
        if self.operator_only {
            value["operator_only"] = json!(true);
        }
        if !self.operator_only_values.is_empty() {
            value["operator_only_values"] = json!(self.operator_only_values);
        }
        if !self.agent_safe {
            value["agent_safe"] = json!(false);
        }
        value
    }
    pub fn value_name(&self) -> String {
        self.metavar.map(str::to_owned).unwrap_or_else(|| {
            self.choices.map(|v| v.join("|")).unwrap_or_else(|| {
                if self.flags.is_empty() {
                    self.name.into()
                } else {
                    self.name.to_uppercase().trim_end_matches('_').into()
                }
            })
        })
    }
}
#[derive(Clone, Copy, Debug)]
pub struct CommandSpec {
    pub id: CommandId,
    pub path: &'static [&'static str],
    pub summary: &'static str,
    pub args: &'static [ArgSpec],
    pub effects: Effect,
    pub agent_safe: bool,
    pub scope: Scope,
    pub streaming: Streaming,
    pub envelope: bool,
    pub output_schema: Option<&'static str>,
    pub exits: &'static [u8],
    pub internal: bool,
    pub group: &'static str,
    pub operator_only: bool,
    pub operator_flag: bool,
    pub host_flag: HostFlag,
    pub dry_run: bool,
    pub defaults: &'static [(&'static str, DefaultValue)],
    pub alias_of: Option<&'static [&'static str]>,
    pub passthrough: bool,
    pub reads_stdin: bool,
    pub required_groups: &'static [&'static str],
}
impl CommandSpec {
    pub fn effect_for(&self, arguments: &serde_json::Map<String, Value>) -> Effect {
        let writes = match self.id {
            CommandId::Doctor => ["repair", "canary", "live"]
                .iter()
                .any(|name| arguments.get(*name) == Some(&Value::Bool(true))),
            CommandId::FrameworkSettings => {
                arguments.get("value").is_some_and(|value| !value.is_null())
            }
            CommandId::Dialog => arguments
                .get("choose")
                .is_some_and(|value| !value.is_null()),
            _ => false,
        };
        if writes { Effect::Write } else { self.effects }
    }

    pub fn public(&self) -> bool {
        !self.internal && self.group != "runner"
    }
    pub fn usage(&self) -> String {
        let mut tokens = vec!["airship".to_owned(), self.id.wire().into()];
        let mut groups = Vec::new();
        for arg in self.args {
            if let Some(group) = arg.group {
                if groups.contains(&group) {
                    continue;
                }
                groups.push(group);
                let alternatives = self
                    .args
                    .iter()
                    .filter(|a| a.group == Some(group))
                    .map(argument_usage)
                    .collect::<Vec<_>>()
                    .join(" | ");
                tokens.push(if self.required_groups.contains(&group) {
                    format!("({alternatives})")
                } else {
                    format!("[{alternatives}]")
                });
            } else if arg.kind == ArgType::Flags {
                tokens.push("[--FLAG[=VALUE]]…".into());
            } else if arg.flags.is_empty() {
                let name = arg.metavar.unwrap_or(arg.name);
                tokens.push(if arg.kind == ArgType::Argv {
                    "-- ARGV…".into()
                } else if arg.required {
                    format!("<{name}>{}", if arg.nargs == Some("+") { "…" } else { "" })
                } else {
                    format!(
                        "[<{name}>]{}",
                        if arg.nargs == Some("*") { "…" } else { "" }
                    )
                });
            } else {
                let token = argument_usage(arg);
                tokens.push(if arg.required {
                    token
                } else {
                    format!("[{token}]{}", if arg.repeatable { "..." } else { "" })
                });
            }
        }
        tokens.join(" ")
    }
    pub fn document(&self) -> Value {
        let operator_only_when: Vec<String> = self
            .args
            .iter()
            .flat_map(|a| {
                let flag = a.flags.first().copied().unwrap_or(a.name);
                let mut values = Vec::new();
                if a.operator_only {
                    values.push(flag.into());
                }
                values.extend(a.operator_only_values.iter().map(|v| {
                    if let Some(v) = v.strip_prefix('!') {
                        format!("{flag}!={v}")
                    } else {
                        format!("{flag}={v}")
                    }
                }));
                values
            })
            .collect();
        let streaming = match self.streaming {
            Streaming::Never => json!(false),
            Streaming::Always => json!(true),
            Streaming::Flag(flag) => json!(flag),
        };
        json!({"path": self.path, "usage": self.usage(), "summary": self.summary, "group": self.group, "args": self.args.iter().map(ArgSpec::document).collect::<Vec<_>>(), "effects": self.effects, "agent_safe": self.agent_safe, "operator_only": self.operator_only, "operator_only_when": operator_only_when, "operator_flag": self.operator_flag, "scope": self.scope, "streaming": streaming, "envelope": self.envelope, "output_schema": self.output_schema, "exits": self.exits, "internal": self.internal, "dry_run": self.dry_run, "alias_of": self.alias_of, "required_groups": self.required_groups})
    }
}
fn argument_usage(arg: &ArgSpec) -> String {
    let flag = arg
        .flags
        .iter()
        .rev()
        .find(|f| f.starts_with("--"))
        .copied()
        .unwrap_or(arg.name);
    if arg.kind == ArgType::Bool {
        flag.into()
    } else {
        format!("{flag} {}", arg.value_name())
    }
}
pub fn find(path: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|c| c.id.wire() == path)
}
pub fn document(include_all: bool) -> Value {
    json!({"version": VERSION, "schema": SCHEMA, "framework_api": FRAMEWORK_API, "move_api": MOVE_API, "global_flags": GLOBAL_FLAGS.iter().map(ArgSpec::document).collect::<Vec<_>>(), "groups": GROUPS.iter().map(|(name, title)| json!({"name": name, "title": title})).collect::<Vec<_>>(), "commands": COMMANDS.iter().filter(|c| include_all || c.public()).map(CommandSpec::document).collect::<Vec<_>>()})
}
pub fn help() -> Value {
    json!({"commands": COMMANDS.iter().filter(|c| c.public()).map(|c| json!({"path": c.path, "summary": c.summary, "group": c.group, "usage": c.usage()})).collect::<Vec<_>>(), "global_flags": GLOBAL_FLAGS.iter().map(ArgSpec::document).collect::<Vec<_>>()})
}
