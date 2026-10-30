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
use std::{
    collections::BTreeSet,
    path::Path,
    process::{Command, Stdio},
};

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
    assert_eq!(catalog::COMMANDS.len(), 146);
    assert_eq!(CommandId::ALL.len(), 146);
    assert_eq!(
        catalog::COMMANDS
            .iter()
            .map(|s| s.id.wire())
            .collect::<BTreeSet<_>>()
            .len(),
        146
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
    assert_eq!(tested, 381);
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
    assert_eq!(ERRORS.len(), 136);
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
    assert_eq!(schema::SCHEMAS.len(), 46);
    let additions: Value = serde_json::from_str(include_str!("fixtures/native-additions.json"))?;
    for (name, source) in schema::SCHEMAS {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../airship/data/schemas/{name}.json"));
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
                | CommandId::ConfigValidate
        )
    }) {
        let mut argv: Vec<String> = spec.path.iter().map(|s| (*s).into()).collect();
        argv.extend(minimal(spec, None));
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
fn guide_service_reply(
    fixture: &Path,
    argv: &[String],
    reference: &Value,
) -> Result<Envelope, Box<dyn std::error::Error>> {
    use airship_protocol::ipc::{FrameReader, Message, Record, encode};
    use std::{
        io::Write,
        os::unix::net::UnixListener,
        time::{Duration, Instant},
    };

    std::fs::create_dir(fixture.join("run"))?;
    let listener = UnixListener::bind(fixture.join("run/service.sock"))?;
    listener.set_nonblocking(true)?;
    let reply: Envelope = serde_json::from_value(reference.clone())?;
    let server = std::thread::spawn(move || -> Result<(), String> {
        let serve = || -> Result<(), Box<dyn std::error::Error>> {
            let deadline = Instant::now() + Duration::from_secs(5);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => return Err(error.into()),
                }
            };
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            stream.set_write_timeout(Some(Duration::from_secs(5)))?;
            let mut reader = FrameReader::new(stream.try_clone()?);
            assert!(matches!(
                reader.read_record()?.map(|record| record.message),
                Some(Message::Hello { .. })
            ));
            stream.write_all(&encode(&Record::new(Message::Hello {
                supported_minor: vec![0],
                host_id: "box-a".into(),
                generation: "fixture-generation".into(),
                capabilities: vec![],
                limits: json!({}),
            }))?)?;
            let Some(Record {
                message: Message::Request { id, invocation, .. },
                ..
            }) = reader.read_record()?
            else {
                return Err("guide request missing".into());
            };
            assert_eq!(invocation.command, CommandId::Guide);
            assert_eq!(
                json!(invocation.arguments),
                json!({"for_":"lane","format":"agents-md"})
            );
            stream.write_all(&encode(&Record::new(Message::Reply {
                id,
                exit: 0,
                envelope: reply,
                operation_id: None,
            }))?)?;
            Ok(())
        };
        serve().map_err(|error| error.to_string())
    });
    let envelope = execute_with_home(argv, false, fixture);
    server.join().map_err(|_| "guide fixture panicked")??;
    Ok(envelope)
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
fn isolated_python_reference_parity() -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let output = Command::new("python3.12")
        .args(["-c", include_str!("reference.py")])
        .arg(root)
        .arg(env!("CARGO_BIN_EXE_airship"))
        .env("AIRSHIP_TEST_NO_SERVICES", "1")
        .stdin(Stdio::null())
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cases: Vec<Value> = serde_json::from_slice(&output.stdout)?;
    assert_eq!(cases.len(), 220);
    for case in cases {
        let argv: Vec<String> = serde_json::from_value(case["args"].clone())?;
        let fixture =
            std::env::temp_dir().join(format!("airship-config-parity-{}", std::process::id()));
        std::fs::create_dir(&fixture)?;
        if !case["config"].is_null() {
            let worker = case["config"].get("_host_document");
            std::fs::write(
                fixture.join(if worker.is_some() {
                    "host.json"
                } else {
                    "config.json"
                }),
                serde_json::to_vec(worker.unwrap_or(&case["config"]))?,
            )?;
        }
        if case["config"]["framework"] == "fixture-invalid" {
            std::fs::create_dir_all(fixture.join("frameworks/fixture-invalid"))?;
            std::fs::write(
                fixture.join("frameworks/fixture-invalid/framework.json"),
                "{}",
            )?;
        }
        if case["config"]["framework"] == "fixture-custom" {
            std::fs::create_dir_all(fixture.join("frameworks/fixture-custom"))?;
            std::fs::write(
                fixture.join("frameworks/fixture-custom/framework.json"),
                include_str!("fixtures/framework.json"),
            )?;
        }
        if case["config"]["framework"] == "fixture-child" {
            std::fs::create_dir_all(fixture.join("frameworks/fixture-custom"))?;
            std::fs::write(
                fixture.join("frameworks/fixture-custom/framework.json"),
                include_str!("fixtures/framework.json"),
            )?;
            std::fs::create_dir_all(fixture.join("frameworks/fixture-child"))?;
            std::fs::write(fixture.join("frameworks/fixture-child/framework.json"),json!({"api":1,"name":"fixture-child","version":"1.0.0","summary":"Synthetic child","requires_core":">=1.0,<2","extends":"fixture-custom","roles":{"verify":null,"helper":{"kind":"lane"}},"tiers":{"levels":{"slow":null,"local":{"effort":{"*":"low"}}}}}).to_string())?;
        }
        let candidate = if argv[0] == "guide" && case["exit"] == 0 {
            guide_service_reply(&fixture, &argv, &case["envelope"])?
        } else {
            execute_with_home(&argv, true, &fixture)
        };
        std::fs::remove_dir_all(&fixture)?;
        assert_eq!(json!(candidate.exit_code()), case["exit"]);
        let mut native = serde_json::to_value(candidate)?;
        let mut reference = case["envelope"].clone();
        if !native["ok"].as_bool().unwrap_or(false) {
            for value in [&mut native, &mut reference] {
                value["error"]["message"] = json!("PARSER MESSAGE");
                value["error"]["hint"] = Value::Null;
                if value["error"]["details"].get("path").is_some() {
                    value["error"]["details"]["path"] = json!("CONFIG");
                }
            }
        }
        if argv[0] == "version" && native["ok"] == true {
            native["data"]["version"] = json!("VERSION");
            reference["data"]["version"] = json!("VERSION");
            assert!(reference["data"]["python"].is_string());
            assert_eq!(native["data"]["python"], Value::Null);
            assert_eq!(
                native["data"].as_object().map(|v| v.len()),
                reference["data"].as_object().map(|v| v.len())
            );
            for (key, value) in reference["data"].as_object().into_iter().flatten() {
                if key != "python" {
                    assert_eq!(&native["data"][key], value, "version.{key}");
                }
            }
            assert_eq!(native["command"], reference["command"]);
            assert_eq!(native["host"], reference["host"]);
            assert_eq!(native["schema"], reference["schema"]);
            assert_eq!(native["ok"], reference["ok"]);
            assert_eq!(native["warnings"], reference["warnings"]);
            continue;
        }
        remove_native_additions(&mut native, &reference)?;
        let differences = differences(&native, &reference, "");
        assert!(
            differences.is_empty(),
            "{argv:?}: {}",
            differences.join("\n")
        );
    }
    Ok(())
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

fn remove_native_additions(
    native: &mut Value,
    reference: &Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let additions: Value = serde_json::from_str(include_str!("fixtures/native-additions.json"))?;
    if native["command"] == "schema" && native["data"]["$id"] == "airship/v1/whoami" {
        remove_schema_fields("whoami", &mut native["data"], &reference["data"])?;
    }
    for key in ["commands", "schemas"] {
        let Some(values) = native
            .get_mut("data")
            .and_then(|data| data.get_mut(key))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        let expected: BTreeSet<String> = serde_json::from_value(additions[key].clone())?;
        let identity = |value: &Value| -> String {
            if key == "commands" {
                value["path"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                value.as_str().unwrap_or("").into()
            }
        };
        let found: BTreeSet<_> = values
            .iter()
            .map(&identity)
            .filter(|v| expected.contains(v))
            .collect();
        assert_eq!(found, expected);
        assert!(
            !reference["data"][key]
                .as_array()
                .into_iter()
                .flatten()
                .any(|v| expected.contains(&identity(v)))
        );
        values.retain(|value| !expected.contains(&identity(value)));
    }
    Ok(())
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
    for path in ["service run", "service stop"] {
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
        if let Some(field) = expected.as_str() {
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
