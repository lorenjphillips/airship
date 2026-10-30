use airship_protocol::{catalog, errors, schema};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    rows: Vec<Row>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    id: String,
    kind: String,
    owner: String,
    wave: u8,
    scenario: String,
    expected: String,
    status: String,
    evidence: Vec<Evidence>,
    scenarios: Vec<Scenario>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    commit: String,
    check: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    id: String,
    action: String,
    expected: String,
}

fn ledger() -> io::Result<Ledger> {
    let source =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("data/coverage.json"))?;
    serde_json::from_str(&source).map_err(io::Error::other)
}

fn planned_commands() -> BTreeSet<String> {
    include_str!("../../docs/spec/cli.md")
        .split("### Service, operation and offline maintenance commands")
        .nth(1)
        .unwrap_or("")
        .lines()
        .skip_while(|line| !line.starts_with("| `"))
        .take_while(|line| line.starts_with('|'))
        .filter_map(|line| line.strip_prefix("| `"))
        .filter_map(|line| line.split('`').next())
        .map(|usage| {
            usage
                .split_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn required_rows() -> io::Result<BTreeSet<String>> {
    let mut required = BTreeSet::new();
    for command in catalog::COMMANDS {
        required.insert(format!("command:{}", command.id.wire()));
        for arg in command.args {
            required.insert(format!("argument:{}:{}", command.id.wire(), arg.name));
        }
    }
    for arg in catalog::GLOBAL_FLAGS {
        required.insert(format!("argument:global:{}", arg.name));
    }
    required.extend(
        planned_commands()
            .into_iter()
            .map(|c| format!("command:{c}")),
    );
    required.extend(errors::ERRORS.iter().map(|e| format!("error:{}", e.code)));
    required.extend(errors::WARNING_CODES.iter().map(|c| format!("warning:{c}")));
    required.extend(
        schema::SCHEMAS
            .iter()
            .map(|(name, _)| format!("schema:{name}")),
    );
    let registry: Value = serde_json::from_str(
        schema::find("error-codes").ok_or_else(|| io::Error::other("missing error schema"))?,
    )?;
    for code in registry["properties"]["code"]["enum"]
        .as_array()
        .into_iter()
        .flatten()
    {
        required.insert(format!(
            "error:{}",
            code.as_str()
                .ok_or_else(|| io::Error::other("invalid error enum"))?
        ));
    }
    for codes in registry["x-codes"]
        .as_object()
        .into_iter()
        .flat_map(|v| v.values())
    {
        for code in codes.as_array().into_iter().flatten() {
            required.insert(format!(
                "error:{}",
                code.as_str()
                    .ok_or_else(|| io::Error::other("invalid registry code"))?
            ));
        }
    }
    for code in registry["x-warnings"].as_array().into_iter().flatten() {
        required.insert(format!(
            "warning:{}",
            code.as_str()
                .ok_or_else(|| io::Error::other("invalid warning code"))?
        ));
    }
    Ok(required)
}

fn source_files(directory: &Path, sources: &mut String) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            source_files(&path, sources)?;
        } else if path.extension().is_some_and(|v| v == "rs") {
            sources.push_str(&fs::read_to_string(path)?);
            sources.push('\n');
        }
    }
    Ok(())
}

fn check_exists(check: &str, root: &Path) -> io::Result<bool> {
    let words: Vec<_> = check.split_whitespace().collect();
    match words.as_slice() {
        ["cargo", "xtask", "test-transport"] => {
            Ok(root.join("xtask/src/scenarios/transport.rs").is_file())
        }
        ["cargo", "xtask", "test-safety"] => Ok(root.join("xtask/src/safety.rs").is_file()),
        ["cargo", "xtask", "test-observations"] => {
            Ok(root.join("xtask/src/scenarios/observations.rs").is_file())
        }
        [
            "cargo",
            "xtask",
            "bench",
            "--profile",
            "gate0",
            "--case",
            "offline",
        ] => Ok(root.join("xtask/src/bench.rs").is_file()),
        ["cargo", "xtask", "contract", "--check"] => {
            Ok(root.join("xtask/src/contract.rs").is_file())
        }
        ["cargo", "test", "-p", package, "--lib", test] => named_test(root, package, "src", test),
        ["cargo", "test", "-p", package, "--test", target, test] => {
            if !identifier(target) {
                return Ok(false);
            }
            named_test(root, package, &format!("tests/{target}.rs"), test)
        }
        _ => Ok(false),
    }
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn named_test(root: &Path, package: &str, location: &str, test: &str) -> io::Result<bool> {
    if !identifier(package) || !identifier(test) {
        return Ok(false);
    }
    let package_dir = if package == "xtask" {
        root.join(package)
    } else {
        root.join("crates").join(package)
    };
    if !package_dir.join("Cargo.toml").is_file() {
        return Ok(false);
    }
    let path = package_dir.join(location);
    let mut source = String::new();
    if path.is_dir() {
        source_files(&path, &mut source)?;
    } else if path.is_file() {
        source = fs::read_to_string(path)?;
    } else {
        return Ok(false);
    }
    Ok(source.split("#[test]").skip(1).any(|part| {
        let before_body = part.split('{').next().unwrap_or("");
        before_body.contains(&format!("fn {test}("))
    }))
}

fn validate(ledger: &Ledger, root: &Path) -> io::Result<()> {
    let required = required_rows()?;
    let mut ids = BTreeSet::new();
    let mut scenarios = BTreeSet::new();
    for row in &ledger.rows {
        if !ids.insert(row.id.clone()) {
            return Err(io::Error::other(format!("duplicate row {}", row.id)));
        }
        let prefix = match row.kind.as_str() {
            "command" => Some("command:"),
            "argument" => Some("argument:"),
            "error" => Some("error:"),
            "warning" => Some("warning:"),
            "schema" => Some("schema:"),
            "feature" | "framework-entry" | "client-sites" | "acceptance" | "python-removal"
            | "performance" | "behavior" => None,
            _ => return Err(io::Error::other(format!("unknown kind {}", row.id))),
        };
        if let Some(prefix) = prefix
            && (!row.id.starts_with(prefix) || !required.contains(&row.id))
        {
            return Err(io::Error::other(format!(
                "unknown {} row {}",
                row.kind, row.id
            )));
        }
        if !["pending", "implemented", "tested", "complete"].contains(&row.status.as_str()) {
            return Err(io::Error::other(format!("invalid status {}", row.id)));
        }
        if row.owner.is_empty()
            || row.wave > 5
            || row.expected.is_empty()
            || row.scenarios.is_empty()
            || row.scenario != row.scenarios[0].id
        {
            return Err(io::Error::other(format!("incomplete scenario {}", row.id)));
        }
        for scenario in &row.scenarios {
            if scenario.id.is_empty()
                || scenario.action.is_empty()
                || scenario.expected.is_empty()
                || !scenarios.insert(&scenario.id)
            {
                return Err(io::Error::other(format!(
                    "invalid or duplicate scenario {}",
                    row.id
                )));
            }
        }
        if row.status != "pending" && row.evidence.is_empty() {
            return Err(io::Error::other(format!("missing evidence {}", row.id)));
        }
        for evidence in &row.evidence {
            if !(7..=40).contains(&evidence.commit.len())
                || !evidence.commit.bytes().all(|c| c.is_ascii_hexdigit())
                || evidence.check.is_empty()
            {
                return Err(io::Error::other(format!("invalid evidence {}", row.id)));
            }
            if ["tested", "complete"].contains(&row.status.as_str())
                && !check_exists(&evidence.check, root)?
            {
                return Err(io::Error::other(format!(
                    "unknown check {}: {}",
                    row.id, evidence.check
                )));
            }
        }
    }
    let missing: Vec<_> = required.difference(&ids).collect();
    if !missing.is_empty() {
        return Err(io::Error::other(format!("missing rows: {missing:?}")));
    }
    Ok(())
}

pub fn run(args: &[String]) -> io::Result<()> {
    let ledger = ledger()?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    validate(&ledger, &root)?;
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--check"] => {
            let mut statuses: BTreeMap<&str, usize> =
                ["pending", "implemented", "tested", "complete"]
                    .into_iter()
                    .map(|s| (s, 0))
                    .collect();
            let mut owners = BTreeMap::new();
            for row in &ledger.rows {
                *statuses.entry(&row.status).or_default() += 1;
                *owners.entry(&row.owner).or_insert(0) += 1;
            }
            println!("{} coverage rows", ledger.rows.len());
            for (status, count) in statuses {
                println!("status {status}: {count}");
            }
            for (owner, count) in owners {
                println!("owner {owner}: {count}");
            }
            Ok(())
        }
        ["--list", owner] => {
            if !ledger.rows.iter().any(|r| r.owner == *owner) {
                return Err(io::Error::other(format!("unknown owner {owner}")));
            }
            for row in ledger
                .rows
                .iter()
                .filter(|r| r.owner == *owner && r.status == "pending")
            {
                println!("{}\t{}\t{}", row.id, row.scenario, row.expected);
            }
            Ok(())
        }
        _ => Err(io::Error::other(
            "expected contract --check or contract --list <owner>",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap_or(Path::new("."))
    }

    #[test]
    fn integrated_ledger_is_valid() -> io::Result<()> {
        validate(&ledger()?, root())
    }

    #[test]
    fn removing_each_catalog_row_fails() -> io::Result<()> {
        let ledger = ledger()?;
        for id in required_rows()? {
            let mut changed = ledger.clone();
            changed.rows.retain(|r| r.id != id);
            assert!(validate(&changed, root()).is_err(), "{id}");
        }
        Ok(())
    }

    #[test]
    fn invalid_status_unknown_reference_and_evidence_fail() -> io::Result<()> {
        for field in [
            "status",
            "command",
            "argument",
            "error",
            "warning",
            "schema",
            "empty-evidence",
            "unknown-check",
            "fake-test",
            "duplicate",
            "scenario",
        ] {
            let mut changed = ledger()?;
            match field {
                "status" => changed.rows[0].status = "done".into(),
                "command" | "argument" | "error" | "warning" | "schema" => {
                    changed.rows[0].kind = field.into();
                    changed.rows[0].id = format!("{field}:unknown");
                }
                "empty-evidence" => {
                    changed.rows[0].status = "implemented".into();
                    changed.rows[0].evidence.clear();
                }
                "unknown-check" | "fake-test" => {
                    changed.rows[0].status = "tested".into();
                    changed.rows[0].evidence = vec![Evidence {
                        commit: "d9681ac".into(),
                        check: if field == "fake-test" {
                            "cargo test -p airship --test contracts absent_test"
                        } else {
                            "cargo xtask test-service"
                        }
                        .into(),
                    }];
                }
                "duplicate" => changed.rows.push(changed.rows[0].clone()),
                "scenario" => changed.rows[0].scenarios.clear(),
                _ => return Err(io::Error::other("unknown test mutation")),
            }
            assert!(validate(&changed, root()).is_err(), "{field}");
        }
        Ok(())
    }
}
