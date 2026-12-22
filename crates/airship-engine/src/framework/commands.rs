use super::{Framework, Loader, Tier};
use crate::config::document::error;
use airship_protocol::public::ErrorRecord;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub fn role_tiers(framework: &Framework, config: &Value) -> BTreeMap<String, String> {
    let mut defaults = BTreeMap::new();
    for (name, role) in &framework.roles {
        if let Some(tier) = &role.tier {
            defaults.insert(name.clone(), tier.clone());
        }
    }
    for (name, tier) in config["role_tiers"].as_object().into_iter().flatten() {
        if let Some(tier) = tier.as_str() {
            defaults.insert(name.clone(), tier.to_owned());
        }
    }
    defaults
}

pub fn roles(framework: &Framework, config: &Value) -> Vec<Value> {
    let defaults = role_tiers(framework, config);
    framework.role_order.iter().filter_map(|name| {
        let role = framework.roles.get(name)?;
        let fields = &role.fields;
        let runtime = role.runtime.clone().or_else(|| config["defaults"][format!("{}_runtime", role.kind)].as_str().map(str::to_owned));
        Some(json!({"name":name,"kind":role.kind,"summary":role.summary,"ref":fields.get("ref").cloned().unwrap_or_else(||json!({"type":"none","pattern":null,"help":""})),"flags":fields.get("flags").cloned().unwrap_or_else(||json!([])),"default_tier":defaults.get(name),"weight":fields.get("weight"),"runtime":runtime,"requires_unattended":fields.get("requires_unattended").and_then(Value::as_str).unwrap_or("no")}))
    }).collect()
}

pub fn tier_order(framework: &Framework, config: &Value) -> Vec<String> {
    let mut order = framework.tier_order.clone();
    order.extend(
        config["tiers"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(name, _)| !framework.tiers.contains_key(*name))
            .map(|(name, _)| name.clone()),
    );
    order
}

pub fn tier(framework: &Framework, config: &Value, name: &str) -> Result<Tier, ErrorRecord> {
    let Some(overlay) = config["tiers"].get(name) else {
        return framework
            .require_tier(name)
            .cloned()
            .map_err(|e| error(&e.code, e.message));
    };
    let mut tier = framework.tiers.get(name).cloned().unwrap_or_default();
    if let Some(usage) = overlay["use"].as_str() {
        tier.usage = usage.into();
    }
    for (runtime, value) in overlay["effort"].as_object().into_iter().flatten() {
        if let Some(effort) = value.as_str() {
            tier.effort.insert(runtime.clone(), effort.into());
        }
    }
    Ok(tier)
}

pub fn tier_listing(framework: &Framework, config: &Value) -> Value {
    let order = tier_order(framework, config);
    let mut listing = json!({"default":framework.document["tiers"]["default"], "order":order, "tiers":tiers(framework,config), "role_tiers":role_tiers(framework,config)});
    if order.len() > airship_protocol::tiers::MAX_TIERS {
        listing["warnings"] = json!([{
            "code":"tier_limit_exceeded",
            "message":format!("{} effective tiers exceed the limit of 32", order.len()),
            "hint":"Reset role references and remove unused custom tiers with airship tiers rm NAME."
        }]);
    }
    listing
}

pub fn tiers(framework: &Framework, config: &Value) -> Vec<Value> {
    tier_order(framework, config)
        .iter()
        .filter_map(|name| {
            let tier = tier(framework, config, name).ok()?;
            let overlay = &config["tiers"][name];
            let source = if overlay.is_null() { "framework" } else if framework.tiers.contains_key(name) { "override" } else { "config" };
            let options = overlay.get("options").cloned().unwrap_or_else(||json!([]));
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
                overlay
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(key, _)| key.as_str()),
            );
            for field in ["*", "effort", "use", "options"] {
                runtimes.remove(field);
            }
            let mut effort = json!({});
            let mut model = json!({});
            for runtime in runtimes {
                for (field, declared, output) in [
                    ("effort", &tier.effort, &mut effort),
                    ("model", &tier.model, &mut model),
                ] {
                    let declared = declared.get(runtime).or_else(|| declared.get("*"));
                    let pinned = config["models"][runtime]["default"][field].as_str();
                    let fallback = if field == "model" {
                        pinned.or(declared.map(String::as_str))
                    } else {
                        declared.map(String::as_str).or(pinned)
                    };
                    output[runtime] =
                        json!(config["tiers"][name][runtime][field].as_str().or(fallback));
                }
            }
            Some(json!({"name":name,"use":tier.usage,"effort":effort,"model":model,"options":options,"source":source}))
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

pub fn unified_diff(base: &Value, current: &Value, name: &str) -> Result<String, ErrorRecord> {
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
    let left =
        serde_json::to_string_pretty(&clean(base)).map_err(|e| error("internal", e.to_string()))?;
    let right = serde_json::to_string_pretty(&clean(current))
        .map_err(|e| error("internal", e.to_string()))?;
    if left == right {
        return Ok(String::new());
    }
    let left: Vec<&str> = left.lines().collect();
    let right: Vec<&str> = right.lines().collect();
    let mut edits = Vec::new();
    if left.len().saturating_mul(right.len()) <= 4_000_000 {
        let width = right.len() + 1;
        let mut lengths = vec![0u32; (left.len() + 1) * width];
        for i in (0..left.len()).rev() {
            for j in (0..right.len()).rev() {
                lengths[i * width + j] = if left[i] == right[j] {
                    lengths[(i + 1) * width + j + 1] + 1
                } else {
                    lengths[(i + 1) * width + j].max(lengths[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < left.len() || j < right.len() {
            if i < left.len() && j < right.len() && left[i] == right[j] {
                edits.push((' ', left[i]));
                i += 1;
                j += 1;
            } else if i < left.len()
                && (j == right.len() || lengths[(i + 1) * width + j] >= lengths[i * width + j + 1])
            {
                edits.push(('-', left[i]));
                i += 1;
            } else {
                edits.push(('+', right[j]));
                j += 1;
            }
        }
    } else {
        edits.extend(left.iter().map(|line| ('-', *line)));
        edits.extend(right.iter().map(|line| ('+', *line)));
    }
    let changes: Vec<usize> = edits
        .iter()
        .enumerate()
        .filter_map(|(index, (kind, _))| (*kind != ' ').then_some(index))
        .collect();
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for index in changes {
        let start = index.saturating_sub(3);
        let end = (index + 4).min(edits.len());
        if let Some(group) = groups.last_mut().filter(|group| start <= group.1) {
            group.1 = end;
        } else {
            groups.push((start, end));
        }
    }
    fn range(start: usize, count: usize) -> String {
        match count {
            0 => format!("{},0", start.saturating_sub(1)),
            1 => start.to_string(),
            _ => format!("{start},{count}"),
        }
    }
    let mut output = vec!["--- parent\n".to_owned(), format!("+++ {name}\n")];
    for (start, end) in groups {
        let old_start = 1 + edits[..start]
            .iter()
            .filter(|(kind, _)| *kind != '+')
            .count();
        let new_start = 1 + edits[..start]
            .iter()
            .filter(|(kind, _)| *kind != '-')
            .count();
        let old_count = edits[start..end]
            .iter()
            .filter(|(kind, _)| *kind != '+')
            .count();
        let new_count = edits[start..end]
            .iter()
            .filter(|(kind, _)| *kind != '-')
            .count();
        output.push(format!(
            "@@ -{} +{} @@\n",
            range(old_start, old_count),
            range(new_start, new_count)
        ));
        output.extend(
            edits[start..end]
                .iter()
                .map(|(kind, line)| format!("{kind}{line}")),
        );
    }
    Ok(output.join("\n"))
}

#[cfg(test)]
mod diff_tests {
    use super::*;
    #[test]
    fn unified_text_ignores_provenance_and_has_context_ranges()
    -> Result<(), Box<dyn std::error::Error>> {
        let same = unified_diff(
            &json!({"a":1,"$from":"parent"}),
            &json!({"a":1,"$from":"child"}),
            "child",
        )
        .map_err(|e| std::io::Error::other(e.message))?;
        assert!(same.is_empty());
        let diff = unified_diff(&json!({"a":1}), &json!({"a":2}), "child")
            .map_err(|e| std::io::Error::other(e.message))?;
        assert_eq!(
            diff,
            "--- parent\n\n+++ child\n\n@@ -1,3 +1,3 @@\n\n {\n-  \"a\": 1\n+  \"a\": 2\n }"
        );
        Ok(())
    }
}
