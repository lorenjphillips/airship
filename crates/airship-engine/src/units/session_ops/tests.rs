use super::*;
#[test]
fn child_requests_are_stable_and_unambiguous() {
    let first = child_key("parent", "unit");
    assert_eq!(first.len(), 32);
    assert_eq!(first, child_key("parent", "unit"));
    assert_ne!(first, child_key("paren", "tunit"));
    assert_ne!(first, child_key("other", "unit"));
}
#[test]
fn dry_run_request_is_not_a_writer_mutation() {
    let mutation = Mutation {
        authorization: Authorization {
            principal_key: "external:fixture".into(),
            asker_key: "label:fixture".into(),
            policy_revision: 0,
            inspect: crate::operations::InspectionScope::External,
        },
        generation: "fixture".into(),
        key: RequestKey {
            random: "a".repeat(32),
            issued_at: 1000,
        },
        command: "history forget".into(),
        payload: serde_json::json!({}),
        unit: None,
        revision: 0,
        action: Action::Forget("history".into()),
        dry_run: true,
    };
    assert!(!Request::Mutate(Box::new(mutation)).changes_state());
}
