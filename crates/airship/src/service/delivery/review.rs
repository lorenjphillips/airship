use super::*;
use airship_engine::runtimes::{Blocked, DIALOG_REVIEW_CHARS};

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
        .strip_suffix(')')
        .and_then(|s| s.rsplit_once('('))
        .filter(|(_, key)| {
            key.len() == 1
                || matches!(
                    *key,
                    "esc" | "escape" | "enter" | "return" | "space" | "tab"
                )
        })
        .map(|(text, _)| text)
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
    ) || label.starts_with("no,andtell") && label.contains("whattododifferently")
    {
        return true;
    }
    kind == "question"
        && !label.is_empty()
        && ![
            "allow",
            "approve",
            "grant",
            "typesomething",
            "typeyouranswer",
            "chataboutthis",
        ]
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
            .nth(DIALOG_REVIEW_CHARS - 1)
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
    fn changing_only_the_command_invalidates_the_reviewed_choices() -> Result<(), &'static str> {
        use airship_engine::runtimes::{claude, codex};

        for (detect, pointer, footer) in [
            (
                claude::screen::detect as fn(&str, i64) -> Option<Blocked>,
                "❯",
                "Enter to confirm · Esc to cancel",
            ),
            (codex::screen::detect, "›", "enter continue · esc quit"),
        ] {
            let frame = format!(
                "Shell command\n  alpha {}\nDo you want to proceed?\n{pointer} 1. Yes, proceed\n  2. No, cancel\n{footer}\n",
                "example-file ".repeat(9)
            );
            let review = |invocation: &Invocation, screen: &str| {
                inspect(
                    invocation,
                    "u-1",
                    "planner",
                    detect(screen, 1).as_ref(),
                    screen,
                )
            };
            let page = review(&request("read", None), &frame).map_err(|_| "read failed")?;
            assert_eq!(page["choices"], json!([1, 2]));
            let changed = frame.replace("alpha", "bravo");
            let ambiguous = frame.replace("alpha ", "alpha\n ");
            let missing = frame.lines().skip(2).collect::<Vec<_>>().join("\n");
            for index in [1, 2] {
                let mut write = request("permission", Some(index));
                write
                    .arguments
                    .insert("fingerprint".into(), page["blocked"]["fingerprint"].clone());
                assert!(review(&write, &frame).is_ok());
                for screen in [&ambiguous, &missing] {
                    for invocation in [&request("read", None), &write] {
                        let failure = review(invocation, screen)
                            .err()
                            .ok_or("accepted incomplete request")?;
                        assert_eq!(failure.code, "dialog_unanswerable");
                    }
                }
                let failure = review(&write, &changed)
                    .err()
                    .ok_or("accepted stale choice")?;
                assert_eq!(failure.code, "dialog_changed");
                let current = &failure.details["current"];
                assert_eq!(current["screen_tail"], changed);
                write.arguments.insert(
                    "fingerprint".into(),
                    current["blocked"]["fingerprint"].clone(),
                );
                assert!(review(&write, &changed).is_ok());
            }
        }
        Ok(())
    }

    #[test]
    fn permission_approval_and_denial_require_the_reviewed_fingerprint() -> Result<(), &'static str>
    {
        use airship_engine::runtimes::{claude, codex};

        for (detect, denial) in [
            (
                claude::screen::detect as fn(&str, i64) -> Option<Blocked>,
                "No, and tell Claude what to do differently (esc)",
            ),
            (
                codex::screen::detect,
                "No, and tell Codex what to do differently (esc)",
            ),
            (codex::screen::detect, "No (esc)"),
            (
                claude::screen::detect,
                "No, and tell the agent what to do differently instead of running it",
            ),
        ] {
            let frame = format!(
                "Shell command\n  echo this step\nDo you want to proceed?\n❯ 1. Yes, proceed (y)\n  2. Yes, and don't ask again\n  3. {denial}\nEsc to cancel\n"
            );
            let prompt = detect(&frame, 1).ok_or("missing permission menu")?;
            let page = check(&request("read", None), Some(&prompt)).map_err(|_| "review failed")?;
            assert_eq!(page["choices"], json!([1, 3]), "{denial}");
            let changed = detect(&frame.replace("this step", "another step"), 2)
                .ok_or("missing changed menu")?;
            for index in [1, 3] {
                let mut write = request("permission", Some(index));
                write
                    .arguments
                    .insert("fingerprint".into(), page["blocked"]["fingerprint"].clone());
                assert!(check(&write, Some(&prompt)).is_ok());
                let failure = check(&write, Some(&changed))
                    .err()
                    .ok_or("accepted stale reply")?;
                assert_eq!(failure.code, "dialog_changed");
            }
        }
        Ok(())
    }

    #[test]
    fn question_choices_skip_free_text_without_renumbering() -> Result<(), ErrorRecord> {
        let mut current = prompt();
        current.kind = "question".into();
        current.options = vec![
            "Blue".into(),
            "Type something.".into(),
            "Chat about this".into(),
            "Green".into(),
        ];
        let page = check(&request("read", None), Some(&current))?;
        assert_eq!(page["choices"], json!([1, 4]));
        for index in [2, 3] {
            let reply = check(&request("question", Some(index)), Some(&current));
            assert_eq!(
                reply.err().map(|e| e.code),
                Some("dialog_unanswerable".into())
            );
        }
        check(&request("question", Some(4)), Some(&current))?;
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
                "Allow (always)",
                "Yes (for this session)",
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
