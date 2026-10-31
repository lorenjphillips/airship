use super::{Failure, Provenance, Result};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn pointer(path: &str, key: &str) -> String {
    format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"))
}
fn forget(provenance: &mut BTreeMap<String, Provenance>, path: &str) {
    let prefix = format!("{path}/");
    provenance.remove(path);
    let keys: Vec<_> = provenance
        .range(prefix.clone()..)
        .take_while(|(key, _)| key.starts_with(&prefix))
        .map(|(key, _)| key.clone())
        .collect();
    for key in keys {
        provenance.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forgetting_a_subtree_preserves_adjacent_and_escaped_paths() {
        let origin = Provenance {
            identity: "fixture".into(),
            directory: "/fixture".into(),
        };
        let mut provenance: BTreeMap<_, _> = [
            "/roles/a",
            "/roles/a/exec",
            "/roles/a/exec/env",
            "/roles/ab",
            "/roles/a~1b",
            "/roles/b",
        ]
        .into_iter()
        .map(|key| (key.to_owned(), origin.clone()))
        .collect();
        forget(&mut provenance, "/roles/a");
        assert_eq!(
            provenance.keys().map(String::as_str).collect::<Vec<_>>(),
            ["/roles/ab", "/roles/a~1b", "/roles/b"]
        );
        let before = provenance.clone();
        forget(&mut provenance, "/missing");
        assert_eq!(provenance, before);
        forget(&mut provenance, "");
        assert!(provenance.is_empty());
    }
}
fn stamp(
    value: &Value,
    path: &str,
    origin: &Provenance,
    provenance: &mut BTreeMap<String, Provenance>,
) {
    provenance.insert(path.into(), origin.clone());
    if let Some(object) = value.as_object() {
        for (key, value) in object {
            stamp(value, &pointer(path, key), origin, provenance);
        }
    }
    if let Some(list) = value.as_array() {
        for (index, value) in list.iter().enumerate() {
            stamp(
                value,
                &pointer(path, &index.to_string()),
                origin,
                provenance,
            );
        }
    }
}
fn assigned(value: &Value, origin: &Provenance) -> Value {
    let mut value = value.clone();
    if let Some(object) = value.as_object_mut() {
        object.remove("$merge");
        object.remove("$replace");
        object.insert("$from".into(), json!(origin.identity));
    }
    value
}
pub(super) fn order(order: &mut Vec<String>, source: &str, key: &str, resolved: &Value) {
    order.retain(|key| resolved.get(key).is_some());
    for key in crate::config::object_keys(source, key).unwrap_or_default() {
        if !key.starts_with('$') && resolved.get(&key).is_some() && !order.contains(&key) {
            order.push(key);
        }
    }
    if let Some(object) = resolved.as_object() {
        for key in object.keys().filter(|key| !key.starts_with('$')) {
            if !order.contains(key) {
                order.push(key.clone());
            }
        }
    }
}
pub(super) fn apply(
    target: &mut Value,
    layer: &Value,
    origin: &Provenance,
    provenance: &mut BTreeMap<String, Provenance>,
) -> Result<()> {
    let object = layer
        .as_object()
        .ok_or_else(|| Failure::invalid("framework layer must be an object"))?;
    for (key, value) in object {
        let path = pointer("", key);
        if super::BLOCKS.contains(&key.as_str()) {
            block(&mut target[key], value, &path, origin, provenance)?;
        } else if !key.starts_with('$') {
            target[key] = value.clone();
            stamp(value, &path, origin, provenance);
        }
    }
    Ok(())
}
fn block(
    target: &mut Value,
    layer: &Value,
    path: &str,
    origin: &Provenance,
    provenance: &mut BTreeMap<String, Provenance>,
) -> Result<()> {
    let object = layer
        .as_object()
        .ok_or_else(|| Failure::invalid(format!("{path} must be an object")))?;
    if !target.is_object() || object.get("$replace") == Some(&Value::Bool(true)) {
        *target = json!({});
        forget(provenance, path);
    }
    provenance.insert(path.into(), origin.clone());
    for (key, value) in object {
        if key.starts_with('$') {
            continue;
        }
        let child = pointer(path, key);
        let keyed = matches!(path, "/roles" | "/skills" | "/settings" | "/tiers/levels");
        if keyed {
            if value.is_null() && path != "/settings" {
                target.as_object_mut().map(|o| o.remove(key));
                forget(provenance, &child);
                continue;
            }
            if !value.is_object() {
                return Err(Failure::invalid(format!("{child} must be an object")));
            }
            if path == "/settings" && target[key].is_object() {
                if value
                    .get("type")
                    .is_some_and(|kind| *kind != target[key]["type"])
                {
                    return Err(Failure::invalid(format!(
                        "setting {key} cannot change type"
                    )));
                }
                for (field, replacement) in value.as_object().into_iter().flatten() {
                    target[key][field] = replacement.clone();
                    stamp(replacement, &pointer(&child, field), origin, provenance);
                }
                target[key]["$from"] = json!(origin.identity);
            } else if path == "/roles" && value["$merge"] == true && target[key].is_object() {
                for (field, replacement) in value
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(field, _)| !field.starts_with('$'))
                {
                    target[key][field] = replacement.clone();
                    let field_path = pointer(&child, field);
                    forget(provenance, &field_path);
                    stamp(replacement, &field_path, origin, provenance);
                }
                target[key]["$from"] = json!(origin.identity);
            } else {
                target[key] = assigned(value, origin);
                forget(provenance, &child);
                stamp(&target[key], &child, origin, provenance);
            }
        } else if matches!(
            child.as_str(),
            "/brief/sections" | "/ticks/checks" | "/move/blockers"
        ) {
            sequence(&mut target[key], value, &child, origin, provenance)?;
        } else if matches!(child.as_str(), "/move/carry" | "/move/skip") {
            let values = value
                .as_array()
                .ok_or_else(|| Failure::invalid(format!("{child} must be a list")))?;
            if !target[key].is_array() {
                target[key] = json!([]);
            }
            if let Some(list) = target[key].as_array_mut() {
                list.extend(values.iter().cloned());
            }
            stamp(&target[key], &child, origin, provenance);
        } else if value.is_object() {
            block(&mut target[key], value, &child, origin, provenance)?;
        } else if value.is_null() {
            target.as_object_mut().map(|o| o.remove(key));
            forget(provenance, &child);
        } else {
            target[key] = value.clone();
            forget(provenance, &child);
            stamp(value, &child, origin, provenance);
        }
    }
    Ok(())
}
fn sequence(
    target: &mut Value,
    value: &Value,
    path: &str,
    origin: &Provenance,
    provenance: &mut BTreeMap<String, Provenance>,
) -> Result<()> {
    let values = value
        .as_array()
        .ok_or_else(|| Failure::invalid(format!("{path} must be a list")))?;
    if !target.is_array() {
        *target = json!([]);
    }
    let identity = if path == "/move/blockers" {
        "label"
    } else {
        "id"
    };
    let mut entries: Vec<(Value, BTreeMap<String, Provenance>)> = target
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, item)| {
            let prefix = format!("{path}/{i}");
            let fields = provenance
                .iter()
                .filter_map(|(key, value)| {
                    key.strip_prefix(&prefix)
                        .map(|suffix| (suffix.into(), value.clone()))
                })
                .collect();
            (item.clone(), fields)
        })
        .collect();
    for value in values {
        let id = value[identity]
            .as_str()
            .ok_or_else(|| Failure::invalid(format!("{path} entry needs {identity}")))?;
        let position = entries.iter().position(|(item, _)| item[identity] == id);
        if value["remove"] == true || path == "/ticks/checks" && value["enabled"] == false {
            if let Some(position) = position {
                entries.remove(position);
            }
            continue;
        }
        let mut fields = BTreeMap::new();
        let mut item = assigned(value, origin);
        if let Some(position) = position {
            let (inherited, inherited_fields) = &entries[position];
            if path == "/ticks/checks" {
                let mut combined = inherited.clone();
                for (key, value) in item.as_object().into_iter().flatten() {
                    combined[key] = value.clone();
                }
                item = combined;
                fields = inherited_fields.clone();
            }
            stamp(value, "", origin, &mut fields);
            entries[position] = (item, fields);
        } else {
            stamp(&item, "", origin, &mut fields);
            let before = value["before"]
                .as_str()
                .and_then(|id| entries.iter().position(|(item, _)| item[identity] == id));
            let after = value["after"]
                .as_str()
                .and_then(|id| entries.iter().position(|(item, _)| item[identity] == id))
                .map(|i| i + 1);
            entries.insert(before.or(after).unwrap_or(entries.len()), (item, fields));
        }
    }
    forget(provenance, path);
    for (i, (_, fields)) in entries.iter().enumerate() {
        for (suffix, origin) in fields {
            provenance.insert(format!("{path}/{i}{suffix}"), origin.clone());
        }
    }
    *target = Value::Array(entries.into_iter().map(|(item, _)| item).collect());
    Ok(())
}
