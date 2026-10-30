use super::{Framework, Loader};
use crate::config::document::error;
use airship_protocol::public::ErrorRecord;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub fn roles(framework: &Framework, config: &Value) -> Vec<Value> {
    framework.role_order.iter().filter_map(|name| {
        let role = framework.roles.get(name)?;
        let fields = &role.fields;
        let runtime = role.runtime.clone().or_else(|| config["defaults"][format!("{}_runtime", role.kind)].as_str().map(str::to_owned));
        Some(json!({"name":name,"kind":role.kind,"summary":role.summary,"ref":fields.get("ref").cloned().unwrap_or_else(||json!({"type":"none","pattern":null,"help":""})),"flags":fields.get("flags").cloned().unwrap_or_else(||json!([])),"default_tier":role.tier,"weight":fields.get("weight"),"runtime":runtime,"requires_unattended":fields.get("requires_unattended").and_then(Value::as_str).unwrap_or("no")}))
    }).collect()
}

pub fn tiers(framework: &Framework, config: &Value) -> Vec<Value> {
    framework
        .tier_order
        .iter()
        .filter_map(|name| {
            let tier = framework.tiers.get(name)?;
            let mut runtimes = BTreeSet::new();
            runtimes.extend(
                config["models"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(key, _)| key.as_str()),
            );
            runtimes.extend(tier.effort.keys().map(String::as_str));
            runtimes.extend(tier.model.keys().map(String::as_str));
            runtimes.extend(
                config["tiers"][name]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(key, _)| key.as_str()),
            );
            runtimes.remove("*");
            let mut effort = json!({});
            let mut model = json!({});
            for runtime in runtimes {
                for (field, declared, output) in [
                    ("effort", &tier.effort, &mut effort),
                    ("model", &tier.model, &mut model),
                ] {
                    output[runtime] = config["tiers"][name][runtime][field]
                        .as_str()
                        .map(|s| json!(s))
                        .or_else(|| {
                            declared
                                .get(runtime)
                                .or_else(|| declared.get("*"))
                                .map(|s| json!(s))
                        })
                        .unwrap_or_else(|| config["models"][runtime]["default"][field].clone());
                }
            }
            Some(json!({"name":name,"use":tier.usage,"effort":effort,"model":model}))
        })
        .collect()
}

pub fn describe(framework: &Framework, config: &Value) -> Value {
    let settings: Vec<Value> = framework
        .settings
        .iter()
        .map(|(key, schema)| {
            let mut value = json!(schema);
            value["key"] = json!(key);
            value["value"] = framework.values.get(key).cloned().unwrap_or(Value::Null);
            value
        })
        .collect();
    let ticks: Vec<Value> = framework.document["ticks"]["checks"].as_array().into_iter().flatten().map(|tick|json!({"id":tick["id"],"every_minutes":tick["every_minutes"],"enabled":tick.get("enabled").and_then(Value::as_bool).unwrap_or(true)})).collect();
    let parents: Vec<&str> = framework
        .chain
        .iter()
        .take(framework.chain.len().saturating_sub(1))
        .map(|origin| origin.identity.as_str())
        .collect();
    json!({"identity":framework.identity,"source":framework.source,"extends":parents,"roles":roles(framework,config),"tiers":tiers(framework,config),"settings":settings,"ticks":ticks,"warnings":framework.warnings})
}

pub fn block(document: &Value, name: &str) -> Result<Value, ErrorRecord> {
    let (top, entry) = name
        .split_once('.')
        .map_or((name, None), |(a, b)| (a, Some(b)));
    if !super::BLOCKS.contains(&top) {
        return Err(error(
            "invalid_value",
            format!("unknown framework block: {top}"),
        ));
    }
    let value = document.get(top).cloned().unwrap_or_else(|| json!({}));
    let Some(entry) = entry else {
        return Ok(value);
    };
    let key = match top {
        "brief" => Some("sections"),
        "ticks" => Some("checks"),
        _ => None,
    };
    if let Some(key) = key {
        let rows: Vec<Value> = value[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["id"] == entry)
            .cloned()
            .collect();
        if !rows.is_empty() {
            return Ok(json!({top:{key:rows}}));
        }
    } else if let Some(value) = value.get(entry) {
        return Ok(json!({top:{entry:value}}));
    }
    Err(error(
        "unknown_key",
        format!("unknown framework block entry: {name}"),
    ))
}

pub fn changes(base: &Value, current: &Value) -> Vec<Value> {
    fn clean(value: &Value) -> Value {
        match value {
            Value::Object(object) => Value::Object(
                object
                    .iter()
                    .filter(|(key, _)| !key.starts_with('$'))
                    .map(|(key, value)| (key.clone(), clean(value)))
                    .collect(),
            ),
            Value::Array(rows) => Value::Array(rows.iter().map(clean).collect()),
            _ => value.clone(),
        }
    }
    fn walk(base: &Value, current: &Value, prefix: &str, output: &mut Vec<Value>) {
        let keys: BTreeSet<&str> = base
            .as_object()
            .into_iter()
            .flatten()
            .chain(current.as_object().into_iter().flatten())
            .map(|(key, _)| key.as_str())
            .filter(|key| !key.starts_with('$'))
            .collect();
        for key in keys {
            let path = if prefix.is_empty() {
                key.to_owned()
            } else {
                format!("{prefix}.{key}")
            };
            match (base.get(key), current.get(key)) {
                (None, Some(_)) => output.push(json!({"path":path,"kind":"added"})),
                (Some(_), None) => output.push(json!({"path":path,"kind":"removed"})),
                (Some(a), Some(b)) if a.is_object() && b.is_object() => walk(a, b, &path, output),
                (Some(a), Some(b)) if a != b => output.push(json!({"path":path,"kind":"changed"})),
                _ => {}
            }
        }
    }
    let mut result = Vec::new();
    walk(&clean(base), &clean(current), "", &mut result);
    result
}

pub fn list(
    loader: &Loader<'_>,
    active: &Framework,
    host: &str,
    overrides: &Value,
) -> Result<Value, ErrorRecord> {
    let mut names = BTreeSet::new();
    for path in loader.bundled.keys() {
        if let Some(name) = path.strip_suffix("/framework.json") {
            names.insert(name.to_string());
        }
    }
    for root in [
        loader.home.join("lib/frameworks"),
        loader.home.join("frameworks"),
    ] {
        match std::fs::read_dir(root) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry.map_err(|e| error("internal", e.to_string()))?;
                    if entry.path().join("framework.json").is_file() {
                        names.insert(entry.file_name().to_string_lossy().into_owned());
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(error("internal", e.to_string())),
        }
    }
    let mut rows = Vec::new();
    for name in names {
        if let Ok(framework) = loader.load(&name, overrides) {
            rows.push(list_row(&framework, active, host));
        }
    }
    if active.source == "path" && active.failure.is_none() {
        rows.push(list_row(active, active, host));
    }
    Ok(json!({"active":active.identity,"frameworks":rows}))
}
fn list_row(framework: &Framework, active: &Framework, host: &str) -> Value {
    let digest = framework.identity.split_once('+').map(|(_, digest)| digest);
    json!({"name":framework.document["name"],"version":framework.document["version"],"source":framework.source,"path":framework.chain.last().map(|origin|&origin.directory),"digest":digest,"active":framework.identity==active.identity,"hosts":{host:digest}})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keyed_blocks_and_provenance_diff() -> Result<(), Box<dyn std::error::Error>> {
        let doc = json!({"brief":{"sections":[{"id":"a","file":"a.md"},{"id":"b","file":"b.md"}]},"roles":{"work":{"kind":"lane","$from":"child"}}});
        assert_eq!(
            block(&doc, "brief.b").map_err(|e| std::io::Error::other(e.message))?,
            json!({"brief":{"sections":[{"id":"b","file":"b.md"}]}})
        );
        assert!(block(&doc, "roles.missing").is_err());
        assert_eq!(
            changes(
                &json!({"roles":{"work":{"kind":"lane","$from":"parent"}}}),
                &json!({"roles":{"work":{"kind":"lane","$from":"child"}},"new":true})
            ),
            json!([{"path":"new","kind":"added"}])
                .as_array()
                .ok_or("array")?
                .to_vec()
        );
        Ok(())
    }
}
