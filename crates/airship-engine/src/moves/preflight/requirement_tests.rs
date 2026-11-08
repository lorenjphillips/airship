use super::*;
#[test]
fn installed_framework_commands_must_also_pass_their_configured_check() {
    let source = Source::default();
    let mut facts = json!({"mcp":[],"tools":{"synthetic":{"available":true,"required_ok":false}},"required":["synthetic"],"case_insensitive":false});
    let evaluated = checks(&source, &facts, &BTreeSet::new());
    assert!(
        evaluated
            .iter()
            .any(|check| check["id"] == "dest.tools" && check["level"] == "fail")
    );
    facts["tools"]["synthetic"]["required_ok"] = json!(true);
    assert!(
        checks(&source, &facts, &BTreeSet::new())
            .iter()
            .any(|check| check["id"] == "dest.tools" && check["level"] == "pass")
    );
}
