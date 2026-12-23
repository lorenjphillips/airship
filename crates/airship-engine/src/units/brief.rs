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
                map.retain(|_, value| !value.is_null() && value.as_str() != Some(""));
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
    let mut output = vec![identity(context, kind)];
    for (index, section) in sections(framework, &[kind, role]) {
        if let Some(rendered) = section_text(framework, index, section, context)? {
            if let Some(id) = section["id"].as_str() {
                on_section(id, &rendered);
            }
            output.push(rendered);
        }
    }
    if let Some(prompt) = role_prompt(framework, role, context)? {
        output.push(prompt);
    }
    Ok(finish(output))
}

const HOST_KEYS: [&str; 9] = [
    "operator",
    "core",
    "host",
    "hosts",
    "roles",
    "tiers",
    "role_tiers",
    "settings",
    "decisions",
];

pub struct Lane {
    pub system: String,
    pub task: String,
}

pub fn lane(framework: &Framework, role: &str, context: &Value) -> Result<Lane, Failure> {
    let shared = Value::Object(
        HOST_KEYS
            .iter()
            .filter_map(|key| Some(((*key).to_owned(), context.get(*key)?.clone())))
            .collect(),
    );
    let every_lane: Vec<usize> = sections(framework, &["lane"])
        .map(|(index, _)| index)
        .collect();
    let mut system = Vec::new();
    let mut task = vec![identity(context, "lane")];
    for (index, section) in sections(framework, &["lane", role]) {
        let common = every_lane
            .contains(&index)
            .then(|| section_text(framework, index, section, &shared));
        let (target, text) = match common {
            Some(Ok(text)) => (&mut system, text),
            _ => (&mut task, section_text(framework, index, section, context)?),
        };
        target.extend(text.map(|text| text.trim().to_owned()));
    }
    task.extend(role_prompt(framework, role, context)?.map(|text| text.trim().to_owned()));
    system.retain(|text| !text.is_empty());
    task.retain(|text| !text.is_empty());
    Ok(Lane {
        system: finish(system),
        task: finish(task),
    })
}

fn finish(parts: Vec<String>) -> String {
    parts
        .iter()
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn repository(executable: &Path, cwd: &Path) -> Value {
    let read = |args: &[&str]| super::plain::git(executable, cwd, args).ok();
    let Some(common) = read(&["rev-parse", "--path-format=absolute", "--git-common-dir"]) else {
        return json!({"name":null,"remote":null,"default_branch":null});
    };
    let remote = read(&["remote", "get-url", "origin"]);
    let name = remote
        .as_deref()
        .and_then(|remote| {
            remote
                .trim_end_matches('/')
                .rsplit(['/', ':'])
                .next()
                .map(|name| name.strip_suffix(".git").unwrap_or(name))
                .filter(|name| !name.is_empty())
        })
        .map(str::to_owned)
        .or_else(|| {
            let common = Path::new(&common);
            let root = if common.file_name().is_some_and(|name| name == ".git") {
                common.parent()?
            } else {
                common
            };
            root.file_name()?.to_str().map(str::to_owned)
        });
    let branch = read(&["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"])
        .and_then(|head| head.strip_prefix("refs/remotes/origin/").map(str::to_owned));
    json!({"name":name,"remote":remote,"default_branch":branch})
}

fn identity(context: &Value, kind: &str) -> String {
    let mut text = format!(
        "You are {} on {}.",
        context["unit"]["name"].as_str().unwrap_or("unit"),
        context["host"]["label"].as_str().unwrap_or("local")
    );
    if kind != "lane" {
        text.push_str(" Use airship commands to inspect managed units and communicate. Follow the assigned scope and host permission policy.");
    }
    text
}

fn sections<'a>(
    framework: &'a Framework,
    readers: &'a [&'a str],
) -> impl Iterator<Item = (usize, &'a Value)> {
    framework.document["brief"]["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter(move |(_, section)| {
            section["for"].as_array().is_none_or(|roles| {
                roles
                    .iter()
                    .any(|value| readers.iter().any(|reader| value == reader))
            })
        })
}

fn section_text(
    framework: &Framework,
    index: usize,
    section: &Value,
    context: &Value,
) -> Result<Option<String>, Failure> {
    if let Some(condition) = section["when"].as_str() {
        let source = format!("{{{{#if {condition}}}}}yes{{{{/if}}}}");
        if render(&source, context)?.is_empty() {
            return Ok(None);
        }
    }
    framework
        .read_text(&format!("/brief/sections/{index}/file"))?
        .map(|source| render(&source, context))
        .transpose()
}

fn role_prompt(
    framework: &Framework,
    role: &str,
    context: &Value,
) -> Result<Option<String>, Failure> {
    let pointer = format!(
        "/roles/{}/prompt",
        role.replace('~', "~0").replace('/', "~1")
    );
    framework
        .read_text(&pointer)?
        .map(|source| render(&source, context))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repository_metadata_follows_checkout_and_omits_unknowns()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-repo-{}",
            crate::operations::random_hex(16)?
        ));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let executable = Path::new("/usr/bin/git");
            assert!(repository(executable, &root)["name"].is_null());
            let checkout = root.join("project");
            std::fs::create_dir(&checkout)?;
            let run = |cwd: &Path, args: &[&str]| super::super::plain::git(executable, cwd, args);
            run(&checkout, &["init", "--initial-branch=trunk"])?;
            let unknown_branch = repository(executable, &checkout);
            assert_eq!(unknown_branch["name"], "project");
            assert!(unknown_branch["default_branch"].is_null());
            run(
                &checkout,
                &[
                    "remote",
                    "add",
                    "origin",
                    "ssh://git@example.invalid/team/widget.git",
                ],
            )?;
            run(
                &checkout,
                &[
                    "symbolic-ref",
                    "refs/remotes/origin/HEAD",
                    "refs/remotes/origin/trunk",
                ],
            )?;
            let known = repository(executable, &checkout);
            assert_eq!(known["name"], "widget");
            assert_eq!(known["default_branch"], "trunk");
            run(
                &checkout,
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "--allow-empty",
                    "-m",
                    "fixture",
                ],
            )?;
            let linked = root.join("lane");
            run(
                &checkout,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    linked.to_str().ok_or("path")?,
                ],
            )?;
            let nested = linked.join("nested");
            std::fs::create_dir(&nested)?;
            assert_eq!(repository(executable, &nested), known);
            run(&checkout, &["remote", "remove", "origin"])?;
            assert_eq!(repository(executable, &nested)["name"], "project");
            Ok(())
        })();
        std::fs::remove_dir_all(&root)?;
        result
    }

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
    #[test]
    fn a_lane_system_prompt_never_names_the_lane() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-brief-{}",
            crate::operations::random_hex(16)?
        ));
        let directory = root.join("frameworks/sample");
        std::fs::create_dir_all(&directory)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            for (name, text) in [
                ("rules", "Rules on {{host.label}}.\n\n"),
                ("place", "Work in {{unit.dir}}."),
                ("asking", "Ask first."),
                ("build", "\nBuilders test.\n"),
                ("chief", "Chiefs plan."),
                ("prompt", "Implement {{ref}}."),
            ] {
                std::fs::write(directory.join(name), text)?;
            }
            std::fs::write(
                directory.join("framework.json"),
                json!({"api":1,"name":"sample","summary":"Synthetic","version":"1.0.0","requires_core":">=1.0,<2",
                    "roles":{"build":{"kind":"lane","prompt":"prompt"},"review":{"kind":"lane"}},
                    "brief":{"sections":[
                        {"id":"rules","file":"rules"},
                        {"id":"place","file":"place","for":["lane"]},
                        {"id":"asking","file":"asking","for":["lane"],"when":"permission.ask"},
                        {"id":"build","file":"build","for":["build"]},
                        {"id":"chief","file":"chief","for":["orchestrator"]}]}})
                .to_string(),
            )?;
            let framework = crate::framework::Loader::new(&root).active("sample", &Value::Null);
            assert!(framework.failure.is_none(), "{:?}", framework.failure);
            let config = json!({"hosts":{"fixture":{"label":"Fixture"}}});
            let mut input = context(&framework, &config, "fixture", &root);
            input["unit"]["name"] = json!("first");
            input["ref"] = json!("task one");
            input["permission"]["ask"] = json!(true);
            let build = lane(&framework, "build", &input)?;
            assert_eq!(build.system, "Rules on Fixture.");
            let place = format!("Work in {}.", input["unit"]["dir"].as_str().ok_or("dir")?);
            for text in [
                "You are first on Fixture.",
                &place,
                "Ask first.",
                "Builders test.",
            ] {
                assert_eq!(build.task.matches(text).count(), 1, "{}", build.task);
            }
            assert!(build.task.ends_with("Implement task one."));
            let combined = compose(&framework, "build", "lane", &input)?;
            assert!(!combined.contains("\n\n\n"));
            assert!(combined.contains("Builders test.\n\nImplement task one."));
            input["ref"] = json!("{{host.label}}");
            let combined = compose(&framework, "build", "lane", &input)?;
            let literal = lane(&framework, "build", &input)?;
            for text in [&combined, &literal.task] {
                assert!(text.ends_with("Builders test.\n\nImplement {{host.label}}."));
                assert!(!text.contains("\n\n\n"));
            }
            assert_eq!(literal.system, build.system);
            input["ref"] = json!("task one");
            assert!(!build.task.contains("Chiefs"));
            input["unit"]["name"] = json!("second");
            input["unit"]["dir"] = json!("/fixture/other");
            input["permission"]["ask"] = json!(false);
            let review = lane(&framework, "review", &input)?;
            assert_eq!(review.system, build.system);
            let interactive = compose(&framework, "orchestrator", "agent", &input)?;
            assert_eq!(build.task.lines().next(), Some("You are first on Fixture."));
            assert_eq!(
                review.task.lines().next(),
                Some("You are second on Fixture.")
            );
            for sentence in [
                "Use airship commands to inspect managed units and communicate.",
                "Follow the assigned scope and host permission policy.",
            ] {
                for text in [
                    &build.system,
                    &build.task,
                    &review.system,
                    &review.task,
                    &combined,
                ] {
                    assert!(!text.contains(sentence));
                }
                assert!(interactive.contains(sentence));
            }
            assert!(!review.task.contains("Builders"));
            Ok(())
        })();
        std::fs::remove_dir_all(&root)?;
        result
    }
}
