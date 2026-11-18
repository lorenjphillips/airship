use super::document::*;
use airship_protocol::public::ErrorRecord;
use serde_json::Value;

pub(super) fn validate_notify(value: &Value, key: &str) -> Result<(), ErrorRecord> {
    if value
        .get("desktop")
        .is_some_and(|value| value != "auto" && value != "app" && !value.is_boolean())
    {
        return Err(invalid_key(
            &format!("{key}.desktop"),
            "must be auto, app or boolean",
        ));
    }
    if value.get("command").is_some_and(|value| {
        !value.is_null()
            && !value
                .as_array()
                .is_some_and(|values| values.iter().all(Value::is_string))
    }) {
        return Err(invalid_key(
            &format!("{key}.command"),
            "must be an argv list or null",
        ));
    }
    Ok(())
}
