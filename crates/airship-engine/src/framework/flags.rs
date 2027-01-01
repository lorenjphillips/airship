use super::{Failure, Result, validate};
use airship_protocol::catalog;
use serde_json::Value;
use std::collections::BTreeMap;

pub struct Flag<'a> {
    pub kind: &'a str,
    pub default: Option<Value>,
}

pub fn declarations<'a>(
    role: &str,
    flags: Option<&'a Value>,
) -> Result<BTreeMap<&'a str, Flag<'a>>> {
    let mut result = BTreeMap::new();
    let Some(flags) = flags else {
        return Ok(result);
    };
    let flags = flags
        .as_array()
        .ok_or_else(|| Failure::invalid(format!("role {role} flags must be an array")))?;
    let lane = catalog::find("lane").ok_or_else(|| Failure::invalid("missing lane command"))?;
    for (index, flag) in flags.iter().enumerate() {
        let name = flag["name"]
            .as_str()
            .ok_or_else(|| Failure::invalid(format!("role {role} flags[{index}] needs a name")))?;
        let invalid =
            |reason: &str| Failure::invalid(format!("role {role} flag --{name} {reason}"));
        if !validate::name(name) {
            return Err(invalid("has an invalid name"));
        }
        if name == "help"
            || lane.args.iter().chain(catalog::GLOBAL_FLAGS).any(|arg| {
                arg.name == name
                    || arg
                        .flags
                        .iter()
                        .any(|opt| opt.strip_prefix("--") == Some(name))
            })
        {
            return Err(invalid("conflicts with a lane or global argument"));
        }
        let Some(kind @ ("bool" | "text" | "list")) = flag["type"].as_str() else {
            return Err(invalid("requires type bool, text or list"));
        };
        let default = match &flag["default"] {
            Value::Null => None,
            value => Some(
                typed(kind, value).ok_or_else(|| invalid(&format!("requires a {kind} default")))?,
            ),
        };
        if result.insert(name, Flag { kind, default }).is_some() {
            return Err(invalid("is declared twice"));
        }
    }
    Ok(result)
}

fn typed(kind: &str, value: &Value) -> Option<Value> {
    match (kind, value) {
        ("bool", Value::Bool(_)) | ("text", Value::String(_)) => Some(value.clone()),
        ("list", Value::Array(items)) => items
            .iter()
            .map(|item| list_item(item.as_str()?))
            .collect::<Option<Vec<_>>>()
            .map(Value::Array),
        _ => None,
    }
}

fn list_item(item: &str) -> Option<Value> {
    let item = item.trim();
    (!item.is_empty()).then(|| Value::String(item.into()))
}

impl Flag<'_> {
    pub fn parse(&self, value: &Value) -> Option<Value> {
        match (self.kind, value) {
            ("bool", Value::String(value)) => value.parse::<bool>().ok().map(Value::Bool),
            ("list", Value::String(value)) => value
                .split(',')
                .map(list_item)
                .collect::<Option<Vec<_>>>()
                .map(Value::Array),
            _ => typed(self.kind, value),
        }
    }
}
