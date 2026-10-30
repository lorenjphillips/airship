use airship_protocol::{
    CommandId, FRAMEWORK_API, MOVE_API, SCHEMA, VERSION,
    catalog::{self, ArgSpec, ArgType, CommandSpec, DefaultValue, GLOBAL_FLAGS, HostFlag, Scope},
    public::{Envelope, ErrorRecord},
    schema,
};
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command, builder::ValueParser};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn duration(value: &str) -> Result<String, String> {
    let digits = value.strip_suffix(['s', 'm', 'h']).unwrap_or(value);
    match digits.parse::<f64>() {
        Ok(n) if n.is_finite() && n >= 0.0 => Ok(value.into()),
        _ => Err(format!("invalid duration: {value}")),
    }
}
fn argument(spec: &ArgSpec) -> Arg {
    let mut arg = Arg::new(spec.name).help(spec.help).required(spec.required);
    if spec.flags.is_empty() {
        arg = match spec.nargs {
            Some("*") => arg.num_args(0..),
            Some("+") => arg.num_args(1..),
            Some("?") => arg.num_args(1),
            _ => arg.num_args(1),
        };
        if spec.kind == ArgType::Argv {
            arg = arg.last(true).num_args(0..).required(false);
        }
    } else {
        for flag in spec.flags {
            if let Some(long) = flag.strip_prefix("--") {
                arg = arg.long(long);
            } else if let Some(short) = flag.strip_prefix('-').and_then(|v| v.chars().next()) {
                arg = arg.short(short);
            }
        }
        arg = if spec.kind == ArgType::Bool {
            arg.action(ArgAction::SetTrue)
        } else if spec.repeatable {
            arg.action(ArgAction::Append)
        } else {
            arg.action(ArgAction::Set)
        };
    }
    if let Some(choices) = spec.choices {
        arg = arg.value_parser(choices.to_vec());
    } else if !spec.flags.is_empty() && spec.kind == ArgType::Int {
        arg = arg
            .allow_negative_numbers(true)
            .value_parser(ValueParser::new(|v: &str| {
                v.parse::<i64>()
                    .map(|_| v.to_owned())
                    .map_err(|_| format!("invalid integer: {v}"))
            }));
    } else if spec.kind == ArgType::Duration {
        arg = arg.value_parser(ValueParser::new(duration));
    }
    match spec.default {
        DefaultValue::String(v) => arg = arg.default_value(v),
        DefaultValue::Integer(v) => arg = arg.default_value(v.to_string()),
        DefaultValue::Bool(true) => arg = arg.default_value("true"),
        DefaultValue::Bool(false) | DefaultValue::None | DefaultValue::Strings(_) => {}
    }
    arg
}
pub fn command_parser(spec: &CommandSpec) -> Command {
    let mut parser = Command::new(spec.id.wire())
        .disable_help_flag(true)
        .disable_version_flag(true)
        .no_binary_name(true)
        .args_override_self(true);
    let mut groups = BTreeSet::new();
    for arg in spec.args.iter().chain(GLOBAL_FLAGS) {
        parser = parser.arg(argument(arg));
        if let Some(group) = arg.group {
            groups.insert(group);
        }
    }
    for group in groups {
        parser = parser.group(
            ArgGroup::new(format!("group:{group}"))
                .args(
                    spec.args
                        .iter()
                        .filter(|a| a.group == Some(group))
                        .map(|a| a.name),
                )
                .required(spec.required_groups.contains(&group)),
        );
    }
    parser
}
fn bool_arg(matches: &ArgMatches, name: &str) -> bool {
    matches
        .try_get_one::<bool>(name)
        .ok()
        .flatten()
        .copied()
        .unwrap_or(false)
}
fn strings(matches: &ArgMatches, name: &str) -> Vec<String> {
    matches
        .try_get_many::<String>(name)
        .ok()
        .flatten()
        .map(|v| v.cloned().collect())
        .unwrap_or_default()
}
fn usage(code: &str, message: String, hint: Option<&str>) -> ErrorRecord {
    let mut error =
        ErrorRecord::registered(code, &message).unwrap_or_else(|| ErrorRecord::usage(message));
    error.hint = hint.map(str::to_owned);
    error
}
fn validate_globals(spec: &CommandSpec, matches: &ArgMatches) -> Result<(), ErrorRecord> {
    if bool_arg(matches, "dry_run") && !spec.dry_run {
        return Err(ErrorRecord::usage(format!(
            "`{}` does not take --dry-run (it changes nothing)",
            spec.id.wire()
        )));
    }
    if let Some(host) = strings(matches, "host").first() {
        if spec.host_flag == HostFlag::None {
            return Err(ErrorRecord::usage(format!(
                "`{}` does not take --host",
                spec.id.wire()
            )));
        }
        if host.is_empty()
            || host.len() > 32
            || !host
                .chars()
                .all(|v| v.is_ascii_lowercase() || v.is_ascii_digit() || v == '-')
            || host.starts_with('-')
        {
            return Err(usage(
                "invalid_value",
                format!("invalid host id: {host:?}"),
                None,
            ));
        }
        if host == "all"
            && spec.scope != Scope::Fanout
            && !matches!(spec.id, CommandId::ConfigPush | CommandId::FrameworkUse)
        {
            return Err(ErrorRecord::usage(format!(
                "`{}` does not fan out; pass one host",
                spec.id.wire()
            )));
        }
        if host == "auto" && spec.scope != Scope::Auto {
            return Err(ErrorRecord::usage(
                "--host auto only applies to commands that start units",
            ));
        }
    }
    Ok(())
}
fn resolve(args: &[String]) -> Result<(&'static CommandSpec, Vec<String>), ErrorRecord> {
    let mut index = 0;
    let mut leading = Vec::new();
    while let Some(token) = args.get(index) {
        if token == "-h" || token == "--help" {
            leading.push(token.clone());
            index += 1;
            continue;
        }
        let Some(spec) = GLOBAL_FLAGS.iter().find(|a| {
            a.flags
                .iter()
                .any(|flag| token == flag || token.starts_with(&format!("{flag}=")))
        }) else {
            break;
        };
        leading.push(token.clone());
        index += 1;
        if spec.kind != ArgType::Bool && !token.contains('=') {
            let value = args
                .get(index)
                .ok_or_else(|| ErrorRecord::usage(format!("{token} requires a value")))?;
            leading.push(value.clone());
            index += 1;
        }
    }
    if leading.iter().any(|v| v == "--version" || v == "-V") {
        if index != args.len() {
            return Err(ErrorRecord::usage("--version takes no command"));
        }
        leading.retain(|v| v != "--version" && v != "-V");
        return catalog::find("version")
            .map(|s| (s, leading))
            .ok_or_else(|| ErrorRecord::usage("version unavailable"));
    }
    let remaining = &args[index..];
    let found = catalog::COMMANDS
        .iter()
        .filter(|c| {
            remaining.starts_with(&c.path.iter().map(|v| (*v).into()).collect::<Vec<String>>())
        })
        .max_by_key(|c| c.path.len());
    if remaining.is_empty() {
        return catalog::find("help")
            .map(|s| {
                (
                    s,
                    leading
                        .into_iter()
                        .filter(|v| v != "--help" && v != "-h")
                        .collect(),
                )
            })
            .ok_or_else(|| ErrorRecord::usage("help unavailable"));
    }
    let spec = found.ok_or_else(|| {
        usage(
            "bad_args",
            format!("unknown command: {}", remaining[0]),
            Some("airship commands"),
        )
    })?;
    let tail = &remaining[spec.path.len()..];
    if leading
        .iter()
        .chain(tail.iter().take_while(|v| v.as_str() != "--"))
        .any(|v| v == "--help" || v == "-h")
    {
        let mut help_args: Vec<String> = spec.path.iter().map(|v| (*v).into()).collect();
        if args.iter().any(|v| v == "--json") {
            help_args.push("--json".into());
        }
        return catalog::find("help")
            .map(|s| (s, help_args))
            .ok_or_else(|| ErrorRecord::usage("help unavailable"));
    }
    leading.extend_from_slice(tail);
    Ok((spec, leading))
}
fn parser_arguments(spec: &CommandSpec, tail: Vec<String>) -> Vec<String> {
    if !spec.passthrough {
        return tail;
    }
    let options: Vec<&ArgSpec> = spec
        .args
        .iter()
        .chain(GLOBAL_FLAGS)
        .filter(|a| !a.flags.is_empty())
        .collect();
    let positional_count = spec
        .args
        .iter()
        .filter(|a| a.flags.is_empty() && a.kind != ArgType::Argv)
        .count();
    let mut positional_used = 0;
    let mut arguments = Vec::new();
    let mut tokens = tail.into_iter().peekable();
    while let Some(token) = tokens.next() {
        let name = token.split('=').next().unwrap_or(&token);
        if let Some(option) = options.iter().find(|a| a.flags.contains(&name)) {
            let needs_value = option.kind != ArgType::Bool && !token.contains('=');
            arguments.push(token);
            if needs_value && let Some(value) = tokens.next() {
                arguments.push(value);
            }
        } else if token.starts_with('-') {
            if !token.contains('=')
                && positional_used >= positional_count
                && tokens.peek().is_some_and(|v| !v.starts_with('-'))
            {
                tokens.next();
            }
        } else if positional_used < positional_count {
            positional_used += 1;
            arguments.push(token);
        }
    }
    arguments
}
pub fn execute(args: &[String], include_test_runtime: bool) -> Envelope {
    let resolved = resolve(args);
    let command = resolved.as_ref().map(|(s, _)| s.id.wire()).unwrap_or("");
    let result = resolved.and_then(|(spec, tail)| {
        let matches = command_parser(spec)
            .try_get_matches_from(parser_arguments(spec, tail))
            .map_err(|e| {
                usage(
                    "bad_args",
                    e.to_string(),
                    Some(&format!("airship help {}", spec.id.wire())),
                )
            })?;
        validate_globals(spec, &matches)?;
        dispatch(spec.id, &matches, include_test_runtime)
    });
    match result {
        Ok(data) => Envelope::success(command, "local", data),
        Err(error) => Envelope::failure(command, "local", error),
    }
}
fn offline_choices(mut document: Value, include_test_runtime: bool) -> Value {
    fn expand(arg: &mut Value, include_test_runtime: bool) {
        let choices = match arg["dynamic_choices"].as_str() {
            Some("hosts") => Some(json!(["local"])),
            Some("hosts+auto") => Some(json!(["local", "auto"])),
            Some("hosts+all") => Some(json!(["local", "all"])),
            Some("hosts+auto+all") => Some(json!(["local", "auto", "all"])),
            Some("runtimes") => Some(if include_test_runtime {
                json!(["claude", "codex", "stub"])
            } else {
                json!(["claude", "codex"])
            }),
            Some("roles") => Some(json!([
                "orchestrator",
                "build",
                "review",
                "resolve",
                "gate"
            ])),
            Some("tiers") => Some(json!(["fast", "balanced", "best", "max"])),
            Some("units" | "panes" | "decisions" | "moves" | "models") => Some(json!([])),
            _ => None,
        };
        if let Some(choices) = choices {
            arg["choices"] = choices;
        }
    }
    if let Some(flags) = document["global_flags"].as_array_mut() {
        for arg in flags {
            expand(arg, include_test_runtime);
        }
    }
    if let Some(commands) = document["commands"].as_array_mut() {
        for command in commands {
            let start = command["path"] == json!(["start"]);
            if let Some(args) = command["args"].as_array_mut() {
                for arg in args {
                    expand(arg, include_test_runtime);
                    if start && arg["name"] == "role" {
                        arg["choices"] = json!([
                            "orchestrator",
                            "lane",
                            "agent",
                            "build",
                            "review",
                            "resolve",
                            "gate"
                        ]);
                    }
                }
            }
        }
    }
    document
}
fn dispatch(
    id: CommandId,
    matches: &ArgMatches,
    include_test_runtime: bool,
) -> Result<Value, ErrorRecord> {
    match id {
        CommandId::Version => Ok(
            json!({"version": VERSION, "schema": SCHEMA, "framework_api": FRAMEWORK_API, "move_api": MOVE_API, "python": null, "platform": if cfg!(target_os = "macos") { "darwin" } else { std::env::consts::OS }, "zipapp": false}),
        ),
        CommandId::Commands => Ok(offline_choices(
            catalog::document(bool_arg(matches, "all")),
            include_test_runtime,
        )),
        CommandId::Help => {
            let path = strings(matches, "command").join(" ");
            if path.is_empty() {
                Ok(catalog::help())
            } else {
                catalog::find(&path)
                    .map(|s| json!({"command": s.document()}))
                    .ok_or_else(|| {
                        usage(
                            "bad_args",
                            format!("unknown command: {path}"),
                            Some("airship commands"),
                        )
                    })
            }
        }
        CommandId::Schema => match strings(matches, "name").first() {
            None => Ok(
                json!({"schemas": schema::SCHEMAS.iter().map(|(name, _)| name).collect::<Vec<_>>()}),
            ),
            Some(name) => schema::find(name)
                .ok_or_else(|| {
                    usage(
                        "invalid_value",
                        format!("unknown schema: '{name}'"),
                        Some("airship schema (lists every name)"),
                    )
                })
                .and_then(|s| {
                    serde_json::from_str(s).map_err(|e| usage("internal", e.to_string(), None))
                }),
        },
        CommandId::Guide
        | CommandId::UnitCommands
        | CommandId::Whoami
        | CommandId::Doctor
        | CommandId::Init
        | CommandId::Uninstall
        | CommandId::Tour
        | CommandId::HostSetupPrompt
        | CommandId::HostPropose
        | CommandId::HostApprove
        | CommandId::HostAdd
        | CommandId::HostLs
        | CommandId::HostShow
        | CommandId::HostCheck
        | CommandId::HostDeploy
        | CommandId::HostSet
        | CommandId::HostPermissions
        | CommandId::HostRm
        | CommandId::ConfigGet
        | CommandId::ConfigSet
        | CommandId::ConfigUnset
        | CommandId::ConfigPush
        | CommandId::ConfigValidate
        | CommandId::RepoLs
        | CommandId::RepoTrust
        | CommandId::RepoUntrust
        | CommandId::SkillInstall
        | CommandId::ServerStatus
        | CommandId::ServerEnsure
        | CommandId::ServerRehost
        | CommandId::MobileServe
        | CommandId::RuntimesLs
        | CommandId::RuntimesSignInStatus
        | CommandId::RuntimesSignIn
        | CommandId::InternalSignIn
        | CommandId::ModelsLs
        | CommandId::ModelsDefaults
        | CommandId::ModelsUse
        | CommandId::ModelsCtx
        | CommandId::ProvidersAdd
        | CommandId::ProvidersLs
        | CommandId::ProvidersRm
        | CommandId::ProvidersKey
        | CommandId::ProvidersTest
        | CommandId::ProvidersModels
        | CommandId::InternalProviderExec
        | CommandId::TiersLs
        | CommandId::RoleLs
        | CommandId::FrameworkLs
        | CommandId::FrameworkShow
        | CommandId::FrameworkDescribe
        | CommandId::FrameworkUse
        | CommandId::FrameworkNew
        | CommandId::FrameworkEject
        | CommandId::FrameworkDiff
        | CommandId::FrameworkValidate
        | CommandId::FrameworkSettings
        | CommandId::Usage
        | CommandId::Status
        | CommandId::Ls
        | CommandId::Show
        | CommandId::Peek
        | CommandId::Transcript
        | CommandId::Search
        | CommandId::Wait
        | CommandId::HistoryLs
        | CommandId::DecisionsLs
        | CommandId::DecisionsGet
        | CommandId::DecisionsResolve
        | CommandId::Dialog
        | CommandId::Start
        | CommandId::Adopt
        | CommandId::Release
        | CommandId::Send
        | CommandId::Interrupt
        | CommandId::QueueLs
        | CommandId::QueueCancel
        | CommandId::QueueEdit
        | CommandId::QueueReorder
        | CommandId::Upload
        | CommandId::Attach
        | CommandId::Stop
        | CommandId::Restart
        | CommandId::Refresh
        | CommandId::Close
        | CommandId::Rename
        | CommandId::Auto
        | CommandId::Set
        | CommandId::HistoryResume
        | CommandId::HistoryForget
        | CommandId::Reap
        | CommandId::Lane
        | CommandId::LaneRun
        | CommandId::LaneLs
        | CommandId::LaneStop
        | CommandId::LaneReap
        | CommandId::Ask
        | CommandId::Answer
        | CommandId::Move
        | CommandId::MoveCheck
        | CommandId::MoveLs
        | CommandId::MoveShow
        | CommandId::MoveWait
        | CommandId::MoveResume
        | CommandId::MoveCancel
        | CommandId::MoveRollback
        | CommandId::Evacuate
        | CommandId::Exec
        | CommandId::Hook
        | CommandId::Tick
        | CommandId::InternalClear
        | CommandId::InternalFinish
        | CommandId::InternalRehydrate
        | CommandId::InternalHostApply
        | CommandId::InternalUpload
        | CommandId::InternalMoveCheckSource
        | CommandId::InternalMoveCheckDest
        | CommandId::InternalMoveReserve
        | CommandId::InternalMoveExport
        | CommandId::InternalMoveSend
        | CommandId::InternalMoveRecv
        | CommandId::InternalMovePrepare
        | CommandId::InternalMoveFence
        | CommandId::InternalMoveCommit
        | CommandId::InternalMoveRelease
        | CommandId::InternalMoveFinalize
        | CommandId::InternalMoveAbort
        | CommandId::InternalMoveRollback
        | CommandId::InternalMoveCancel
        | CommandId::InternalMoveShow
        | CommandId::InternalMoveUnits
        | CommandId::InternalMoveGc
        | CommandId::InternalStubTui => Err(ErrorRecord::not_implemented(id.wire())),
    }
}
pub fn render(envelope: &Envelope, json_mode: bool, raw_schema: bool) -> String {
    if raw_schema
        && envelope.ok
        && envelope.command == "schema"
        && envelope.data.get("$schema").is_some()
    {
        return serde_json::to_string_pretty(&envelope.data).unwrap_or_default();
    }
    if json_mode {
        return serde_json::to_string(envelope)
            .unwrap_or_else(|e| format!("serialization failed: {e}"));
    }
    if let Some(error) = &envelope.error {
        return format!(
            "error: {} [{}]{}",
            error.message,
            error.code,
            error
                .hint
                .as_ref()
                .map(|h| format!("\n  hint: {h}"))
                .unwrap_or_default()
        );
    }
    if envelope.command == "version" {
        return envelope.data["version"].as_str().unwrap_or(VERSION).into();
    }
    if let Some(command) = envelope.data.get("command") {
        return format!(
            "{}\n{}",
            command["usage"].as_str().unwrap_or(""),
            command["summary"].as_str().unwrap_or("")
        );
    }
    if let Some(commands) = envelope.data["commands"].as_array() {
        return commands
            .iter()
            .map(|c| {
                format!(
                    "{}\n  {}",
                    c["usage"].as_str().unwrap_or(""),
                    c["summary"].as_str().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    if let Some(schemas) = envelope.data["schemas"].as_array() {
        return schemas
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
    }
    serde_json::to_string_pretty(&envelope.data).unwrap_or_default()
}
