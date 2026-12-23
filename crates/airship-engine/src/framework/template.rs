use super::{Failure, Result};
use serde_json::Value;

const REMOVED: [&str; 2] = ["this.weight", "settings.labels.light"];

fn lookup<'a>(context: &'a Value, current: Option<&'a Value>, key: &str) -> Result<&'a Value> {
    match find(context, current, key) {
        Err(_) if REMOVED.contains(&key) => Ok(&Value::Null),
        found => found,
    }
}
fn find<'a>(context: &'a Value, current: Option<&'a Value>, key: &str) -> Result<&'a Value> {
    let (mut value, key) = if key == "this" {
        return current.ok_or_else(|| Failure::invalid("this outside each"));
    } else if let Some(key) = key.strip_prefix("this.") {
        (
            current.ok_or_else(|| Failure::invalid("this outside each"))?,
            key,
        )
    } else {
        (context, key)
    };
    if let Some(direct) = value.get(key) {
        return Ok(direct);
    }
    let mut rest = key;
    loop {
        if let Some(direct) = value.get(rest) {
            return Ok(direct);
        }
        let Some((part, tail)) = rest.split_once('.') else {
            break;
        };
        value = value
            .get(part)
            .ok_or_else(|| Failure::invalid(format!("unknown template variable: {key}")))?;
        rest = tail;
    }
    Err(Failure::invalid(format!(
        "unknown template variable: {key}"
    )))
}
fn truth(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
        Value::Number(v) => v.as_f64() != Some(0.0),
    }
}
fn display(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Array(values) => values
            .iter()
            .map(display)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(values) => {
            let entries: Vec<_> = values
                .iter()
                .map(|(key, value)| (key, display(value)))
                .filter(|(_, text)| !text.is_empty())
                .collect();
            if let Some((_, first)) = entries.first()
                && entries.iter().all(|(_, text)| text == first)
            {
                return first.clone();
            }
            entries
                .iter()
                .map(|(key, text)| format!("{key} {text}"))
                .collect::<Vec<_>>()
                .join(", ")
        }
        _ => value.to_string(),
    }
}

pub fn render(source: &str, context: &Value) -> Result<String> {
    expand(source, context, None, 0)
}
fn expand(source: &str, context: &Value, current: Option<&Value>, depth: usize) -> Result<String> {
    if depth > 32 {
        return Err(Failure::invalid("template nesting exceeds 32"));
    }
    let mut output = String::new();
    let mut rest = source;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let end = rest[start + 2..]
            .find("}}")
            .map(|i| i + start + 2)
            .ok_or_else(|| Failure::invalid("unclosed template tag"))?;
        let tag = rest[start + 2..end].trim();
        rest = &rest[end + 2..];
        if let Some(block) = tag.strip_prefix('#') {
            let (kind, key) = block
                .split_once(' ')
                .ok_or_else(|| Failure::invalid("invalid template block"))?;
            if !matches!(kind, "if" | "unless" | "each") {
                return Err(Failure::invalid("unknown template block"));
            }
            let mut nested = 0;
            let mut offset = 0;
            let mut alternate = None;
            let (body_end, consumed) = loop {
                let open = rest[offset..]
                    .find("{{")
                    .map(|i| i + offset)
                    .ok_or_else(|| Failure::invalid("unclosed template block"))?;
                let close = rest[open + 2..]
                    .find("}}")
                    .map(|i| i + open + 2)
                    .ok_or_else(|| Failure::invalid("unclosed template tag"))?;
                let token = rest[open + 2..close].trim();
                if token.starts_with('#') {
                    nested += 1;
                }
                if token.starts_with('/') {
                    if nested == 0 {
                        if token != format!("/{kind}") {
                            return Err(Failure::invalid("mismatched template block"));
                        }
                        break (open, close + 2);
                    }
                    nested -= 1;
                }
                if token == "else" && nested == 0 {
                    if alternate.is_some() || kind == "each" {
                        return Err(Failure::invalid("invalid template else"));
                    }
                    alternate = Some((open, close + 2));
                }
                offset = close + 2;
            };
            let value = lookup(context, current, key.trim())?;
            let body = &rest[..alternate.map_or(body_end, |(start, _)| start)];
            let other = alternate.map_or("", |(_, end)| &rest[end..body_end]);
            if kind == "each" {
                for value in value
                    .as_array()
                    .ok_or_else(|| Failure::invalid("each requires a list"))?
                {
                    output.push_str(&expand(body, context, Some(value), depth + 1)?);
                }
            } else {
                let yes = if kind == "unless" {
                    !truth(value)
                } else {
                    truth(value)
                };
                output.push_str(&expand(
                    if yes { body } else { other },
                    context,
                    current,
                    depth + 1,
                )?);
            }
            rest = &rest[consumed..];
        } else if tag.starts_with('/') || tag == "else" {
            return Err(Failure::invalid("unexpected template control tag"));
        } else {
            if let Some(key) = tag.strip_prefix("display ") {
                output.push_str(&display(lookup(context, current, key.trim())?));
            } else {
                let value = lookup(context, current, tag)?;
                match value {
                    Value::String(value) => output.push_str(value),
                    Value::Null => {}
                    _ => output.push_str(&value.to_string()),
                }
            }
        }
        if output.len() > 16 * 1024 * 1024 {
            return Err(Failure::invalid("rendered template exceeds text bound"));
        }
    }
    output.push_str(rest);
    if output.len() > 16 * 1024 * 1024 {
        return Err(Failure::invalid("rendered template exceeds text bound"));
    }
    Ok(output)
}
