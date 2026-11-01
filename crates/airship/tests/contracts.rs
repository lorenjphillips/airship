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
    errors::{ERRORS, WARNING_CODES},
    public::{Envelope, ErrorRecord, EventLine, Warning},
    schema,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};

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
fn catalog_and_all_arguments_parse() {
    assert_eq!(catalog::COMMANDS.len(), 155);
    assert_eq!(CommandId::ALL.len(), 155);
    assert_eq!(
        catalog::COMMANDS
            .iter()
            .map(|s| s.id.wire())
            .collect::<BTreeSet<_>>()
            .len(),
        155
    );
    let mut tested = 0;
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
            tested += 1;
        }
        for global in catalog::GLOBAL_FLAGS {
            let mut argv = baseline.clone();
            add_arg(&mut argv, global);
            assert!(
                command_parser(spec).try_get_matches_from(&argv).is_ok(),
                "{}: {argv:?}",
                spec.id.wire()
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
            assert!(
                command_parser(spec).try_get_matches_from(argv).is_err(),
                "{} missing {group}",
                spec.id.wire()
            );
        }
    }
    assert_eq!(tested, 404);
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
fn registry_matches_owning_spec() {
    let spec = include_str!("../../../docs/spec/cli.md");
    let table = spec
        .split("### 3.2")
        .nth(1)
        .unwrap_or("")
        .split("### 3.3")
        .next()
        .unwrap_or("");
    let mut codes = BTreeSet::new();
    for line in table.lines().filter(|v| v.starts_with("| `")) {
        let cells: Vec<_> = line.split('|').collect();
        let kind = cells[1].trim().trim_matches('`');
        if ![
            "internal",
            "usage",
            "no_capacity",
            "not_found",
            "not_ready",
            "refused",
            "unreachable",
            "partial",
            "ambiguous",
            "rolled_back",
            "frozen",
            "release_pending",
            "in_progress",
            "framework",
        ]
        .contains(&kind)
        {
            continue;
        }
        for code in cells[2].split(',').map(|v| v.trim().trim_matches('`')) {
            let registered = ERRORS.iter().find(|e| e.code == code);
            assert!(registered.is_some(), "{code}");
            if let Some(error) = registered {
                assert_eq!(serde_json::to_value(error.kind).ok(), Some(json!(kind)));
            }
            assert!(codes.insert(code));
        }
    }
    assert_eq!(codes, ERRORS.iter().map(|e| e.code).collect());
    assert_eq!(ERRORS.len(), 137);
    assert_eq!(WARNING_CODES.len(), 16);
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
fn schema_bytes_match_reference() -> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(schema::SCHEMAS.len(), 49);
    let additions: Value = serde_json::from_str(include_str!("fixtures/native-additions.json"))?;
    for (name, source) in schema::SCHEMAS {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("tests/fixtures/reference-schemas/{name}.json"));
        if !additions["schemas"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|v| v == name)
        {
            if additions["schema_fields"].get(*name).is_some() {
                let mut native: Value = serde_json::from_str(source)?;
                let reference: Value = serde_json::from_slice(&std::fs::read(path)?)?;
                remove_schema_fields(name, &mut native, &reference)?;
                assert_eq!(native, reference, "{name}");
            } else {
                assert_eq!(source.as_bytes(), std::fs::read(path)?, "{name}");
            }
        } else {
            assert!(
                !path.exists(),
                "native schema already present in reference: {name}"
            );
        }
        let _: Value = serde_json::from_str(source)?;
    }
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
    for spec in catalog::COMMANDS.iter().filter(|s| {
        !matches!(
            s.id,
            CommandId::Version
                | CommandId::Help
                | CommandId::Commands
                | CommandId::Schema
                | CommandId::MigrateCheck
                | CommandId::MigrateStatus
                | CommandId::MigrateApply
                | CommandId::MigrateAbort
                | CommandId::ServiceRun
                | CommandId::ServiceStatus
                | CommandId::ServiceEnsure
                | CommandId::ConfigValidate
                | CommandId::Init
                | CommandId::Uninstall
                | CommandId::Upload
                | CommandId::InternalUpload
                | CommandId::Attach
                | CommandId::Doctor
                | CommandId::HostSetupPrompt
                | CommandId::InternalRuntimeHelper
        )
    }) {
        let mut argv: Vec<String> = spec.path.iter().map(|s| (*s).into()).collect();
        argv.extend(minimal(
            spec,
            spec.args
                .iter()
                .find(|arg| spec.id == CommandId::ProvidersKey && arg.name == "remove"),
        ));
        let result = execute(&argv, false);
        assert_eq!(result.exit_code(), 7, "{}: {result:?}", spec.id.wire());
        assert_eq!(
            result.error.map(|e| e.code),
            Some("service_unavailable".into()),
            "{}",
            spec.id.wire()
        );
    }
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
fn differences(left: &Value, right: &Value, path: &str) -> Vec<String> {
    if left == right {
        return Vec::new();
    }
    match (left, right) {
        (Value::Object(l), Value::Object(r)) => l
            .keys()
            .chain(r.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .flat_map(|key| match (l.get(key), r.get(key)) {
                (Some(left), Some(right)) => differences(left, right, &format!("{path}/{key}")),
                _ => vec![format!("{path}/{key}: missing property")],
            })
            .take(12)
            .collect(),
        (Value::Array(l), Value::Array(r)) if l.len() == r.len() => l
            .iter()
            .zip(r)
            .enumerate()
            .flat_map(|(i, (l, r))| differences(l, r, &format!("{path}/{i}")))
            .take(12)
            .collect(),
        _ => vec![format!("{path}: native={left} reference={right}")],
    }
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
    for input in [
        vec!["lane", "build", "--custom=value"],
        vec!["_stub-tui", "--custom", "value"],
    ] {
        assert_eq!(
            execute(&args(&input), false).error.map(|e| e.code),
            Some("service_unavailable".into())
        );
    }
    Ok(())
}

#[test]
fn omission_is_not_null() {
    assert!(!differences(&json!({"optional": null}), &json!({}), "").is_empty());
    assert!(!differences(&json!({}), &json!({"error": null}), "").is_empty());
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
fn text_help_contains_catalog_content() {
    let envelope = execute(&args(&["help", "start"]), false);
    let text = airship::cli::render(&envelope, false, false);
    if let Some(spec) = catalog::find("start") {
        for arg in spec.args.iter().chain(catalog::GLOBAL_FLAGS) {
            assert!(text.contains(arg.help), "{}", arg.name);
        }
    }
}

#[test]
fn native_service_operation_catalog() -> Result<(), Box<dyn std::error::Error>> {
    let additions: Value = serde_json::from_str(include_str!("fixtures/native-additions.json"))?;
    for path in additions["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let spec = catalog::find(path).ok_or("missing native command")?;
        let mut help = args(&["help"]);
        help.extend(spec.path.iter().map(|v| (*v).into()));
        let envelope = execute(&help, false);
        assert!(envelope.ok);
        assert_eq!(envelope.data["command"], spec.document());
        assert!(airship::cli::render(&envelope, false, false).contains(path));
        assert!(spec.envelope);
        assert!(schema::find(spec.output_schema.ok_or("missing output schema")?).is_some());
        assert!(
            command_parser(spec)
                .try_get_matches_from(["--undeclared"])
                .is_err()
        );
        let mut invocation: Vec<String> = spec.path.iter().map(|v| (*v).into()).collect();
        invocation.extend(minimal(spec, None));
        invocation.extend(args(&["--host", "all"]));
        if spec.id != CommandId::ServiceRun {
            assert_eq!(execute(&invocation, false).exit_code(), 2);
        }
    }
    let list = catalog::find("operation ls").ok_or("missing list")?;
    let parsed = command_parser(list).try_get_matches_from(Vec::<String>::new())?;
    assert_eq!(
        parsed.get_one::<String>("state").map(String::as_str),
        Some("unknown")
    );
    assert!(
        command_parser(list)
            .try_get_matches_from(["--state", "failed"])
            .is_err()
    );
    for path in ["service status", "operation show", "operation ls"] {
        let spec = catalog::find(path).ok_or("missing read")?;
        assert!(spec.agent_safe);
        assert!(!spec.dry_run);
        assert!(!spec.operator_only);
    }
    for path in ["service run", "service stop", "service ensure"] {
        let spec = catalog::find(path).ok_or("missing write")?;
        assert!(!spec.agent_safe);
        assert!(spec.dry_run);
        assert!(spec.operator_only);
    }
    Ok(())
}

fn remove_schema_fields(
    name: &str,
    native: &mut Value,
    reference: &Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let additions: Value = serde_json::from_str(include_str!("fixtures/native-additions.json"))?;
    for (pointer, expected) in additions["schema_fields"][name]
        .as_object()
        .ok_or("missing schema additions")?
    {
        if let Some(additions) = expected.as_array() {
            let values = native
                .pointer_mut(pointer)
                .and_then(Value::as_array_mut)
                .ok_or("missing extended values")?;
            let prior = reference
                .pointer(pointer)
                .and_then(Value::as_array)
                .ok_or("missing reference values")?;
            for value in additions {
                assert_eq!(values.iter().filter(|saved| *saved == value).count(), 1);
                assert!(!prior.contains(value));
            }
            values.retain(|value| !additions.contains(value));
            assert_eq!(values, prior);
        } else if let Some(field) = expected.as_str() {
            let values = native
                .pointer_mut(pointer)
                .and_then(Value::as_array_mut)
                .ok_or("missing required fields")?;
            assert_eq!(values.iter().filter(|value| *value == field).count(), 1);
            assert!(
                !reference
                    .pointer(pointer)
                    .and_then(Value::as_array)
                    .ok_or("missing reference required")?
                    .contains(expected)
            );
            values.retain(|value| value != field);
        } else {
            assert_eq!(native.pointer(pointer), Some(expected));
            assert!(reference.pointer(pointer).is_none());
            let (parent, field) = pointer.rsplit_once('/').ok_or("bad pointer")?;
            native
                .pointer_mut(parent)
                .and_then(Value::as_object_mut)
                .ok_or("missing parent")?
                .remove(field);
        }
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
    for (name, source) in schema::SCHEMAS {
        let reply = execute(&args(&["schema", name, "--json"]), false);
        assert_eq!(reply.exit_code(), 0, "{name}");
        assert_eq!(reply.data, serde_json::from_str::<Value>(source)?, "{name}");
    }
    let reply = execute(&args(&["version", "--json"]), false);
    assert_eq!(reply.exit_code(), 0);
    assert_eq!(reply.data["python"], Value::Null);
    assert_eq!(reply.data["zipapp"], false);
    Ok(())
}

#[test]
fn checkpoint_catalog_preserves_operator_and_chunk_argument_contracts()
-> Result<(), Box<dyn std::error::Error>> {
    for command in [
        CommandId::CheckpointLs,
        CommandId::CheckpointCapture,
        CommandId::CheckpointSync,
        CommandId::CheckpointRestore,
    ] {
        let spec = catalog::COMMANDS
            .iter()
            .find(|spec| spec.id == command)
            .ok_or("checkpoint catalog row missing")?;
        assert!(spec.operator_only && spec.operator_flag && !spec.agent_safe);
        assert_eq!(spec.output_schema, Some("checkpoint"));
        assert!(spec.args.iter().any(|arg| arg.name == "operator"));
    }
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
fn recovery_arguments_preserve_values_and_reject_missing_inputs()
-> Result<(), Box<dyn std::error::Error>> {
    for (command, values) in [
        (CommandId::CheckpointLs, vec![]),
        (CommandId::CheckpointCapture, vec![("target", "worker")]),
        (CommandId::CheckpointSync, vec![("source", "box-a")]),
        (
            CommandId::CheckpointRestore,
            vec![("id", "cp-synthetic"), ("destination", "/tmp/fresh work")],
        ),
        (
            CommandId::InternalCheckpointExport,
            vec![("id", "cp-synthetic")],
        ),
    ] {
        let spec = catalog::COMMANDS
            .iter()
            .find(|spec| spec.id == command)
            .ok_or("checkpoint catalog missing")?;
        let mut argv: Vec<_> = values.iter().map(|(_, value)| *value).collect();
        if command != CommandId::InternalCheckpointExport {
            argv.push("--operator");
        } else {
            argv.extend(["--file", "2", "--offset", "32768"]);
        }
        let parsed = command_parser(spec).try_get_matches_from(&argv)?;
        for (name, value) in &values {
            assert_eq!(
                parsed.get_one::<String>(name).map(String::as_str),
                Some(*value)
            );
        }
        if command == CommandId::InternalCheckpointExport {
            assert_eq!(
                parsed.get_one::<String>("file").map(String::as_str),
                Some("2")
            );
            assert_eq!(
                parsed.get_one::<String>("offset").map(String::as_str),
                Some("32768")
            );
            for flag in ["--file", "--offset"] {
                assert!(
                    command_parser(spec)
                        .try_get_matches_from(["cp-synthetic", flag])
                        .is_err()
                );
            }
        } else {
            assert!(parsed.get_flag("operator"));
            let without_operator = command_parser(spec)
                .try_get_matches_from(values.iter().map(|(_, value)| *value))?;
            assert!(!without_operator.get_flag("operator"));
        }
        for index in 0..values.len() {
            let mut missing = argv.clone();
            missing.remove(index);
            assert!(command_parser(spec).try_get_matches_from(missing).is_err());
        }
        assert!(
            command_parser(spec)
                .try_get_matches_from(argv.iter().copied().chain(["--undeclared"]))
                .is_err()
        );
    }
    let spec = catalog::COMMANDS
        .iter()
        .find(|spec| spec.id == CommandId::Adopt)
        .ok_or("adopt catalog missing")?;
    let path = "/tmp/private runtime;$(literal)";
    let parsed =
        command_parser(spec).try_get_matches_from(["foreign:%1", "--runtime-home", path])?;
    assert_eq!(
        parsed.get_one::<String>("runtime_home").map(String::as_str),
        Some(path)
    );
    assert!(
        command_parser(spec)
            .try_get_matches_from(["foreign:%1", "--runtime-home"])
            .is_err()
    );
    Ok(())
}

#[test]
fn checkpoint_schema_discovery_is_offline_and_rejects_unknown_flags()
-> Result<(), Box<dyn std::error::Error>> {
    let home =
        std::env::temp_dir().join(format!("airship-checkpoint-schema-{}", std::process::id()));
    assert!(!home.exists());
    let reply = execute_with_home(&args(&["schema", "checkpoint", "--json"]), false, &home);
    assert_eq!(reply.exit_code(), 0);
    assert_eq!(
        reply.data,
        serde_json::from_str::<Value>(
            schema::find("checkpoint").ok_or("checkpoint schema missing")?
        )?
    );
    let invalid = execute_with_home(
        &args(&["schema", "checkpoint", "--undeclared", "--json"]),
        false,
        &home,
    );
    assert_eq!(invalid.exit_code(), 2);
    assert_eq!(
        invalid.error.map(|error| error.code),
        Some("bad_args".into())
    );
    assert!(!home.exists());
    Ok(())
}
