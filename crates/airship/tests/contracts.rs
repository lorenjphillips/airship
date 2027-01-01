use airship::cli::{command_parser, execute_with_home};

fn execute(args: &[String], test_runtime: bool) -> Envelope {
    assert!(!args.starts_with(&["service".into(), "run".into()]));
    assert!(!args.iter().any(|arg| arg == "--watch"));
    execute_with_home(
        args,
        test_runtime,
        &std::env::temp_dir().join(format!("airship-absent-config-{}", std::process::id())),
    )
}
use airship_protocol::{
    CommandId,
    catalog::{self, ArgSpec, ArgType, CommandSpec},
    public::{Envelope, ErrorRecord, EventLine, Warning},
    schema,
};
use clap::{error::ErrorKind, parser::ValueSource};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|v| (*v).into()).collect()
}
fn sample(arg: &ArgSpec) -> String {
    if let Some(choices) = arg.choices {
        return choices.first().copied().unwrap_or("sample").into();
    }
    match arg.kind {
        ArgType::Int => "2",
        ArgType::Duration => "2m",
        ArgType::Tokens => "350k",
        ArgType::Json => "{}",
        _ => "sample",
    }
    .into()
}
fn add_arg(out: &mut Vec<String>, arg: &ArgSpec) {
    if let Some(flag) = arg.flags.first() {
        out.push((*flag).into());
    }
    if arg.kind != ArgType::Bool {
        out.push(sample(arg));
    }
}
fn minimal(spec: &CommandSpec, selected: Option<&ArgSpec>) -> Vec<String> {
    let mut out = Vec::new();
    let mut groups = BTreeSet::new();
    for arg in spec.args {
        let selected_arg = selected.is_some_and(|a| a.name == arg.name);
        let selected_group = selected.and_then(|a| a.group);
        let group_required = arg.group.is_some_and(|g| {
            spec.required_groups.contains(&g)
                && !groups.contains(g)
                && (selected_group != Some(g) || selected_arg)
        });
        if arg.required || selected_arg || group_required {
            if arg.kind == ArgType::Argv {
                continue;
            }
            add_arg(&mut out, arg);
            if let Some(g) = arg.group {
                groups.insert(g);
            }
        }
    }
    if let Some(arg) = selected.filter(|a| a.kind == ArgType::Argv) {
        out.push("--".into());
        out.push(sample(arg));
    }
    out
}
#[test]
fn catalog_and_all_arguments_parse() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(catalog::COMMANDS.len(), CommandId::ALL.len());
    assert_eq!(
        catalog::COMMANDS
            .iter()
            .map(|s| s.id.wire())
            .collect::<BTreeSet<_>>()
            .len(),
        catalog::COMMANDS.len()
    );
    for spec in catalog::COMMANDS {
        assert_eq!(spec.path.join(" "), spec.id.wire());
        let baseline = minimal(spec, None);
        assert!(
            command_parser(spec).try_get_matches_from(&baseline).is_ok(),
            "{}: {baseline:?}",
            spec.id.wire()
        );
        for arg in spec.args {
            let argv = minimal(spec, Some(arg));
            let result = command_parser(spec).try_get_matches_from(&argv);
            assert!(
                result.is_ok(),
                "{} {} {argv:?}: {result:?}",
                spec.id.wire(),
                arg.name
            );
        }
        let mut argv = baseline;
        argv.extend(args(&[
            "--json",
            "--host",
            "sample",
            "--dry-run",
            "--quiet",
            "--verbose",
            "--version",
        ]));
        let matches = command_parser(spec)
            .try_get_matches_from(&argv)
            .map_err(|error| format!("{}: {argv:?}: {error}", spec.id.wire()))?;
        for global in catalog::GLOBAL_FLAGS {
            assert_eq!(
                matches.value_source(global.name),
                Some(ValueSource::CommandLine),
                "{}: {} was not set by {argv:?}",
                spec.id.wire(),
                global.name
            );
        }
        for group in spec.required_groups {
            let mut argv = Vec::new();
            for arg in spec
                .args
                .iter()
                .filter(|a| a.required && a.group != Some(group))
            {
                add_arg(&mut argv, arg);
            }
            assert_eq!(
                command_parser(spec)
                    .try_get_matches_from(argv)
                    .err()
                    .map(|error| error.kind()),
                Some(ErrorKind::MissingRequiredArgument),
                "{} missing {group}",
                spec.id.wire()
            );
        }
    }
    Ok(())
}

#[test]
fn short_global_flags_register_and_input_conflicts_are_rejected()
-> Result<(), Box<dyn std::error::Error>> {
    let version = catalog::find("version").ok_or("missing version")?;
    let short = command_parser(version).try_get_matches_from(["-q", "-v", "-V"])?;
    for flag in ["quiet", "verbose", "version"] {
        assert!(short.get_flag(flag));
    }

    let send = catalog::find("send").ok_or("missing send")?;
    let conflict = command_parser(send)
        .try_get_matches_from(["sample", "--text", "message", "--stdin", "--json"]);
    assert_eq!(
        conflict.err().map(|error| error.kind()),
        Some(ErrorKind::ArgumentConflict)
    );
    Ok(())
}

#[cfg(debug_assertions)]
#[test]
fn command_flag_cannot_collide_with_global_json() {
    let command = || command_parser(&catalog::COMMANDS[0]);
    command().debug_assert();
    let collision = std::panic::catch_unwind(|| {
        command()
            .arg(clap::Arg::new("collision").long("json"))
            .debug_assert();
    });
    assert!(collision.is_err());
}

#[test]
fn folder_and_launch_home_shortcuts_remain_destination_literals()
-> Result<(), Box<dyn std::error::Error>> {
    for command in [CommandId::Folders, CommandId::Start] {
        for path in ["", "~", "~/project", "/fixture/destination-account/project"] {
            let key = if command == CommandId::Folders {
                "path"
            } else {
                "cwd"
            };
            let invocation = airship_protocol::ipc::Invocation {
                command,
                arguments: [(key.into(), json!(path))].into_iter().collect(),
                options: [("host".into(), json!("box-b"))].into_iter().collect(),
            };
            let checked = airship::cli::validate_invocation(&invocation)
                .map_err(|failure| failure.message)?;
            assert_eq!(checked.arguments[key], path);
            assert_eq!(checked.options["host"], "box-b");
        }
    }
    Ok(())
}
#[test]
fn move_workspace_is_a_literal_destination_path_for_check_and_move()
-> Result<(), Box<dyn std::error::Error>> {
    for command in [CommandId::Move, CommandId::MoveCheck] {
        let spec = catalog::COMMANDS
            .iter()
            .find(|spec| spec.id == command)
            .ok_or("move catalog missing")?;
        for path in [
            "~/new checkout",
            "/tmp/checkout;$(literal)",
            "../invalid-on-destination",
        ] {
            let parsed = command_parser(spec).try_get_matches_from([
                "box-a:worker",
                "--to",
                "box-b",
                "--workspace",
                path,
            ])?;
            assert_eq!(
                parsed.get_one::<String>("workspace").map(String::as_str),
                Some(path)
            );
        }
        assert!(
            command_parser(spec)
                .try_get_matches_from(["box-a:worker", "--to", "box-b", "--workspace"])
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn envelope_shapes() -> Result<(), Box<dyn std::error::Error>> {
    let mut success = Envelope::success("help", "local", json!({"sample": true}));
    assert_eq!(
        serde_json::to_value(&success)?,
        json!({"schema":"airship/v1","ok":true,"command":"help","host":"local","data":{"sample":true},"warnings":[]})
    );
    success.warnings.push(Warning {
        code: "config_stale".into(),
        message: "sample".into(),
        hint: None,
    });
    assert_eq!(
        serde_json::to_value(&success)?["warnings"],
        json!([{"code":"config_stale","message":"sample","hint":null}])
    );
    let failure = Envelope::failure("send", "local", ErrorRecord::usage("bad input"));
    assert_eq!(failure.exit_code(), 2);
    let value = serde_json::to_value(&failure)?;
    assert_eq!(
        value,
        json!({"schema":"airship/v1","ok":false,"command":"send","host":"local","data":null,"warnings":[],"error":{"kind":"usage","code":"bad_args","message":"bad input","hint":null,"details":{}}})
    );
    assert_eq!(serde_json::from_value::<Envelope>(value)?, failure);
    let event = EventLine {
        schema: "airship/v1".into(),
        command: "move".into(),
        host: "local".into(),
        event: json!({"type":"phase"}),
    };
    assert!(serde_json::to_value(event)?.get("ok").is_none());
    Ok(())
}
#[test]
fn parsing_and_dispatch_fail_closed() {
    for input in [
        vec!["missing"],
        vec!["schema", "--missing"],
        vec!["help", "missing"],
        vec!["version", "--dry-run"],
        vec!["version", "--host", "all"],
    ] {
        let envelope = execute(&args(&input), false);
        assert_eq!(envelope.exit_code(), 2, "{input:?}");
    }
    assert_eq!(
        execute(&args(&["schema", "missing"]), false)
            .error
            .map(|e| e.code),
        Some("bad_args".into())
    );
    assert_eq!(
        execute(&args(&["attach", "sample"]), false)
            .error
            .map(|error| error.code),
        Some("no_tty".into())
    );
}
#[test]
fn offline_aliases() {
    assert_eq!(
        execute(&args(&["--version", "--json"]), false),
        execute(&args(&["version", "--json"]), false)
    );
    assert_eq!(
        execute(&args(&["--help", "--json"]), false),
        execute(&args(&["help", "--json"]), false)
    );
    assert_eq!(
        execute(&args(&["start", "--help", "--json"]), false),
        execute(&args(&["help", "start", "--json"]), false)
    );
}
#[test]
fn offline_output_modes() -> Result<(), Box<dyn std::error::Error>> {
    let version = execute(&args(&["version"]), false);
    assert_eq!(
        airship::cli::render(&version, false, false),
        airship_protocol::VERSION
    );
    let schema = execute(&args(&["schema", "envelope", "--raw"]), false);
    assert_eq!(
        serde_json::from_str::<Value>(&airship::cli::render(&schema, true, true))?,
        schema.data
    );
    let names = execute(&args(&["schema", "--raw"]), false);
    assert_eq!(
        serde_json::from_str::<Envelope>(&airship::cli::render(&names, true, true))?,
        names
    );
    Ok(())
}

#[test]
fn durations_and_duplicate_globals() -> Result<(), Box<dyn std::error::Error>> {
    let spec = catalog::find("wait").ok_or("missing wait")?;
    for value in ["1d", "250ms", "1.5h"] {
        assert!(
            command_parser(spec)
                .try_get_matches_from(["sample", "--until", "idle", "--timeout", value])
                .is_ok(),
            "{value}"
        );
    }
    for value in ["1e3", "-1", ""] {
        assert!(
            command_parser(spec)
                .try_get_matches_from(["sample", "--until", "idle", "--timeout", value])
                .is_err(),
            "{value}"
        );
    }
    let error = execute(
        &args(&["--host", "local", "commands", "--host", "local", "--json"]),
        false,
    )
    .error
    .ok_or("missing error")?;
    assert_eq!(error.code, "bad_args");
    assert_eq!(error.message, "--host given twice");
    Ok(())
}

#[test]
fn operator_commands_are_never_offered_to_agents() -> Result<(), Box<dyn std::error::Error>> {
    for path in [
        "accounts sign-out",
        "service run",
        "service stop",
        "service ensure",
        "checkpoint ls",
        "checkpoint capture",
        "checkpoint sync",
        "checkpoint restore",
    ] {
        let spec = catalog::find(path).ok_or(path)?;
        assert!(spec.operator_only && !spec.agent_safe, "{path}");
    }
    Ok(())
}

#[test]
fn native_offline_catalog_contracts() -> Result<(), Box<dyn std::error::Error>> {
    for spec in catalog::COMMANDS {
        let mut argv = vec!["help".into()];
        argv.extend(spec.path.iter().map(|part| (*part).to_owned()));
        argv.push("--json".into());
        let reply = execute(&argv, false);
        assert_eq!(reply.exit_code(), 0, "{}", spec.id.wire());
        assert_eq!(reply.schema, "airship/v1");
        assert!(!reply.data.is_null(), "{}", spec.id.wire());
    }
    let schemas =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../airship-protocol/data/schemas");
    let listed = execute(&args(&["schema", "--json"]), false);
    assert_eq!(listed.exit_code(), 0);
    let listed = listed.data["schemas"]
        .as_array()
        .ok_or("missing schema list")?;
    let mut names = BTreeSet::new();
    for entry in std::fs::read_dir(schemas)? {
        let path = entry?.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let name = path
            .file_stem()
            .and_then(|value| value.to_str())
            .ok_or("invalid schema path")?;
        let source = std::fs::read_to_string(&path)?;
        names.insert(name.to_owned());
        assert_eq!(schema::find(name), Some(source.as_str()), "{name}");
        let reply = execute(&args(&["schema", name, "--json"]), false);
        assert_eq!(reply.exit_code(), 0, "{name}");
        assert_eq!(
            reply.data,
            serde_json::from_str::<Value>(&source)?,
            "{name}"
        );
    }
    assert_eq!(listed.len(), names.len());
    assert_eq!(
        listed.iter().map(Value::as_str).collect::<BTreeSet<_>>(),
        names
            .iter()
            .map(|name| Some(name.as_str()))
            .collect::<BTreeSet<_>>()
    );
    let missing = execute(
        &args(&["schema", "fixture-missing-schema", "--json"]),
        false,
    );
    assert_eq!(
        missing.error.ok_or("missing schema accepted")?.code,
        "bad_args"
    );
    let reply = execute(&args(&["version", "--json"]), false);
    assert_eq!(reply.exit_code(), 0);
    assert_eq!(reply.data["python"], Value::Null);
    assert_eq!(reply.data["zipapp"], false);
    Ok(())
}

#[test]
fn a_caller_can_never_name_itself_in_an_invocation() -> Result<(), Box<dyn std::error::Error>> {
    let invocation = airship_protocol::ipc::Invocation {
        command: CommandId::InternalCheckpointExport,
        arguments: serde_json::from_value(
            json!({"id":format!("cp-{}","a".repeat(64)),"file":"0","offset":"32768"}),
        )?,
        options: serde_json::from_value(json!({"host":"source"}))?,
    };
    let validated =
        airship::cli::validate_invocation(&invocation).map_err(|error| error.message)?;
    assert_eq!(validated.arguments["file"], "0");
    assert_eq!(validated.arguments["offset"], "32768");
    let mut forbidden = invocation;
    forbidden
        .options
        .insert("caller".into(), json!({"kind":"external"}));
    assert!(airship::cli::validate_invocation(&forbidden).is_err());
    Ok(())
}

#[test]
fn invocation_positionals_are_literal_and_ordered() -> Result<(), Box<dyn std::error::Error>> {
    let invocation = airship_protocol::ipc::Invocation {
        command: CommandId::InternalMoveSend,
        arguments: serde_json::from_value(
            json!({"id":"--dry-run","rest":["--host","other","--"]}),
        )?,
        options: Default::default(),
    };
    let checked = airship::cli::validate_invocation(&invocation).map_err(|e| e.message)?;
    assert_eq!(checked.arguments["id"], "--dry-run");
    assert_eq!(checked.arguments["rest"], invocation.arguments["rest"]);
    assert_eq!(checked.options["dry_run"], false);
    Ok(())
}
