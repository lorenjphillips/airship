use super::document::{invalid_key, validate_model_record};
use airship_protocol::{
    public::ErrorRecord,
    tiers::{MAX_OPTIONS, MAX_TIERS, TierOption},
};
use serde_json::Value;

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= limit
        && !value.chars().any(super::proposals::invisible)
}

pub fn options(value: &Value) -> Result<Vec<TierOption>, ErrorRecord> {
    let Some(options) = value.get("options") else {
        return Ok(Vec::new());
    };
    let invalid = || {
        invalid_key(
            "tiers",
            "expected up to 16 options with runtime, model and optional provider and effort",
        )
    };
    if options
        .as_array()
        .is_none_or(|items| items.len() > MAX_OPTIONS)
    {
        return Err(invalid());
    }
    let options: Vec<TierOption> =
        serde_json::from_value(options.clone()).map_err(|_| invalid())?;
    for option in &options {
        if !valid_name(&option.runtime)
            || !text(&option.model, 1024)
            || option
                .provider
                .as_deref()
                .is_some_and(|id| !crate::secrets::valid_id(id))
            || option
                .effort
                .as_deref()
                .is_some_and(|value| !text(value, 128))
        {
            return Err(invalid());
        }
    }
    Ok(options)
}

pub(super) fn validate(raw: &Value, prefix: &str) -> Result<(), ErrorRecord> {
    if raw["tiers"]
        .as_object()
        .is_some_and(|map| map.len() > MAX_TIERS)
    {
        return Err(invalid_key("tiers", "at most 32 tiers"));
    }
    for (role, tier) in raw["role_tiers"].as_object().into_iter().flatten() {
        if !valid_name(role) || !tier.as_str().is_some_and(valid_name) {
            return Err(invalid_key(
                "role_tiers",
                "expected role names mapped to tier names",
            ));
        }
    }
    for (name, tier) in raw["tiers"].as_object().into_iter().flatten() {
        let key = format!("{prefix}tiers.{name}");
        if !valid_name(name) || !tier.is_object() {
            return Err(invalid_key(&key, "expected a tier name and object"));
        }
        options(tier)?;
        for (field, value) in tier.as_object().into_iter().flatten() {
            let path = format!("{key}.{field}");
            match field.as_str() {
                "options" => {}
                "use" if value.as_str().is_some_and(|s| text(s, 1024)) => {}
                "effort"
                    if value.as_object().is_some_and(|map| {
                        map.iter().all(|(runtime, effort)| {
                            valid_name(runtime) && effort.as_str().is_some_and(|s| text(s, 128))
                        })
                    }) => {}
                "use" | "effort" => return Err(invalid_key(&path, "invalid tier field")),
                _ if valid_name(field) => validate_model_record(value, &path)?,
                _ => return Err(invalid_key(&path, "unknown tier field")),
            }
        }
    }
    Ok(())
}
