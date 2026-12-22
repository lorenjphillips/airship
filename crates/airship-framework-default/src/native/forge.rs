use super::*;

const METADATA: &str = "number,title,body,url,headRefName,baseRefName,isCrossRepository,labels,createdAt,isDraft,reviewDecision,statusCheckRollup,state,mergeable,headRefOid,updatedAt,closedAt";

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
        "pr-list" | "pr-merged-since" | "pr-merge-times" => {
            let mut args = vec![
                "pr".into(),
                "list".into(),
                "--state".into(),
                if op == "pr-list" {
                    text(&data, "state", "open")
                } else {
                    "merged"
                }
                .into(),
                "--limit".into(),
                "300".into(),
                "--json".into(),
                if op == "pr-merge-times" {
                    "number,mergedAt".into()
                } else {
                    format!("{METADATA},mergedAt")
                },
            ];
            for key in ["head", "label"] {
                if truth(&data[key]) {
                    args.extend([format!("--{key}"), string(&data[key])]);
                }
            }
            if op != "pr-list" {
                args.extend([
                    "--search".into(),
                    format!("merged:>={}", string(&data["since"])),
                ]);
            }
            args
        }
        "label-create" => vec!["label".into(), "create".into(), string(&data["label"])],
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
    let output = invoke(host, spec, &args)?;
    if op == "label-create"
        && (output.code == 0
            || format!("{}{}", output.stdout, output.stderr)
                .to_lowercase()
                .contains("already exists"))
    {
        return Ok(json!({"label":data["label"]}));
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
        return Ok(json!({"url":url,"number":number}));
    }
    let mut result: Value = serde_json::from_str(&output.stdout).map_err(|e| e.to_string())?;
    if matches!(op, "issue-get" | "pr-get") && !result.is_object()
        || matches!(op, "pr-list" | "pr-merged-since" | "pr-merge-times") && !result.is_array()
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
