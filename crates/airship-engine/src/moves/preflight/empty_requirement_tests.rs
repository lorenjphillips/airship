use super::*;

#[test]
fn empty_requirements_have_no_missing_subject_warnings() {
    let checks = checks(&Source::default(), &Value::Null, &BTreeSet::new());
    for id in ["session.mcp", "dest.tools", "dest.toolchain", "dest.ports"] {
        assert!(
            checks
                .iter()
                .any(|check| check["id"] == id && check["level"] == "pass")
        );
    }
    assert!(checks.iter().all(|check| {
        !check["title"]
            .as_str()
            .is_some_and(|title| title.ends_with(": ") || title.ends_with(": null"))
    }));
}
