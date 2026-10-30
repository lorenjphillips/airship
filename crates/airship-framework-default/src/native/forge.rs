use super::*;

const METADATA: &str = "number,title,body,url,headRefName,baseRefName,labels,createdAt,isDraft,reviewDecision,statusCheckRollup";

pub(super) fn call(host: &mut impl Host, op: &str, spec: &Value, data: Value) -> Result<Value> {
    let reference = string(&data["ref"]);
    if op == "pr-fetch-refspec" {
        return if digits(&reference) {
            Ok(json!({"refspec":format!("refs/pull/{reference}/head")}))
        } else {
            Err("PR reference must be numeric".into())
        };
    }
    let mut args = match op {
        "issue-get" => vec![
            "issue".into(),
            "view".into(),
            reference.clone(),
            "--json".into(),
            "number,title,body,labels,comments".into(),
        ],
        "pr-get" => vec![
            "pr".into(),
            "view".into(),
            reference.clone(),
            "--json".into(),
            format!(
                "{METADATA}{}",
                if truth(&data["with_reviews"]) {
                    ",reviews,comments"
                } else {
                    ""
                }
            ),
        ],
        "pr-list" | "pr-merged-since" => {
            let mut args = vec![
                "pr".into(),
                "list".into(),
                "--state".into(),
                if op == "pr-list" { "open" } else { "merged" }.into(),
                "--limit".into(),
                "300".into(),
                "--json".into(),
                format!("{METADATA},mergedAt"),
            ];
            for key in ["head", "label"] {
                if truth(&data[key]) {
                    args.extend([format!("--{key}"), string(&data[key])]);
                }
            }
            if op == "pr-merged-since" {
                args.extend([
                    "--search".into(),
                    format!("merged:>={}", string(&data["since"])),
                ]);
            }
            args
        }
        "pr-create" => {
            let mut args = vec!["pr".into(), "create".into()];
            for key in ["title", "body", "head", "base"] {
                args.extend([
                    format!("--{key}"),
                    text(&data, key, if key == "base" { "main" } else { "" }).into(),
                ]);
            }
            if truth(&data["draft"]) {
                args.push("--draft".into());
            }
            for label in rows(&data["labels"]) {
                args.extend(["--label".into(), string(label)]);
            }
            args
        }
        "pr-comment" | "pr-review" => {
            let mut args = vec![
                "pr".into(),
                if op == "pr-review" {
                    "review"
                } else {
                    "comment"
                }
                .into(),
                reference,
                "--body".into(),
                string(&data["body"]),
            ];
            if op == "pr-review" {
                args.push("--comment".into());
            }
            args
        }
        _ => return Err(format!("unknown forge operation: {op}")),
    };
    let remote = spec["repo"]["remote"]
        .as_str()
        .or_else(|| data["remote"].as_str())
        .unwrap_or("");
    if !remote.is_empty() {
        args.extend(["--repo".into(), remote.into()]);
    }
    let mut output = invoke(host, spec, &args)?;
    let mut warnings = Vec::new();
    let mut repaired = std::collections::BTreeSet::new();
    while output.code != 0 && op == "pr-create" {
        let missing = rows(&data["labels"]).iter().map(string).find(|label| {
            !repaired.contains(label)
                && [
                    format!("'{label}' not found"),
                    format!("\"{label}\" not found"),
                ]
                .iter()
                .any(|message| output.stderr.contains(message))
        });
        let Some(label) = missing else { break };
        repaired.insert(label.clone());
        let mut create = vec!["label".into(), "create".into(), label.clone()];
        if !remote.is_empty() {
            create.extend(["--repo".into(), remote.into()]);
        }
        let available = invoke(host, spec, &create).is_ok_and(|p| {
            p.code == 0
                || format!("{}{}", p.stderr, p.stdout)
                    .to_lowercase()
                    .contains("already exists")
        });
        if !available {
            let warning = format!("PR opened without owner label {label}: label creation failed.");
            if let Some(index) = args
                .windows(2)
                .position(|pair| pair[0] == "--label" && pair[1] == label)
            {
                args.drain(index..index + 2);
            }
            if let Some(index) = args.iter().position(|arg| arg == "--body") {
                args[index + 1].push_str(&format!("\n\n## Label warning\n{warning}"));
            }
            warnings.push(warning);
        }
        output = invoke(host, spec, &args)?;
    }
    if output.code != 0 {
        return Err(if output.stderr.trim().is_empty() {
            "gh failed".into()
        } else {
            output.stderr.trim().into()
        });
    }
    if matches!(op, "pr-create" | "pr-comment" | "pr-review") {
        let url = output.stdout.trim();
        let number = url.match_indices("/pull/").find_map(|(index, matched)| {
            url[index + matched.len()..]
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|number| number.parse::<u64>().ok())
        });
        let mut result = json!({"url":url,"number":number});
        if !warnings.is_empty() {
            result["warnings"] = json!(warnings);
        }
        return Ok(result);
    }
    let mut result: Value = serde_json::from_str(&output.stdout).map_err(|e| e.to_string())?;
    if matches!(op, "issue-get" | "pr-get") && !result.is_object()
        || matches!(op, "pr-list" | "pr-merged-since") && !result.is_array()
    {
        return Err("invalid forge response shape".into());
    }
    if op == "issue-get" {
        let comments = rows(&result["comments"]);
        result["comments"] = json!(&comments[comments.len().saturating_sub(20)..]);
        result["body"] = json!(
            text(&result, "body", "")
                .chars()
                .take(20000)
                .collect::<String>()
        );
    }
    Ok(result)
}

fn invoke(host: &mut impl Host, spec: &Value, args: &[String]) -> Result<Output> {
    let mut argv = vec!["gh".to_owned()];
    argv.extend_from_slice(args);
    host.run(&argv, cwd(spec))
}
