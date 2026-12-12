use super::*;
use airship_engine::runtimes::Blocked;

pub(super) fn target(invocation: &Invocation, host: &str, id: &str) -> Result<(), ErrorRecord> {
    if text(invocation, "target").split_once(':') != Some((host, id)) {
        return Err(error("not_managed", "review requires the managed unit ID"));
    }
    Ok(())
}

fn allowed(kind: &str, label: &str) -> bool {
    let label: String = label.chars().filter(|c| !c.is_whitespace()).collect();
    let label = label.to_lowercase();
    let label = label
        .strip_suffix("(y)")
        .or_else(|| label.strip_suffix("(n)"))
        .unwrap_or(&label);
    if matches!(
        label,
        "yes"
            | "yes,proceed"
            | "yes,justthisonce"
            | "allowonce"
            | "allow"
            | "no"
            | "no,cancel"
            | "deny"
            | "cancel"
    ) || label.starts_with("no,andtell") && label.ends_with("whattododifferently")
    {
        return true;
    }
    kind == "question"
        && !label.is_empty()
        && !["allow", "approve", "grant"]
            .iter()
            .any(|prefix| label.starts_with(prefix))
        && ![
            "always",
            "askagain",
            "askmeagain",
            "neverask",
            "forall",
            "acceptall",
            "allowall",
            "approveall",
            "grantall",
            "thissession",
            "bypass",
            "yes,",
            "remember",
            "permanently",
        ]
        .iter()
        .any(|part| label.contains(part))
}

pub(super) fn inspect(
    invocation: &Invocation,
    id: &str,
    name: &str,
    blocked: Option<&Blocked>,
    frame: &str,
) -> Result<Value, ErrorRecord> {
    let tail = || {
        let start = frame
            .char_indices()
            .rev()
            .nth(3999)
            .map_or(0, |(index, _)| index);
        &frame[start..]
    };
    let review = text(invocation, "review");
    if review.is_empty() {
        return Ok(json!({"unit":name,"blocked":blocked,"screen_tail":tail()}));
    }
    let choice = number(invocation, "choose");
    if (review == "read") != choice.is_none() {
        return Err(error(
            "bad_args",
            "review kind must match the dialog operation",
        ));
    }
    let unsupported = || error("dialog_unanswerable", "review this dialog on the computer");
    let mut choices = Vec::new();
    if let Some(prompt) = blocked {
        if !matches!(prompt.kind.as_str(), "permission" | "question")
            || prompt.source != "screen"
            || prompt.fingerprint.is_empty()
            || prompt.options.len() > 32
        {
            return Err(unsupported());
        }
        for (index, label) in prompt.options.iter().enumerate() {
            if allowed(&prompt.kind, label) {
                choices.push(index as u64 + 1);
            }
        }
        if choices.is_empty() {
            return Err(unsupported());
        }
    }
    let current = || {
        json!({
            "unit":name, "unit_id":id, "blocked":blocked, "choices":choices,
            "screen_tail":blocked.map(|_| tail())
        })
    };
    let Some(choice) = choice else {
        return Ok(current());
    };
    let mut failure = match blocked {
        None => error("dialog_closed", "dialog closed"),
        Some(prompt)
            if prompt.kind != review
                || prompt.fingerprint != text(invocation, "fingerprint")
                || choice == 0
                || choice > prompt.options.len() as u64 =>
        {
            error("dialog_changed", "review the current dialog")
        }
        Some(_) if !choices.contains(&choice) => unsupported(),
        Some(_) => return Ok(Value::Null),
    };
    failure.details = json!({"current":current()});
    Err(failure)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(kind: &str, choice: Option<u64>) -> Invocation {
        let mut args = serde_json::Map::new();
        args.insert("target".into(), json!("box-a:u-1"));
        args.insert("review".into(), json!(kind));
        if let Some(choice) = choice {
            args.insert("choose".into(), json!(choice.to_string()));
            args.insert("fingerprint".into(), json!("current"));
        }
        Invocation {
            command: CommandId::Dialog,
            arguments: args,
            options: Default::default(),
        }
    }

    fn prompt() -> Blocked {
        Blocked {
            source: "screen".into(),
            kind: "permission".into(),
            text: "Run this step?".into(),
            options: vec![
                "Yes, proceed".into(),
                "Yes, and do not ask again".into(),
                "No, cancel".into(),
            ],
            fingerprint: "current".into(),
            since: 0,
        }
    }

    fn check(invocation: &Invocation, prompt: Option<&Blocked>) -> Result<Value, ErrorRecord> {
        inspect(invocation, "u-1", "planner", prompt, &"λ".repeat(4100))
    }

    #[test]
    fn exact_identity_and_live_single_choices() -> Result<(), ErrorRecord> {
        let read = request("read", None);
        target(&read, "box-a", "u-1")?;
        assert!(target(&read, "box-b", "u-1").is_err());
        assert!(target(&read, "box-a", "u-2").is_err());
        let mut current = prompt();
        let page = check(&read, Some(&current))?;
        assert_eq!(page["screen_tail"], "λ".repeat(4000));
        assert_eq!(page["blocked"], json!(current));
        assert_eq!(page["choices"], json!([1, 3]));
        for index in [1, 3] {
            check(&request("permission", Some(index)), Some(&current))?;
        }
        current.kind = "question".into();
        current.options = vec!["Blue".into(), "Green".into()];
        check(&request("question", Some(2)), Some(&current))?;
        assert_eq!(check(&read, None)?["screen_tail"], Value::Null);
        Ok(())
    }

    #[test]
    fn stale_or_closed_choices_return_current_evidence() -> Result<(), &'static str> {
        let write = request("permission", Some(3));
        let mut changed = prompt();
        changed.fingerprint = "next".into();
        let mut kind = prompt();
        kind.kind = "question".into();
        let mut shorter = prompt();
        shorter.options.pop();
        for current in [Some(changed), Some(kind), Some(shorter), None] {
            let failure = check(&write, current.as_ref())
                .err()
                .ok_or("accepted stale choice")?;
            assert_eq!(
                failure.code,
                if current.is_some() {
                    "dialog_changed"
                } else {
                    "dialog_closed"
                }
            );
            assert_eq!(failure.details["current"]["blocked"], json!(current));
        }
        Ok(())
    }

    #[test]
    fn unsupported_prompts_and_blanket_grants_never_reach_admission() {
        let mut current = prompt();
        for kind in ["login", "trust", "picker", "bypass_confirm", "unknown"] {
            current.kind = kind.into();
            for request in [request("read", None), request("permission", Some(1))] {
                assert!(check(&request, Some(&current)).is_err());
            }
        }
        for kind in ["permission", "question"] {
            current.kind = kind.into();
            let write = request(kind, Some(2));
            for label in [
                "Always allow",
                "Approve everything",
                "Accept all",
                "Allow for this project",
                "Don't ask me again",
                "Yes, and do not ask again",
                "Allow all",
                "Allow for this session",
            ] {
                current.options[1] = label.into();
                assert!(check(&write, Some(&current)).is_err());
            }
            current.options[1] = "Yes".into();
            current.source = "hook".into();
            assert!(check(&write, Some(&current)).is_err());
            current.source = "screen".into();
        }
    }
}
