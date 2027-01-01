use super::*;
use airship_engine::framework::Role;
use serde_json::Map;

pub(super) fn resolve(
    invocation: &Invocation,
    role: Option<&Role>,
) -> Result<Map<String, Value>, ErrorRecord> {
    let mut flags = invocation.arguments.clone();
    if invocation.command != CommandId::Lane {
        return Ok(flags);
    }
    let mut supplied = match flags.remove("flags") {
        None => Map::new(),
        Some(Value::Object(map)) => map,
        Some(_) => return Err(ErrorRecord::usage("flags must be an object")),
    };
    let declarations = role
        .and_then(|role| role.fields.get("flags"))
        .and_then(Value::as_array);
    let lane = catalog::find("lane").ok_or_else(|| error("internal", "missing lane command"))?;
    for flag in declarations.into_iter().flatten() {
        let Some(name) = flag["name"].as_str() else {
            continue;
        };
        let Some(value) = supplied
            .remove(name)
            .or_else(|| flag.get("default").cloned())
        else {
            continue;
        };
        let option = format!("--{name}");
        if lane
            .args
            .iter()
            .chain(catalog::GLOBAL_FLAGS)
            .any(|arg| arg.name == name || arg.flags.contains(&option.as_str()))
        {
            return Err(ErrorRecord::usage(format!(
                "{option} conflicts with a catalog argument"
            )));
        }
        let kind = flag["type"].as_str().unwrap_or_default();
        let value = typed(kind, value).ok_or_else(|| {
            ErrorRecord::usage(format!("invalid value for {option}, expected {kind}"))
        })?;
        flags.insert(name.into(), value);
    }
    if let Some(name) = supplied.keys().next() {
        return Err(ErrorRecord::usage(format!(
            "unknown option --{name} for role {}",
            text(invocation, "role")
        )));
    }
    Ok(flags)
}

fn typed(kind: &str, value: Value) -> Option<Value> {
    match (kind, value) {
        ("bool", value @ Value::Bool(_)) | ("text", value @ Value::String(_)) => Some(value),
        ("bool", Value::String(value)) => value.parse::<bool>().ok().map(Value::Bool),
        ("list", Value::String(value)) => value
            .split(',')
            .map(|item| {
                let item = item.trim();
                (!item.is_empty()).then(|| Value::String(item.into()))
            })
            .collect::<Option<Vec<_>>>()
            .map(Value::Array),
        ("list", Value::Array(items)) if items.iter().all(Value::is_string) => {
            Some(Value::Array(items))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{CommandId, Invocation, Value, json};
    use crate::service::units::{snapshot, start_tests::*};
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn delegated_lane_flags_are_checked_and_saved_on_the_target() -> TestResult {
        run(async {
            let fixture = Fixture::new()?;
            let service = service(&fixture.0).await?;
            let submit = async |call: &Invocation| -> TestResult<crate::service::ReplyResult> {
                let origin = Fixture::new()?;
                let (mut caller, _left, _right) =
                    delegated(&origin.0, true, Default::default()).await?;
                Ok(crate::service::dispatch(
                    &service,
                    &mut caller,
                    call,
                    Some(request_key()?),
                    None,
                )
                .await)
            };
            let dir = service.home.join("frameworks/sample");
            fs::create_dir_all(&dir)?;
            fs::write(dir.join("run"), "#!/bin/sh\nexit 0\n")?;
            fs::set_permissions(dir.join("run"), fs::Permissions::from_mode(0o755))?;
            let framework = json!({
                "api":1,"name":"sample","summary":"Synthetic framework","version":"1.0.0",
                "requires_core":">=1.0,<2",
                "roles":{"inspect":{"kind":"lane","runtime":"stub","run":"run","flags":[
                    {"name":"strict","type":"bool","default":true},
                    {"name":"label","type":"text"},
                    {"name":"paths","type":"list"}
                ]}}
            });
            fs::write(dir.join("framework.json"), framework.to_string())?;
            let config = service.home.join("config.json");
            let mut document: Value = serde_json::from_slice(&fs::read(&config)?)?;
            document["framework"] = json!("sample");
            fs::write(&config, document.to_string())?;

            let mut call = invocation(&fixture.0);
            call.command = CommandId::Lane;
            call.arguments["role"] = json!("inspect");
            for (field, value) in [
                ("tire", json!("best")),
                ("draft", json!(true)),
                ("strict", json!("maybe")),
                ("label", json!(true)),
                ("paths", json!(["a", false])),
            ] {
                call.arguments.insert("flags".into(), json!({field:value}));
                let refused = submit(&call).await?.err().ok_or("invalid flags accepted")?;
                assert_eq!(refused.code, "bad_args", "{refused:?}");
                assert!(refused.message.contains(field), "{refused:?}");
            }
            let typed = json!({"strict":false, "label":"true,a=b", "paths":["a,b","c"]});
            for (name, supplied, expected) in [
                ("typed", typed.clone(), typed),
                (
                    "words",
                    json!({"strict":"false","paths":"a,b"}),
                    json!({"strict":false,"paths":["a","b"]}),
                ),
                (
                    "defaults",
                    json!({"label":"ready"}),
                    json!({"strict":true,"label":"ready"}),
                ),
            ] {
                call.arguments["name"] = json!(name);
                call.arguments["flags"] = supplied;
                submit(&call).await?.map_err(failure)?;
                let saved = snapshot(&service).await.map_err(failure)?;
                let runner = saved
                    .units
                    .iter()
                    .find(|unit| unit.name == name)
                    .and_then(|unit| unit.spec.runner.as_ref())
                    .ok_or("missing runner")?;
                for (key, value) in expected.as_object().ok_or("flags")? {
                    assert_eq!(runner.specification["flags"][key], *value);
                }
            }
            Ok(())
        })
    }
}
