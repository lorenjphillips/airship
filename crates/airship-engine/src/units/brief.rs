use crate::framework::{Failure, Framework, commands, render};
use serde_json::{Value, json};
use std::path::Path;

pub fn context(framework: &Framework, config: &Value, host: &str, home: &Path) -> Value {
    let unit = home.join("validation/unit");
    let workspace = home.join("validation/workspace");
    let host_config = config["hosts"][host].clone();
    let runtime: serde_json::Map<String, Value> = config["models"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, _)| (key.clone(), Value::Bool(false)))
        .collect();
    let mut tiers = commands::tiers(framework, config);
    for tier in &mut tiers {
        for field in ["effort", "model"] {
            if let Some(map) = tier[field].as_object_mut() {
                map.retain(|_, value| !value.is_null());
            }
        }
    }
    json!({"operator":"operator","core":{"version":env!("CARGO_PKG_VERSION")},"unit":{"name":"sample","role":"sample","kind":"lane","runtime":"sample","dir":workspace,"unit_dir":unit,"handoff_path":unit.join("handoff.md"),"caps":{"refresh":true,"inbox":true,"restart":true},"parent":null},"host":host_config,"hosts":[host_config],"repo":{"name":"sample","remote":"","default_branch":"main"},"roles":commands::roles(framework,config),"tiers":tiers,"role_tiers":commands::role_tiers(framework,config),"settings":framework.values,"runtime":runtime,"permission":{"mode":"ask","ask":true,"auto":false,"unattended":false},"decisions":config["decisions"],"ctx_limit":1000,"ref":"sample","slug":"sample","vars":{"title":"Sample task","branch":"feature","base":"main"},"goal":"Sample task","k":1,"lim":1000,"parent":null,"n":1})
}

pub fn compose(
    framework: &Framework,
    role: &str,
    kind: &str,
    context: &Value,
) -> Result<String, Failure> {
    compose_with_sections(framework, role, kind, context, |_, _| {})
}

pub fn compose_with_sections(
    framework: &Framework,
    role: &str,
    kind: &str,
    context: &Value,
    mut on_section: impl FnMut(&str, &str),
) -> Result<String, Failure> {
    let mut output = format!(
        "You are {} on {}. Use airship commands to inspect managed units and communicate. Follow the assigned scope and host permission policy.\n",
        context["unit"]["name"].as_str().unwrap_or("unit"),
        context["host"]["label"].as_str().unwrap_or("local")
    );
    for (index, section) in framework.document["brief"]["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if section["for"]
            .as_array()
            .is_some_and(|roles| !roles.iter().any(|value| value == kind || value == role))
        {
            continue;
        }
        if let Some(condition) = section["when"].as_str() {
            let source = format!("{{{{#if {condition}}}}}yes{{{{/if}}}}");
            if render(&source, context)?.is_empty() {
                continue;
            }
        }
        if let Some(source) = framework.read_text(&format!("/brief/sections/{index}/file"))? {
            let rendered = render(&source, context)?;
            if let Some(id) = section["id"].as_str() {
                on_section(id, &rendered);
            }
            output.push('\n');
            output.push_str(&rendered);
            output.push('\n');
        }
    }
    let pointer = format!(
        "/roles/{}/prompt",
        role.replace('~', "~0").replace('/', "~1")
    );
    if let Some(source) = framework.read_text(&pointer)? {
        output.push('\n');
        output.push_str(&render(&source, context)?);
        output.push('\n');
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_framework_composition_is_read_only() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-brief-{}",
            crate::operations::random_hex(16)?
        ));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let loader = crate::framework::Loader::new(&root);
            let framework = loader.active("missing", &Value::Null);
            let input = context(&framework, &json!({}), "sample", &root);
            let brief = compose(&framework, "sample", "agent", &input)?;
            assert!(brief.contains("sample"));
            Ok(())
        })();
        std::fs::remove_dir_all(&root)?;
        result
    }
}
