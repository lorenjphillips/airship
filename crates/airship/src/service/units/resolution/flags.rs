use super::*;
use airship_engine::framework::{Role, flags::declarations};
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
    let role_name = text(invocation, "role");
    let declared = declarations(role_name, role.and_then(|role| role.fields.get("flags")))
        .map_err(|failure| error(&failure.code, failure.message))?;
    for (name, flag) in declared {
        if let Some(value) = supplied.remove(name) {
            let value = flag.parse(&value).ok_or_else(|| {
                let mut failure = ErrorRecord::usage(format!(
                    "invalid value for --{name}, expected {}",
                    flag.kind
                ));
                if flag.kind == "bool" {
                    failure.hint = Some(format!(
                        "Put role flags after the role and reference, or use --{name}=true."
                    ));
                }
                failure
            })?;
            flags.insert(name.into(), value);
        } else if let Some(default) = flag.default {
            flags.insert(name.into(), default);
        }
    }
    if let Some(name) = supplied.keys().next() {
        return Err(ErrorRecord::usage(format!(
            "unknown option --{name} for role {role_name}"
        )));
    }
    Ok(flags)
}

#[cfg(test)]
mod tests {
    use super::{CommandId, Invocation, Value, json};
    use crate::service::units::{snapshot, start_tests::*};
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn delegated_lane_flags_and_resolved_vars_are_saved_on_the_target() -> TestResult {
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
            fs::write(
                dir.join("resolve"),
                r#"#!/bin/sh
cat >/dev/null
printf '%s' '{"api":1,"ok":true,"result":{"vars":{"default_branch":"main"}}}'
"#,
            )?;
            fs::set_permissions(dir.join("resolve"), fs::Permissions::from_mode(0o755))?;
            let mut framework = json!({
                "api":1,"name":"sample","summary":"Synthetic framework","version":"1.0.0",
                "requires_core":">=1.0,<2",
                "roles":{"gate":{"kind":"lane","runtime":"stub","resolve":"resolve","run":"run"},
                    "inspect":{"kind":"lane","runtime":"stub","run":"run","flags":[
                    {"name":"strict","type":"bool","default":true},
                    {"name":"label","type":"text","default":null},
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
                ("paths", json!(["", "--host=x"])),
                ("paths", json!(["a", "  "])),
                ("paths", json!(",x")),
            ] {
                call.arguments.insert("flags".into(), json!({field:value}));
                let refused = submit(&call).await?.err().ok_or("invalid flags accepted")?;
                assert_eq!(refused.code, "bad_args", "{refused:?}");
                assert!(refused.message.contains(field), "{refused:?}");
            }
            for (name, supplied, expected) in [
                (
                    "typed",
                    json!({"strict":false, "label":"true,a=b", "paths":[" a,b "," c"]}),
                    json!({"strict":false, "label":"true,a=b", "paths":["a,b","c"]}),
                ),
                (
                    "words",
                    json!({"strict":"false","paths":" a, b "}),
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
                if expected.get("label").is_none() {
                    assert!(runner.specification["flags"].get("label").is_none());
                }
                for (key, value) in expected.as_object().ok_or("flags")? {
                    assert_eq!(runner.specification["flags"][key], *value);
                }
            }
            let mut gate = invocation(&fixture.0);
            gate.command = CommandId::Lane;
            gate.arguments["role"] = json!("gate");
            gate.arguments.insert("ref".into(), json!("main"));
            submit(&gate).await?.map_err(failure)?;
            let saved = snapshot(&service).await.map_err(failure)?;
            let runner = saved
                .units
                .iter()
                .find(|unit| unit.name == "child")
                .and_then(|unit| unit.spec.runner.as_ref())
                .ok_or("missing gate runner")?;
            assert_eq!(runner.specification["ref"], "main");
            assert_eq!(runner.specification["vars"]["default_branch"], "main");

            framework["roles"]["inspect"]["flags"][0]["default"] = json!("yes");
            fs::write(dir.join("framework.json"), framework.to_string())?;
            let mut call = invocation(&fixture.0);
            call.command = CommandId::Lane;
            call.arguments["role"] = json!("inspect");
            let refused = submit(&call)
                .await?
                .err()
                .ok_or("invalid declaration accepted")?;
            assert_eq!(refused.code, "framework_invalid", "{refused:?}");
            assert!(
                refused.message.contains("inspect") && refused.message.contains("strict"),
                "{refused:?}"
            );
            Ok(())
        })
    }
}
