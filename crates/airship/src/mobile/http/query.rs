use super::{Failure, flat_object};
use serde_json::{Value, json};

pub(super) fn decode(value: &str) -> Result<String, Failure> {
    let mut result = Vec::new();
    let mut input = value.bytes();
    while let Some(byte) = input.next() {
        match byte {
            b'%' => {
                let high = input
                    .next()
                    .and_then(|byte| (byte as char).to_digit(16))
                    .ok_or_else(|| Failure::refused(400))?;
                let low = input
                    .next()
                    .and_then(|byte| (byte as char).to_digit(16))
                    .ok_or_else(|| Failure::refused(400))?;
                result.push((high * 16 + low) as u8);
            }
            byte => result.push(byte),
        }
    }
    String::from_utf8(result).map_err(|_| Failure::refused(400))
}

pub(super) fn target(value: &str) -> Result<(), Failure> {
    let (host, name) = value.split_once(':').ok_or_else(|| Failure::refused(400))?;
    if !airship_engine::config::valid_id(host)
        || host == "all"
        || !airship_engine::units::valid_name(name)
    {
        return Err(Failure::refused(400));
    }
    Ok(())
}

pub(super) fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn has_unit_id(value: &str) -> bool {
    value
        .split_once(":u-")
        .is_some_and(|(_, id)| lower_hex(id, 32))
}

pub(super) fn target_only(query: &str) -> Result<String, Failure> {
    let value = query
        .strip_prefix("target=")
        .ok_or_else(|| Failure::refused(400))?;
    if value.contains(['&', '#', '?']) {
        return Err(Failure::refused(400));
    }
    let value = decode(value)?;
    target(&value)?;
    Ok(value)
}

pub(super) fn unit_id(query: &str) -> Result<String, Failure> {
    let name = target_only(query)?;
    if !has_unit_id(&name) {
        return Err(Failure::refused(400));
    }
    Ok(name)
}

pub(super) fn guarded_target(value: &str, revision: &str) -> Result<(), Failure> {
    target(value)?;
    if !has_unit_id(value)
        || revision.len() > 20
        || !revision.bytes().all(|byte| byte.is_ascii_digit())
        || revision.parse::<u64>().is_err()
    {
        return Err(Failure::refused(400));
    }
    Ok(())
}

pub(super) fn dialog_read(query: &str) -> Result<Value, Failure> {
    Ok(json!({"target":unit_id(query)?,"review":"read"}))
}

pub(super) fn dialog_reply(body: &[u8]) -> Result<Value, Failure> {
    let invalid = || Failure::refused(400);
    let mut fields = flat_object(body)?;
    let name = fields.remove("target").ok_or_else(invalid)?;
    target(&name)?;
    let kind = fields.remove("kind").ok_or_else(invalid)?;
    let fingerprint = fields.remove("fingerprint").ok_or_else(invalid)?;
    let choose = fields.remove("choose").ok_or_else(invalid)?;
    let index = choose.parse::<u8>().map_err(|_| invalid())?;
    if !fields.is_empty()
        || !has_unit_id(&name)
        || !matches!(kind.as_str(), "permission" | "question")
        || !lower_hex(&fingerprint, 40)
        || !(1..=32).contains(&index)
        || index.to_string() != choose
    {
        return Err(invalid());
    }
    Ok(
        json!({"target":name,"review":kind,"fingerprint":fingerprint,"choose":choose,"operator":true}),
    )
}

pub(super) fn account_host(query: &str) -> Result<String, Failure> {
    let host = decode(
        query
            .strip_prefix("host=")
            .ok_or_else(|| Failure::refused(400))?,
    )?;
    if !airship_engine::config::valid_id(&host) {
        return Err(Failure::refused(400));
    }
    Ok(host)
}

#[cfg(test)]
mod tests {
    use crate::mobile::http::{Routes, tests::request};
    use serde_json::json;

    #[test]
    fn composer_routes_require_independent_grants_and_managed_targets()
    -> Result<(), Box<dyn std::error::Error>> {
        let routes =
            |group| Routes::from_plan(&json!({"requested_groups":[group]})).map_err(|e| e.message);
        let read = routes("unit-commands")?;
        let write = routes("interrupt")?;
        let get = |query: &str| request("GET", &format!("/v1/unit-commands?target={query}"), "");
        let post = |body: &str| request("POST", "/v1/interrupt", body);
        let target = "box-a:u-0123456789abcdef0123456789abcdef";
        let body = json!({"target":target,"launch_id":"abcdef0123456789abcdef0123456789","conversation_revision":"0","turn_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"});
        let query = get(&target.replace(':', "%3A"));
        let interrupt = post(&body.to_string());
        assert_eq!(read.route(&interrupt).err().map(|e| e.status), Some(404));
        assert_eq!(write.route(&query).err().map(|e| e.status), Some(404));
        for (routes, request, command, args) in [
            (&read, query, "unit-commands", json!({"target":target})),
            (&write, interrupt, "interrupt", body.clone()),
        ] {
            let invocation = routes.route(&request).map_err(|_| "route")?.invocation;
            crate::cli::validate_invocation(&invocation).map_err(|e| e.message)?;
            assert_eq!(invocation.command.wire(), command);
            assert_eq!(json!(invocation.arguments), args);
            assert_eq!(json!(invocation.options), json!({"client":"app"}));
        }
        for invalid in [
            "box-a:lane",
            "%3",
            "all:u-0123456789abcdef0123456789abcdef",
            &format!("{target}&refresh=true"),
        ] {
            assert!(read.route(&get(invalid)).is_err());
        }
        for (field, value) in [
            ("target", "box-a:lane"),
            ("launch_id", ""),
            ("conversation_revision", "-1"),
            ("turn_id", "invalid"),
            ("key", "Escape"),
            ("text", "go"),
        ] {
            let mut invalid = body.clone();
            invalid[field] = json!(value);
            assert!(write.route(&post(&invalid.to_string())).is_err());
        }
        assert!(
            write
                .route(&post(&json!({"target":target}).to_string()))
                .is_err()
        );
        Ok(())
    }
}
