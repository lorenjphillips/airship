use super::*;

pub(super) fn arguments(
    mut fields: BTreeMap<String, String>,
    text: String,
    bound: bool,
) -> Result<Value, Failure> {
    let invalid = || Failure::refused(400);
    let name = fields.remove("target").ok_or_else(invalid)?;
    target(&name)?;
    let mut args = json!({"target":name,"text":text,"queue":true});
    if bound {
        let id = name.split_once(":u-").ok_or_else(invalid)?.1;
        let launch = fields.remove("launch_id").ok_or_else(invalid)?;
        let revision = fields.remove("conversation_revision").ok_or_else(invalid)?;
        let valid_id = |value: &str| {
            value.len() == 32
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        if !valid_id(id)
            || !valid_id(&launch)
            || revision.parse::<u64>().is_err()
            || !revision.bytes().all(|b| b.is_ascii_digit())
            || revision.len() > 20
            || text.trim().is_empty()
            || text.contains('\0')
        {
            return Err(invalid());
        }
        args["launch_id"] = json!(launch);
        args["conversation_revision"] = json!(revision);
    }
    if !fields.is_empty() {
        return Err(invalid());
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_send_requires_opt_in_and_both_guards() -> Result<(), Box<dyn std::error::Error>>
    {
        let routes = Routes::from_plan(&json!({"requested_groups":["conversation-send"]}))
            .map_err(|e| e.message)?;
        assert_eq!(
            routes.capabilities(),
            &BTreeSet::from(["conversation-send"])
        );
        let mut request = Request {
            method: "POST".into(),
            target: "/v1/conversation/send".into(),
            headers: BTreeMap::new(),
            body: vec![],
        };
        let body = json!({"target":"box-a:u-0123456789abcdef0123456789abcdef",
            "text":"--literal λ\n ", "launch_id":"abcdef0123456789abcdef0123456789",
            "conversation_revision":"0"});
        request.body = serde_json::to_vec(&body)?;
        let default = Routes::from_plan(&json!({})).map_err(|e| e.message)?;
        assert_eq!(default.route(&request).err().map(|e| e.status), Some(404));
        let invocation = routes.route(&request).map_err(|_| "route")?.invocation;
        assert_eq!(invocation.command, CommandId::Send);
        assert_eq!(json!(invocation.options), json!({"client":"app"}));
        let checked = crate::cli::validate_invocation(&invocation).map_err(|e| e.message)?;
        for (key, value) in body.as_object().ok_or("body")? {
            assert_eq!(checked.arguments[key], *value);
        }
        assert_eq!(checked.arguments["queue"], true);
        for (key, value) in [
            ("target", "box-a:planner"),
            ("target", "all:u-0123456789abcdef0123456789abcdef"),
            ("launch_id", ""),
            ("launch_id", "bad"),
            ("conversation_revision", "-1"),
            ("conversation_revision", "18446744073709551616"),
            ("text", "\0"),
            ("extra", "x"),
        ] {
            let mut invalid = body.clone();
            invalid[key] = json!(value);
            request.body = serde_json::to_vec(&invalid)?;
            assert!(routes.route(&request).is_err());
        }
        for key in ["launch_id", "conversation_revision"] {
            let mut invalid = body.clone();
            invalid.as_object_mut().ok_or("body")?.remove(key);
            request.body = serde_json::to_vec(&invalid)?;
            assert!(routes.route(&request).is_err());
        }
        let mut large = body.clone();
        large["text"] = json!("λ".repeat(8193));
        request.body = serde_json::to_vec(&large)?;
        assert_eq!(routes.route(&request).err().map(|e| e.status), Some(413));
        request.target = "/v1/send".into();
        request.body = serde_json::to_vec(&body)?;
        assert!(routes.route(&request).is_err());
        Ok(())
    }
}
