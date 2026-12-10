use super::*;

const CODES: &[&str] = &[
    "queue_changed",
    "queue_delivering",
    "queue_message_not_found",
    "busy",
    "timeout",
    "unit_not_found",
    "unit_moving",
    "outbox_full",
    "operator_only",
    "not_submitted",
    "content_too_large",
    "already_answered",
    "decision_not_found",
    "decision_moving",
    "decision_delivery_unknown",
    "decision_not_unknown",
    "bad_args",
    "invalid_value",
    "attachment_source_missing",
    "attachment_type_unsupported",
    "attachment_range_invalid",
    "attachment_changed",
    "attachment_too_large",
    "attachment_upload_failed",
];

fn readable(message: &str) -> bool {
    !message.is_empty()
        && message.starts_with(char::is_uppercase)
        && !message.contains(['(', ')', '"', '_'])
}

#[test]
fn delivery_codes_read_as_sentences() {
    for code in CODES {
        let message = Error::DeliveryCode(code).to_string();
        assert!(readable(&message), "{code}: {message}");
        assert_ne!(message, delivery_message("unrecognized"), "{code}");
    }
    assert_eq!(
        Error::DeliveryCode("queue_changed").to_string(),
        "The queue changed before this action applied"
    );
    assert!(readable(&Error::DeliveryCode("unrecognized").to_string()));
}

#[test]
fn storage_errors_never_show_debug_forms() {
    let errors = [
        Error::InvalidRequest("revision"),
        Error::FieldTooLong("question"),
        Error::AnswerForgery,
        Error::AskCap,
        Error::AskCapHost,
        Error::IdempotencyConflict("payload"),
        Error::RevisionChanged,
        Error::StoreBusy,
        Error::SchemaMismatch,
        Error::MigrationRequired,
        Error::NotFound,
        Error::Refused,
        Error::Random,
        Error::Closed,
        Error::Paths(crate::paths::Error::OwnerBusy),
    ];
    for error in errors {
        let message = error.to_string();
        let debug = format!("{error:?}");
        assert!(!message.is_empty(), "{debug}");
        assert!(!message.contains(['(', '"']), "{debug}: {message}");
        assert!(message.contains(' '), "{debug}: {message}");
    }
}
