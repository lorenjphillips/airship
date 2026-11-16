use airship_engine::config::{self, Config};
use airship_protocol::{
    CommandId, FRAMEWORK_API, MOVE_API, SCHEMA, VERSION,
    catalog::{self, ArgSpec, ArgType, CommandSpec, DefaultValue, GLOBAL_FLAGS, HostFlag, Scope},
    public::{Envelope, ErrorRecord},
    schema,
};
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Command, builder::ValueParser};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

fn duration(value: &str) -> Result<String, String> {
    let text = value.trim();
    let number = ["ms", "s", "m", "h", "d"]
        .iter()
        .find_map(|unit| text.strip_suffix(unit))
        .unwrap_or(text)
        .trim_end();
    let mut parts = number.split('.');
    let integer = parts.next().unwrap_or("");
    let fraction = parts.next();
    if !integer.is_empty()
        && integer.bytes().all(|c| c.is_ascii_digit())
        && fraction.is_none_or(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        && parts.next().is_none()
    {
        Ok(value.into())
    } else {
        Err(format!("invalid duration: {value}"))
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
pub(crate) fn resolve(args: &[String]) -> Result<(&'static CommandSpec, Vec<String>), ErrorRecord> {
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
    execute_at(
        args,
        include_test_runtime,
        &config::home(),
        std::env::var("AIRSHIP_FRAMEWORK").ok().as_deref(),
    )
}
pub fn execute_with_home(args: &[String], include_test_runtime: bool, home: &Path) -> Envelope {
    execute_at(args, include_test_runtime, home, None)
}
fn execute_at(
    args: &[String],
    include_test_runtime: bool,
    home: &Path,
    framework_override: Option<&str>,
) -> Envelope {
    let mut config = None;
    let mut service_envelope = None;
    let mut framework = FrameworkChoices::default();
    let resolved = resolve(args);
    let command = resolved.as_ref().map(|(s, _)| s.id.wire()).unwrap_or("");
    let result = resolved.and_then(|(spec, tail)| {
        let mut prefix = args.iter();
        let mut leading_host = false;
        while let Some(token) = prefix.next() {
            let Some(global) = GLOBAL_FLAGS.iter().find(|arg| {
                arg.flags
                    .iter()
                    .any(|flag| token == flag || token.starts_with(&format!("{flag}=")))
            }) else {
                break;
            };
            leading_host |= global.name == "host";
            if global.kind != ArgType::Bool && !token.contains('=') {
                prefix.next();
            }
        }
        if leading_host
            && tail
                .iter()
                .take_while(|s| s.as_str() != "--")
                .filter(|s| s.as_str() == "--host" || s.starts_with("--host="))
                .count()
                > 1
        {
            return Err(ErrorRecord::usage("--host given twice"));
        }
        let matches = command_parser(spec)
            .try_get_matches_from(parser_arguments(spec, tail))
            .map_err(|e| {
                usage(
                    "bad_args",
                    e.to_string(),
                    Some(&format!("airship help {}", spec.id.wire())),
                )
            })?;
        if let Err(error) = validate_globals(spec, &matches) {
            config = Config::load(home).ok();
            return Err(error);
        }
        if spec.id == CommandId::InternalRuntimeHelper {
            let socket = strings(&matches, "socket")
                .first()
                .cloned()
                .unwrap_or_default();
            let nonce = strings(&matches, "nonce")
                .first()
                .cloned()
                .unwrap_or_default();
            crate::client::runtime()?
                .block_on(airship_engine::host::probe::helper(
                    Path::new(&socket),
                    &nonce,
                ))
                .map_err(|_| ErrorRecord::usage("runtime helper failed"))?;
            return Ok(json!({"completed":true}));
        }
        if spec.id == CommandId::ConfigValidate {
            config = Config::load(home).ok();
            if strings(&matches, "host").first().is_some_and(|host| {
                host != config
                    .as_ref()
                    .map_or("local", |config| config.host.as_str())
            }) {
                let loaded = Config::load(home)?;
                let envelope = crate::client::execute(home, &loaded, invocation(spec, &matches));
                service_envelope = Some(envelope.clone());
                return Ok(envelope.data);
            }
            return Ok(config::document::validation(home));
        }
        if spec.id == CommandId::ConfigGet && bool_arg(&matches, "raw") {
            config = Config::load(home).ok();
            let path = home.join(if home.join("config.json").exists() {
                "config.json"
            } else {
                "host.json"
            });
            let source = match std::fs::read_to_string(path) {
                Ok(source) => source,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".into(),
                Err(error) => {
                    return Err(config::document::error("config_invalid", error.to_string()));
                }
            };
            return Ok(json!({"raw":source}));
        }
        if matches!(
            spec.id,
            CommandId::MigrateCheck
                | CommandId::MigrateApply
                | CommandId::MigrateStatus
                | CommandId::MigrateAbort
        ) {
            config = Config::load(home).ok();
            return crate::migration::run(
                home,
                config.as_ref().map_or("local", |value| value.host.as_str()),
                invocation(spec, &matches),
            );
        }
        if spec.id == CommandId::HostSetupPrompt {
            config = Some(Config::load(home)?);
            let request = invocation(spec, &matches);
            return crate::service::host_cmds::setup_prompt_for_home(
                home,
                request
                    .arguments
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                request
                    .arguments
                    .get("runtime")
                    .and_then(Value::as_str)
                    .unwrap_or("claude"),
            );
        }
        if spec.id == CommandId::Doctor {
            let loaded = Config::load(home).unwrap_or_else(|_| Config {
                host: "local".into(),
                hosts: vec!["local".into()],
                framework: "none".into(),
                warnings: Vec::new(),
            });
            let request = invocation(spec, &matches);
            let local = request
                .options
                .get("host")
                .and_then(Value::as_str)
                .is_none_or(|host| host == loaded.host);
            let response = crate::client::execute(home, &loaded, request.clone());
            let response = if local
                && response
                    .error
                    .as_ref()
                    .is_some_and(|error| error.code == "service_unavailable")
            {
                crate::service::doctor::offline(home, &loaded.host, &request)?
            } else {
                response
            };
            config = Some(loaded);
            service_envelope = Some(response.clone());
            return Ok(response.data);
        }
        let mut loaded = Config::load(home)?;
        if let Some(name) = framework_override.filter(|s| !s.is_empty()) {
            loaded.framework = name.into();
        }
        let status_framework = spec.id == CommandId::Status && framework_override.is_none();
        if !status_framework {
            framework = framework_choices(&loaded.framework, home);
        }
        config = Some(loaded);
        if !matches!(
            spec.id,
            CommandId::Help | CommandId::Version | CommandId::Commands | CommandId::Schema
        ) {
            let loaded = config
                .as_ref()
                .ok_or_else(|| usage("internal", "config unavailable".into(), None))?;
            match spec.id {
                CommandId::Attach => {
                    return crate::attach::run(home, loaded, invocation(spec, &matches));
                }
                CommandId::Wait => return crate::attach::wait(home, invocation(spec, &matches)),
                _ => {}
            }
            let envelope = crate::client::execute(home, loaded, invocation(spec, &matches));
            if status_framework {
                framework = status_framework_choices(&envelope, &loaded.host)
                    .unwrap_or_else(|| framework_choices(&loaded.framework, home));
            }
            service_envelope = Some(envelope.clone());
            return Ok(envelope.data);
        }
        dispatch(
            spec.id,
            &matches,
            include_test_runtime,
            config.as_ref(),
            &framework,
        )
    });
    let host = config.as_ref().map_or("local", |c| c.host.as_str());
    let envelope = match result {
        Ok(data) => Envelope::success(command, host, data),
        Err(error) => Envelope::failure(command, host, error),
    };
    let mut envelope = service_envelope.unwrap_or(envelope);
    if command == "wait"
        && let Some(error) = &envelope.error
        && let Some(data) = error.details.get("data")
    {
        envelope.data = data.clone();
    }
    envelope.warnings.extend(framework.warnings);
    if let Some(config) = config {
        envelope.warnings.extend(config.warnings);
    }
    envelope
}
fn offline_choices(
    mut document: Value,
    include_test_runtime: bool,
    config: Option<&Config>,
    framework: &FrameworkChoices,
) -> Value {
    fn expand(
        arg: &mut Value,
        include_test_runtime: bool,
        config: Option<&Config>,
        framework: &FrameworkChoices,
    ) {
        let choices = match arg["dynamic_choices"].as_str() {
            Some(name) if name.starts_with("hosts") => {
                let mut hosts =
                    config.map_or_else(|| vec!["local".to_owned()], |c| c.hosts.clone());
                hosts.extend(name.split('+').skip(1).map(str::to_owned));
                Some(json!(hosts))
            }
            Some("runtimes") => Some(if include_test_runtime {
                json!(["claude", "codex", "stub"])
            } else {
                json!(["claude", "codex"])
            }),
            Some("roles") => Some(json!(framework.roles)),
            Some("tiers") => Some(json!(framework.tiers)),
            Some("units" | "panes" | "decisions" | "moves" | "models") => Some(json!([])),
            _ => None,
        };
        if let Some(choices) = choices {
            arg["choices"] = choices;
        }
    }
    if let Some(flags) = document["global_flags"].as_array_mut() {
        for arg in flags {
            expand(arg, include_test_runtime, config, framework);
        }
    }
    if let Some(commands) = document["commands"].as_array_mut() {
        for command in commands {
            let start = command["path"] == json!(["start"]);
            if let Some(args) = command["args"].as_array_mut() {
                for arg in args {
                    expand(arg, include_test_runtime, config, framework);
                    if start && arg["name"] == "role" {
                        let mut roles =
                            vec!["orchestrator".to_owned(), "lane".into(), "agent".into()];
                        for role in &framework.roles {
                            if !roles.contains(role) {
                                roles.push(role.clone());
                            }
                        }
                        arg["choices"] = json!(roles);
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
    config: Option<&Config>,
    framework: &FrameworkChoices,
) -> Result<Value, ErrorRecord> {
    match id {
        CommandId::Version => Ok(
            json!({"version": VERSION, "schema": SCHEMA, "framework_api": FRAMEWORK_API, "move_api": MOVE_API, "python": null, "platform": if cfg!(target_os = "macos") { "darwin" } else { std::env::consts::OS }, "zipapp": false}),
        ),
        CommandId::Commands => Ok(offline_choices(
            catalog::document(bool_arg(matches, "all")),
            include_test_runtime,
            config,
            framework,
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
        CommandId::Folders | CommandId::Projects | CommandId::LaunchOptions => Err(usage(
            "service_unavailable",
            "Folder and launch discovery requires the selected host service".into(),
            Some("airship service run"),
        )),
        CommandId::CheckpointLs
        | CommandId::CheckpointCapture
        | CommandId::CheckpointSync
        | CommandId::CheckpointRestore
        | CommandId::InternalCheckpointExport
        | CommandId::MigrateCheck
        | CommandId::MigrateApply
        | CommandId::MigrateStatus
        | CommandId::MigrateAbort
        | CommandId::ServiceRun
        | CommandId::ServiceStatus
        | CommandId::ServiceEnsure
        | CommandId::ServiceStop
        | CommandId::OperationShow
        | CommandId::OperationLs
        | CommandId::Guide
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
        | CommandId::AccountsLs
        | CommandId::AccountsAdd
        | CommandId::AccountsDefault
        | CommandId::AccountsRm
        | CommandId::AccountsSignIn
        | CommandId::InternalSignIn
        | CommandId::InternalRuntimeHelper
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
        | CommandId::InternalProviderInUse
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
    if envelope.ok && envelope.command == "host setup-prompt" {
        return envelope.data["prompt"].as_str().unwrap_or_default().into();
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
    if matches!(envelope.command.as_str(), "guide" | "skill install")
        && let Some(text) = envelope.data["text"].as_str()
    {
        return text.into();
    }
    if envelope.command == "version" {
        return envelope.data["version"].as_str().unwrap_or(VERSION).into();
    }
    if envelope.command == "peek" {
        return envelope.data["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
    }
    if envelope.command == "ls"
        && let Some(units) = envelope.data["units"].as_array()
    {
        return units
            .iter()
            .map(|unit| {
                let name = unit["id"]
                    .as_str()
                    .or_else(|| unit["name"].as_str())
                    .unwrap_or_default();
                let moving = &unit["move"];
                if moving["state"] == "active" {
                    let destination = moving["to"].as_str().unwrap_or_default();
                    let waiting = moving["wait_reason"]
                        .as_str()
                        .filter(|reason| !reason.is_empty())
                        .map(|reason| format!(" (waiting: {reason})"))
                        .unwrap_or_default();
                    format!("{name}  moving → {destination}{waiting}")
                } else {
                    let activity = unit["activity"].as_str().unwrap_or("unknown");
                    let reason = moving["error"]
                        .as_str()
                        .or_else(|| unit["reason"].as_str())
                        .filter(|reason| !reason.is_empty())
                        .map(|reason| format!(" ({reason})"))
                        .unwrap_or_default();
                    format!("{name}  {activity}{reason}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    if let Some(command) = envelope.data.get("command") {
        let mut lines = vec![
            command["usage"].as_str().unwrap_or("").to_owned(),
            command["summary"].as_str().unwrap_or("").to_owned(),
        ];
        if let Some(arguments) = command["args"].as_array() {
            for arg in arguments {
                let flags = arg["flags"]
                    .as_array()
                    .map(|v| {
                        v.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                lines.push(format!(
                    "  {}  {}",
                    if flags.is_empty() {
                        arg["name"].as_str().unwrap_or("")
                    } else {
                        &flags
                    },
                    arg["help"].as_str().unwrap_or("")
                ));
            }
        }
        for arg in GLOBAL_FLAGS {
            lines.push(format!("  {}  {}", arg.flags.join(", "), arg.help));
        }
        return lines.join("\n");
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

#[cfg(test)]
mod move_render_tests {
    use super::*;

    #[test]
    fn status_uses_verified_host_framework_warnings_and_falls_back_on_errors() {
        let mut envelope = Envelope::success(
            "status",
            "fixture-host",
            json!({"hosts":[{"id":"fixture-host","framework":{"identity":"synthetic@1","errors":[],"warnings":[{"code":"framework_changed","message":"Synthetic change","hint":null}]}}]}),
        );
        let warnings =
            status_framework_choices(&envelope, "fixture-host").map(|choices| choices.warnings);
        assert_eq!(warnings.as_ref().map(Vec::len), Some(1));
        assert_eq!(
            warnings.as_ref().map(|rows| rows[0].code.as_str()),
            Some("framework_changed")
        );
        assert!(status_framework_choices(&envelope, "other-host").is_none());
        envelope.data["hosts"][0]["framework"]["errors"] = json!([{"message":"unavailable"}]);
        assert!(status_framework_choices(&envelope, "fixture-host").is_none());
        envelope.data["hosts"][0]["framework"]["errors"] = json!([]);
        envelope.ok = false;
        assert!(status_framework_choices(&envelope, "fixture-host").is_none());
    }

    #[test]
    fn moving_units_explain_waits_and_keep_json_unchanged() -> Result<(), serde_json::Error> {
        let envelope = Envelope::success(
            "ls",
            "fixture-host",
            serde_json::json!({"units":[{"id":"fixture-host:worker","activity":"working","move":{"state":"active","to":"destination","wait_reason":"workspace operation"}}]}),
        );
        assert_eq!(
            render(&envelope, false, false),
            "fixture-host:worker  moving → destination (waiting: workspace operation)"
        );
        let json: Value = serde_json::from_str(&render(&envelope, true, false))?;
        assert_eq!(
            json["data"]["units"][0]["move"]["wait_reason"],
            "workspace operation"
        );
        Ok(())
    }
}

#[derive(Default)]
struct FrameworkChoices {
    roles: Vec<String>,
    tiers: Vec<String>,
    warnings: Vec<airship_protocol::public::Warning>,
}

fn status_framework_choices(envelope: &Envelope, host: &str) -> Option<FrameworkChoices> {
    if !envelope.ok {
        return None;
    }
    let row = envelope.data["hosts"]
        .as_array()?
        .iter()
        .find(|row| row["id"] == host)?;
    let framework = &row["framework"];
    framework["identity"].as_str()?;
    if !framework["errors"].as_array()?.is_empty() {
        return None;
    }
    let warnings = serde_json::from_value(framework["warnings"].clone()).ok()?;
    Some(FrameworkChoices {
        warnings,
        ..Default::default()
    })
}

fn framework_choices(name: &str, home: &Path) -> FrameworkChoices {
    let mut loader = airship_engine::framework::Loader::new(home);
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|resource| (resource.path, resource.bytes))
        .collect();
    let config_path = if home.join("config.json").is_file() {
        home.join("config.json")
    } else {
        home.join("host.json")
    };
    let raw = std::fs::read(config_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or(Value::Null);
    let settings = if raw["schema"] == "airship/host/v1" {
        &raw["settings"]
    } else {
        &raw
    };
    loader.setting_overrides = settings["framework_settings"].clone();
    let framework = loader.active(name, &settings["framework_overrides"]);
    FrameworkChoices {
        roles: framework.role_order,
        tiers: framework.tier_order,
        warnings: framework.warnings,
    }
}

pub fn invocation(spec: &CommandSpec, matches: &ArgMatches) -> airship_protocol::ipc::Invocation {
    let mut arguments = serde_json::Map::new();
    for arg in spec.args {
        if spec.id == CommandId::Init
            && ["framework", "permissions"].contains(&arg.name)
            && matches.value_source(arg.name) == Some(clap::parser::ValueSource::DefaultValue)
        {
            continue;
        }
        if arg.kind == ArgType::Bool {
            arguments.insert(arg.name.into(), json!(bool_arg(matches, arg.name)));
        } else {
            let values = strings(matches, arg.name);
            if !values.is_empty() {
                arguments.insert(
                    arg.name.into(),
                    if arg.repeatable || matches!(arg.nargs, Some("*" | "+")) {
                        json!(values)
                    } else {
                        json!(values[0])
                    },
                );
            }
        }
    }
    let mut options = serde_json::Map::new();
    options.insert("dry_run".into(), json!(bool_arg(matches, "dry_run")));
    if std::env::var("AIRSHIP_CLIENT").as_deref() == Ok("app") {
        options.insert("client".into(), json!("app"));
    }
    if let Some(host) = strings(matches, "host").first() {
        options.insert("host".into(), json!(host));
    }
    airship_protocol::ipc::Invocation {
        command: spec.id,
        arguments,
        options,
    }
}

pub fn validate_invocation(
    invocation: &airship_protocol::ipc::Invocation,
) -> Result<airship_protocol::ipc::Invocation, ErrorRecord> {
    let spec = catalog::COMMANDS
        .iter()
        .find(|spec| spec.id == invocation.command)
        .ok_or_else(|| ErrorRecord::usage("unknown command"))?;
    let mut tokens = Vec::new();
    let mut trailing = Vec::new();
    for key in invocation.arguments.keys() {
        if !spec.args.iter().any(|arg| arg.name == key) {
            return Err(ErrorRecord::usage("unknown command argument"));
        }
    }
    for key in invocation.options.keys() {
        if !["dry_run", "host"].contains(&key.as_str())
            && !(key == "client" && matches!(invocation.options[key].as_str(), Some("app" | "cli")))
            && !(invocation.command == CommandId::LaneRun
                && key == "caller_cwd"
                && invocation.options[key].as_str().is_some_and(|path| {
                    path.len() <= 4096
                        && std::path::Path::new(path).is_absolute()
                        && !path.contains('\0')
                }))
            && !(invocation.command == CommandId::Hook
                && ((key == "stdin" && invocation.options[key].is_object())
                    || (["unit_hint", "launch_hint"].contains(&key.as_str())
                        && invocation.options[key]
                            .as_str()
                            .is_some_and(|value| value.len() <= 128))))
        {
            return Err(ErrorRecord::usage("unknown invocation option"));
        }
    }
    if invocation
        .options
        .get("dry_run")
        .is_some_and(|value| !value.is_boolean())
        || invocation
            .options
            .get("host")
            .is_some_and(|value| !value.is_string())
    {
        return Err(ErrorRecord::usage("invalid invocation option type"));
    }
    for arg in spec.args {
        let Some(value) = invocation.arguments.get(arg.name) else {
            continue;
        };
        if arg.kind == ArgType::Bool {
            let value = value
                .as_bool()
                .ok_or_else(|| ErrorRecord::usage("expected boolean argument"))?;
            if value {
                tokens.extend(arg.flags.first().map(|flag| (*flag).to_owned()));
            }
        } else {
            let values = match value {
                Value::String(value) => vec![value.clone()],
                Value::Array(values) if arg.repeatable || matches!(arg.nargs, Some("*" | "+")) => {
                    values
                        .iter()
                        .map(|value| {
                            value
                                .as_str()
                                .map(str::to_owned)
                                .ok_or_else(|| ErrorRecord::usage("expected string argument"))
                        })
                        .collect::<Result<Vec<_>, _>>()?
                }
                _ => return Err(ErrorRecord::usage("expected string argument")),
            };
            if arg.kind == ArgType::Argv {
                trailing.extend(values);
                continue;
            }
            for value in values {
                if let Some(flag) = arg.flags.first() {
                    tokens.push(format!("{flag}={value}"));
                } else {
                    tokens.push(value);
                }
            }
        }
    }
    if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
        tokens.push("--dry-run".into());
    }
    if let Some(host) = invocation.options.get("host").and_then(Value::as_str) {
        tokens.extend(["--host".into(), host.into()]);
    }
    if !trailing.is_empty() {
        tokens.push("--".into());
        tokens.extend(trailing);
    }
    let matches = command_parser(spec)
        .try_get_matches_from(tokens)
        .map_err(|e| ErrorRecord::usage(e.to_string()))?;
    validate_globals(spec, &matches)?;
    let mut checked = self::invocation(spec, &matches);
    checked.options.remove("client");
    if let Some(client) = invocation.options.get("client") {
        checked.options.insert("client".into(), client.clone());
    }
    if invocation.command == CommandId::LaneRun
        && let Some(cwd) = invocation.options.get("caller_cwd")
    {
        checked.options.insert("caller_cwd".into(), cwd.clone());
    }
    if invocation.command == CommandId::Hook {
        for key in ["stdin", "unit_hint", "launch_hint"] {
            if let Some(value) = invocation.options.get(key) {
                checked.options.insert(key.into(), value.clone());
            }
        }
    }
    Ok(checked)
}
