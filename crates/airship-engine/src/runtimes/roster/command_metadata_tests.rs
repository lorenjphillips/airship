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
    assert!(!requests.text.contains("thread/start"));
    assert!(!requests.text.contains("turn/start"));
    let bytes=b"{\"id\":1,\"result\":{\"userAgent\":\"synthetic/0.160.0\"}}\n{\"id\":2,\"method\":\"request\"}\n{\"id\":2,\"result\":{\"data\":[{\"cwd\":\"/synthetic/project\",\"skills\":[{\"name\":\"sample-skill\",\"scope\":\"repo\",\"enabled\":true},{\"name\":\"hidden-skill\",\"enabled\":false}],\"errors\":[]}]}}\n{\"id\":3,\"result\":{\"config\":{\"features\":{\"plugins\":false}}}}\n";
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

#[test]
fn command_routes_respect_send_admission() -> Result<(), ErrorRecord> {
    use super::super::ReadAdapter;
    let codex = br#"{"id":1,"result":{}}
{"id":2,"result":{"data":[]}}
{"id":3,"result":{"config":{}}}"#;
    let claude = br#"{"type":"control_response","response":{"request_id":"commands","subtype":"success","response":{"commands":[{"name":"resume","builtin":true},{"name":"fork","builtin":true},{"name":"new","builtin":true}]}}}"#;
    for (adapter, bytes, denied) in [
        (ReadAdapter::Codex, codex.as_slice(), ["new", "resume"]),
        (ReadAdapter::Claude, claude.as_slice(), ["fork", "resume"]),
    ] {
        let page = discovery(
            adapter,
            std::path::Path::new("/synthetic/project"),
            &BTreeMap::new(),
            bytes,
        )?;
        let commands = page["commands"]
            .as_array()
            .ok_or_else(|| crate::config::document::error("internal", "missing commands"))?;
        for name in denied {
            assert!(adapter.input_control(&format!("/{name} saved")).is_err());
            assert!(commands.iter().any(|row| {
                row["name"] == name
                    && row["behavior"] == "unsupported"
                    && row["description"]
                        .as_str()
                        .is_some_and(|s| s.contains("Terminal"))
            }));
        }
        assert!(
            commands
                .iter()
                .any(|row| row["name"] == "model" && row["behavior"] == "terminal")
        );
        for row in commands {
            let invocation = row["invocation"]
                .as_str()
                .ok_or_else(|| crate::config::document::error("internal", "missing invocation"))?;
            assert_eq!(
                row["behavior"] == "unsupported",
                adapter.input_control(invocation).is_err()
            );
        }
    }
    Ok(())
}
