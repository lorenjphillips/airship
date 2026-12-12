use super::{Failure, decode, target};
use serde_json::{Map, Value, json};

pub(super) fn arguments(query: &str) -> Result<Value, Failure> {
    let invalid = || Failure::refused(400);
    if query.contains(['#', '?']) {
        return Err(invalid());
    }
    let mut fields = Map::new();
    for pair in query.split('&') {
        let (key, encoded) = pair.split_once('=').ok_or_else(invalid)?;
        let limit = match key {
            "target" => 73,
            "tail" => 3,
            "session" => 256,
            "before" | "after" => 1024,
            "around" | "full" => 512,
            _ => return Err(invalid()),
        };
        let value = decode(encoded)?;
        if value.len() > limit {
            return Err(Failure::refused(if key == "tail" { 400 } else { 413 }));
        }
        if value.trim().is_empty() || value.chars().any(char::is_control) {
            return Err(invalid());
        }
        if fields.insert(key.into(), Value::String(value)).is_some() {
            return Err(invalid());
        }
    }
    let field = |key: &str| fields.get(key).and_then(Value::as_str);
    target(field("target").ok_or_else(invalid)?)?;
    if field("session").is_some_and(|id| matches!(id, "." | "..") || id.contains(['/', '\\'])) {
        return Err(invalid());
    }
    let selectors = ["before", "after", "around", "full"]
        .into_iter()
        .filter(|key| fields.contains_key(*key))
        .count();
    let full = fields.contains_key("full");
    if selectors > 1 || full && fields.contains_key("tail") {
        return Err(invalid());
    }
    if !full {
        let maximum = if fields.contains_key("around") {
            100
        } else {
            200
        };
        let tail = fields
            .entry("tail")
            .or_insert_with(|| json!("100"))
            .as_str()
            .ok_or_else(invalid)?;
        let count = tail.parse::<u16>().map_err(|_| invalid())?;
        if !(1..=maximum).contains(&count) || count.to_string() != tail {
            return Err(invalid());
        }
    }
    Ok(Value::Object(fields))
}
