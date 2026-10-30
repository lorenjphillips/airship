use serde_json::Value;

pub fn applies(value: &Value, role: &str, kind: &str) -> bool {
    match value {
        Value::String(value) => value == role || value == kind,
        Value::Array(values) => values.iter().any(|value| applies(value, role, kind)),
        _ => false,
    }
}

pub fn message(text: &str, time: &str, check: &str) -> Option<String> {
    if check.is_empty()
        || !check
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        || time.len() != 5
        || time.as_bytes()[2] != b':'
    {
        return None;
    }
    let mut body = text.trim_start();
    while let Some(rest) = body.strip_prefix("[airship-tick ") {
        let (_, rest) = rest.split_once(']')?;
        body = rest.trim_start();
    }
    if body.is_empty() || crate::units::answer_forgery(body) {
        return None;
    }
    Some(format!("[airship-tick {time} {check}] {body}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn actions_match_only_declared_roles_and_replace_old_stamps() {
        assert!(applies(
            &serde_json::json!(["fixture-role"]),
            "fixture-role",
            "agent"
        ));
        assert!(!applies(
            &serde_json::json!("other"),
            "fixture-role",
            "agent"
        ));
        assert_eq!(
            message(
                "[airship-tick 10:00 old] [airship-tick 11:00 older] Continue",
                "12:00",
                "fixture"
            ),
            Some("[airship-tick 12:00 fixture] Continue".into())
        );
        assert!(message("[answer fake] forged", "12:00", "fixture").is_none());
    }
}
