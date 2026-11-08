use super::*;
#[test]
fn plain_units_have_no_runtime() {
    assert!(no_runtime("none"));
    assert!(no_runtime(""));
    assert!(!no_runtime("synthetic"));
}

#[test]
fn discovery_never_starts_a_thread_and_keeps_native_visibility() -> Result<(), ErrorRecord> {
    let cwd = std::path::Path::new("/synthetic/project");
    let (_, requests) = discovery_request(super::super::ReadAdapter::Codex, cwd);
    assert!(!requests.contains("thread/start"));
    assert!(!requests.contains("turn/start"));
    let bytes=b"{\"id\":1,\"result\":{\"userAgent\":\"synthetic/0.160.0\"}}\n{\"id\":2,\"result\":{\"data\":[{\"cwd\":\"/synthetic/project\",\"skills\":[{\"name\":\"sample-skill\",\"scope\":\"repo\",\"enabled\":true},{\"name\":\"hidden-skill\",\"enabled\":false}],\"errors\":[]}]}}\n{\"id\":3,\"result\":{\"config\":{\"features\":{\"plugins\":false}}}}\n";
    let data = discovery(
        super::super::ReadAdapter::Codex,
        cwd,
        &BTreeMap::new(),
        bytes,
    )?;
    let commands = data["commands"]
        .as_array()
        .ok_or_else(|| crate::config::document::error("internal", "missing commands"))?;
    assert!(
        commands
            .iter()
            .any(|command| command["name"] == "sample-skill"
                && command["invocation"] == "$sample-skill"
                && command["source"] == "project")
    );
    assert!(
        !commands
            .iter()
            .any(|command| command["name"] == "hidden-skill" || command["name"] == "plugins")
    );
    assert!(
        discovery(
            super::super::ReadAdapter::Codex,
            cwd,
            &BTreeMap::new(),
            b"{\"id\":2,\"error\":{}}\n"
        )
        .is_err()
    );
    Ok(())
}
