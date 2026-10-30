use airship::cli::{command_parser, execute_with_home};

fn execute(args: &[String], test_runtime: bool) -> Envelope {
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
    assert_eq!(catalog::COMMANDS.len(), 137);
    assert_eq!(CommandId::ALL.len(), 137);
    assert_eq!(
        catalog::COMMANDS
            .iter()
            .map(|s| s.id.wire())
            .collect::<BTreeSet<_>>()
            .len(),
        137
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
    assert_eq!(tested, 373);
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
    assert_eq!(schema::SCHEMAS.len(), 37);
    for (name, source) in schema::SCHEMAS {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../airship/data/schemas/{name}.json"));
        assert_eq!(source.as_bytes(), std::fs::read(path)?, "{name}");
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
            CommandId::Version | CommandId::Help | CommandId::Commands | CommandId::Schema
        )
    }) {
        let mut argv: Vec<String> = spec.path.iter().map(|s| (*s).into()).collect();
        argv.extend(minimal(spec, None));
        let result = execute(&argv, false);
        assert_eq!(result.exit_code(), 1, "{}: {result:?}", spec.id.wire());
        assert_eq!(
            result.error.map(|e| e.code),
            Some("not_implemented".into()),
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
    assert_eq!(cases.len(), 212);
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
        let candidate = execute_with_home(&argv, true, &fixture);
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
            Some("not_implemented".into())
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
