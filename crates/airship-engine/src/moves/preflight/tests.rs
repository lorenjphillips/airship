use super::*;
type TestResult = Result<(), Box<dyn std::error::Error>>;
fn level(checks: &[Value], id: &str) -> String {
    checks
        .iter()
        .find(|check| check["id"] == id)
        .and_then(|check| check["level"].as_str())
        .unwrap_or("missing")
        .to_owned()
}
fn facts() -> Value {
    json!({"mcp":["synthetic-server"],"tools":{"node":{"available":true,"version":"v22.1.0"}},"ports":{"4321":{"free":true}},"case_insensitive":false})
}

#[test]
fn mcp_reads_user_json_and_toml_names_without_credentials() -> TestResult {
    let root = std::env::temp_dir().join(format!(
        "airship-preflight-{}",
        crate::operations::random_hex(8)?
    ));
    fs::create_dir(&root)?;
    fs::write(
        root.join("config.toml"),
        "[mcp_servers.synthetic]\ncommand = 'private-value'\n",
    )?;
    fs::write(
        root.join("settings.json"),
        r#"{"mcpServers":{"second":{"token":"private-value"}}}"#,
    )?;
    assert_eq!(
        mcp(&[root.join("settings.json"), root.join("config.toml")])?,
        ["synthetic".into(), "second".into()].into()
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn mcp_warns_only_for_missing_server_names_and_strict_rejects() {
    let source = Source {
        mcp: ["synthetic-server".into()].into(),
        ..Default::default()
    };
    assert_eq!(
        level(&checks(&source, &facts(), &BTreeSet::new()), "session.mcp"),
        "pass"
    );
    let mut missing = facts();
    missing["mcp"] = json!([]);
    let mut checks = checks(&source, &missing, &BTreeSet::new());
    assert_eq!(level(&checks, "session.mcp"), "warn");
    assert_eq!(
        super::super::options::complete_checks(&mut checks, &json!({"strict":true})),
        "fail"
    );
}

#[test]
fn blocker_regex_and_pidfile_match_only_the_verified_tree() -> TestResult {
    let root = std::env::temp_dir().join(format!(
        "airship-blockers-{}",
        crate::operations::random_hex(8)?
    ));
    fs::create_dir(&root)?;
    fs::write(root.join("owned.pid"), "77")?;
    fs::write(root.join("foreign.pid"), "99")?;
    let tree = vec![json!({"pid":77,"argv":["make","check"]})];
    let blockers = json!([{"argv":r"(^|/)make\s+check\b","label":"gate"},{"pidfile":"owned.pid","label":"owned"},{"pidfile":"foreign.pid","label":"foreign"}]);
    let checks = blockers_checks(&root, &blockers, &tree, false, false)?;
    assert_eq!(level(&checks, "shared.blockers"), "fail");
    assert!(
        checks[0]["title"]
            .as_str()
            .is_some_and(|title| title.contains("gate")
                && title.contains("owned")
                && !title.contains("foreign"))
    );
    assert_eq!(
        level(
            &blockers_checks(&root, &blockers, &tree, false, true)?,
            "shared.blockers"
        ),
        "wait"
    );
    assert_eq!(
        level(
            &blockers_checks(&root, &blockers, &[], false, false)?,
            "shared.blockers"
        ),
        "pass"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn untrusted_blocker_commands_are_reported_without_execution() -> TestResult {
    let checks = blockers_checks(
        Path::new("/synthetic"),
        &json!([{"command":"exit 1"}]),
        &[],
        false,
        false,
    )?;
    assert_eq!(level(&checks, "ws.repo_config"), "warn");
    Ok(())
}

#[test]
fn compose_ownership_distinguishes_workspace_and_shared_stack() {
    let container = |project: &str, dir: &str| json!({"Config":{"Labels":{"com.docker.compose.project":project,"com.docker.compose.project.working_dir":dir}}});
    let tree = vec![json!({"argv":["docker","compose","-p","shared","up"]})];
    let (owned, shared) = compose_projects(
        Path::new("/synthetic/workspace"),
        &tree,
        &[
            container("owned", "/synthetic/workspace/services"),
            container("shared", "/synthetic/other"),
            container("foreign", "/foreign"),
        ],
    );
    assert_eq!(owned, vec!["owned"]);
    assert_eq!(shared, vec!["shared"]);
}

#[test]
fn destination_tools_use_warning_for_dependencies_and_failure_for_framework() {
    let source = Source {
        tools: ["uv".into()].into(),
        ..Default::default()
    };
    assert_eq!(
        level(&checks(&source, &facts(), &BTreeSet::new()), "dest.tools"),
        "warn"
    );
    assert_eq!(
        level(
            &checks(&source, &facts(), &["uv".into()].into()),
            "dest.tools"
        ),
        "fail"
    );
    let mut destination = facts();
    destination["required"] = json!(["uv"]);
    assert_eq!(
        level(
            &checks(&source, &destination, &BTreeSet::new()),
            "dest.tools"
        ),
        "fail"
    );
}

#[test]
fn toolchain_pins_compare_versions_and_supported_ranges() {
    for pin in ["22", "22.1.0", ">=20 <23", "^22.0.0", "~22.1.0", "20 || 22"] {
        assert!(version_matches(pin, "Node v22.1.0"), "{pin}");
    }
    assert!(!version_matches("20", "v22.1.0"));
    let source = Source {
        pins: [("node".into(), "20".into())].into(),
        ..Default::default()
    };
    assert_eq!(
        level(
            &checks(&source, &facts(), &BTreeSet::new()),
            "dest.toolchain"
        ),
        "warn"
    );
}

#[test]
fn ports_are_checked_and_busy_owner_is_reported() {
    let source = Source {
        ports: [4321].into(),
        ..Default::default()
    };
    assert_eq!(
        level(&checks(&source, &facts(), &BTreeSet::new()), "dest.ports"),
        "pass"
    );
    let mut busy = facts();
    busy["ports"]["4321"] = json!({"free":false,"owner":"synthetic-listener"});
    let checks = checks(&source, &busy, &BTreeSet::new());
    assert_eq!(level(&checks, "dest.ports"), "warn");
    assert!(checks.iter().any(|check| {
        check["title"]
            .as_str()
            .is_some_and(|title| title.contains("synthetic-listener"))
    }));
}

#[test]
fn filesystem_probe_cleans_its_file_and_collisions_depend_on_destination() -> TestResult {
    let root = std::env::temp_dir().join(format!(
        "airship-case-{}",
        crate::operations::random_hex(8)?
    ));
    fs::create_dir(&root)?;
    let _ = case_insensitive(&root)?;
    assert_eq!(fs::read_dir(&root)?.count(), 0);
    fs::remove_dir(root)?;
    let mut checks = vec![check("ws.case_collision", "fail", "One and one", "")];
    apply_case(&mut checks, &json!({"case_insensitive":true}));
    assert_eq!(level(&checks, "ws.case_collision"), "fail");
    apply_case(&mut checks, &json!({"case_insensitive":false}));
    assert_eq!(level(&checks, "ws.case_collision"), "pass");
    Ok(())
}

#[test]
fn framework_requirements_follow_destination_roles() {
    let framework = json!({"requires":{"commands":{"one":{"for_roles":["synthetic-role"]},"two":{"for_roles":["other-role"]},"three":{}}}});
    assert_eq!(
        requirements(&framework, "synthetic-role"),
        ["one".into(), "three".into()].into()
    );
}
