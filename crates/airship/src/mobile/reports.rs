use airship_protocol::{CommandId, public::Envelope};
use serde_json::{Value, json};

fn fields(row: &Value, keys: &[&str]) -> Value {
    let mut out = json!({});
    for key in keys {
        let value = &row[*key];
        if value.is_string() || value.is_number() || value.is_boolean() {
            out[*key] = value.clone();
        }
    }
    out
}

fn rows(input: &Value, project: impl Fn(&Value) -> Value) -> Value {
    input.as_array().map_or(Value::Null, |rows| {
        Value::Array(rows.iter().map(project).collect())
    })
}

fn account(row: &Value) -> Value {
    let mut out = fields(
        row,
        &[
            "id",
            "runtime",
            "name",
            "signed_in",
            "plan",
            "exhausted_until",
        ],
    );
    out["windows"] = rows(&row["windows"], |window| {
        fields(
            window,
            &["id", "used_percent", "resets_at", "observed_at", "state"],
        )
    });
    out
}

fn agent(row: &Value) -> Value {
    let mut out = fields(row, &["runtime", "account", "installed"]);
    if let Some(models) = row["models"].as_array() {
        out["models"] = Value::Array(
            models
                .iter()
                .filter(|model| model["provider"].is_string() && model["hidden"] != true)
                .map(|model| fields(model, &["id", "provider"]))
                .collect(),
        );
    }
    out
}

pub(super) fn project(command: CommandId, envelope: &mut Envelope) {
    envelope.warnings.clear();
    if let Some(error) = &mut envelope.error {
        error.message = "Host report unavailable or incomplete".into();
        error.hint = None;
        error.details = json!({});
    }
    let data = &envelope.data;
    let host = &data["hosts"][0];
    let single = data["hosts"]
        .as_array()
        .is_some_and(|hosts| hosts.len() == 1);
    envelope.data = match command {
        CommandId::AccountsLs => {
            let mut out = json!({"accounts":rows(&data["accounts"], account)});
            if let Some(complete) = data["complete"].as_bool() {
                out["complete"] = json!(complete);
            }
            out
        }
        CommandId::ProvidersLs => json!({"providers":rows(&data["providers"], |row| {
            let mut provider = fields(row, &["id","name"]);
            provider["key_present"] = json!(row["key_present"].as_bool());
            provider
        })}),
        CommandId::Usage
            if single && host["id"] == envelope.host && host["scope"] == "retained_sessions" =>
        {
            fields(host, &["tokens", "tokens_complete", "scope"])
        }
        CommandId::LaunchOptions if single && host["host"] == envelope.host => {
            json!({"agents":rows(&host["agents"], agent)})
        }
        _ => Value::Null,
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projections_only_pass_display_fields() {
        let private = json!({"home":"private","headers":{"auth":"private"},"key":"private"});
        let data = json!({
            "complete":false,
            "providers":[{"id":"p","name":"Provider","base_url":"private","headers":private,"key_present":true,"models":[private]},{"id":"unknown","key_present":"private"}],
            "accounts":[{"id":"r:a","runtime":"r","home":"private","email":"private","plan":private,"windows":[{"id":"5h","used_percent":40,"raw":private}]}],
            "hosts":[{"id":"a","host":"a","tokens":25,"scope":"retained_sessions","units":[private],"last":private,
                "agents":[{"account":"r:a","runtime":"r","models":[{"id":"m","provider":"p","headers":private},
                    {"id":"private"},{"id":"private","provider":"p","hidden":true}]}]}]
        });
        for (command, expected) in [
            (
                CommandId::ProvidersLs,
                json!({"providers":[{"id":"p","name":"Provider","key_present":true},{"id":"unknown","key_present":null}]}),
            ),
            (
                CommandId::AccountsLs,
                json!({"complete":false,"accounts":[{"id":"r:a","runtime":"r","windows":[{"id":"5h","used_percent":40}]}]}),
            ),
            (
                CommandId::Usage,
                json!({"tokens":25,"scope":"retained_sessions"}),
            ),
            (
                CommandId::LaunchOptions,
                json!({"agents":[{"account":"r:a","runtime":"r","models":[{"id":"m","provider":"p"}]}]}),
            ),
        ] {
            let mut error = crate::service::error("partial", "private");
            error.details = private.clone();
            error.hint = Some("private".into());
            let mut reply = Envelope::failure(command.wire(), "a", error);
            reply.data = data.clone();
            reply.warnings.push(airship_protocol::public::Warning {
                code: "test".into(),
                message: "private".into(),
                hint: None,
            });
            project(command, &mut reply);
            assert_eq!(reply.data, expected);
            assert!(!json!(reply).to_string().contains("private"));
        }
        for command in [CommandId::Usage, CommandId::LaunchOptions] {
            let mut reply = Envelope::success(command.wire(), "b", data.clone());
            project(command, &mut reply);
            assert!(reply.data.is_null());
        }
    }
}
