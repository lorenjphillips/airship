use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn dry_roles(request: &Value) -> Value {
    let data = &request["input"];
    let reference = string(&data["ref"]);
    let mut result =
        json!({"vars":{"title":if reference.is_empty() {"<title>"} else {&reference}}});
    if matches!(data["role"].as_str(), Some("review" | "resolve")) {
        result["vars"]["branch"] = json!("<pr-branch>");
        result["vars"]["base"] = json!("main");
    }
    parent(&mut result, &data["caller"]);
    result
}
fn parent(result: &mut Value, caller: &Value) {
    if truth(&caller["unit"]) && caller["role"] == "orchestrator" {
        result["parent"] = caller["unit"].clone();
        result["tags"] = json!({"owner":caller["unit"]});
    }
}
pub(super) fn call(mode: &str, request: &Value, host: &mut impl Host) -> Result<Value> {
    let mut state = None;
    let result = match mode {
        "default.roles" => roles(request, host)?,
        "default.probe" => probe(&request["input"]),
        "default.move" => preflight(&request["input"], host),
        "default.status" => status(request, host)?,
        "default.ticks" => {
            let (result, next) = ticks(request, host)?;
            state = Some(next);
            result
        }
        _ => return Err("unsupported hook".into()),
    };
    let mut reply = json!({"api":1,"ok":true,"result":result});
    if let Some(state) = state {
        reply["state"] = state;
    }
    Ok(reply)
}
fn role_defaults(data: &Value) -> Value {
    let mut result = json!({"vars":{"title":string(&data["ref"])}});
    parent(&mut result, &data["caller"]);
    result
}

pub fn static_reply(mode: &str, request: &Value) -> Option<Value> {
    (mode == "default.roles"
        && request["hook"] == "role.resolve"
        && request["dry_run"] != true
        && request["input"]["role"] == "orchestrator")
        .then(|| json!({"api":1,"ok":true,"result":role_defaults(&request["input"])}))
}

fn roles(request: &Value, host: &mut impl Host) -> Result<Value> {
    let data = &request["input"];
    let settings = &request["settings"];
    let reference = string(&data["ref"]);
    let role = text(data, "role", "");
    let spec = json!({"cwd":data["caller"]["cwd"],"repo":data["caller"].get("repo").cloned().unwrap_or(json!({}))});
    let mut result = role_defaults(data);
    let light = text(settings, "labels.light", "airship:light");
    if role == "build" && digits(&reference) {
        let issue = forge::call(host, "issue-get", &spec, json!({"ref":reference}))?;
        result["vars"]["title"] = json!(text(&issue, "title", &reference));
        result["weight"] = json!(if labels(&issue, light) {
            "light"
        } else {
            "heavy"
        });
    } else if matches!(role, "review" | "resolve") {
        let pr = forge::call(host, "pr-get", &spec, json!({"ref":reference}))?;
        if role == "resolve" && pr["isCrossRepository"] == true {
            return Ok(json!({"refuse":{"code":"fork_pr",
                "message":format!("PR #{reference} comes from a fork, so its branch cannot be updated from here"),
                "hint":"Ask the PR author to make the change, or move it to a branch in this repository."}}));
        }
        let branch = pr["headRefName"].as_str().ok_or("headRefName")?;
        result["vars"] = json!({"title":text(&pr,"title",&reference),"branch":branch,"base":text(&pr,"baseRefName","main")});
        let fetch = forge::call(host, "pr-fetch-refspec", &spec, json!({"ref":reference}))?;
        result["cwd"] = json!({"base":"FETCH_HEAD","fetch":[fetch["refspec"]],"compare":result["vars"]["base"]});
        if role == "resolve" {
            result["cwd"]["branch"] = json!(branch);
            result["cwd"]["detach"] = json!(false);
            result["affinity"] = json!({"worktree_branch":branch});
            let body = text(&pr, "body", "").to_lowercase();
            if let Some(reference) = body.match_indices("closes").find_map(|(i, _)| {
                let tail = &body[i + 6..];
                if !tail.starts_with(char::is_whitespace) {
                    return None;
                }
                let number = tail
                    .trim_start()
                    .strip_prefix('#')?
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>();
                (!number.is_empty()).then_some(number)
            }) {
                let issue = forge::call(host, "issue-get", &spec, json!({"ref":reference}))?;
                result["weight"] = json!(if labels(&issue, light) {
                    "light"
                } else {
                    "heavy"
                });
            }
        }
    } else if role == "gate" {
        let prs = prs(&data["flags"]["prs"]);
        if prs.iter().any(|p| !digits(&string(p))) {
            return Ok(
                json!({"refuse":{"code":"bad_prs","message":"--prs needs comma-separated PR numbers"}}),
            );
        }
        if truth(&data["ref"]) {
            match gates::commit(
                host,
                &spec,
                reference.trim(),
                data["caller"]["delegated"] == true,
            ) {
                Ok(commit) => result["cwd"] = json!({"base":commit,"detach":true}),
                Err(message) => {
                    return Ok(json!({"refuse":{"code":"bad_ref","message":message}}));
                }
            }
        }
        result["needs"] =
            json!({"host_tags":settings.get("gate.host_tags").cloned().unwrap_or(json!([]))});
    }
    Ok(result)
}
pub(super) fn prs(value: &Value) -> Vec<Value> {
    if let Some(value) = value.as_str().filter(|s| !s.is_empty()) {
        value.split(',').map(|s| json!(s)).collect()
    } else {
        rows(value).to_vec()
    }
}
fn probe(data: &Value) -> Value {
    let busy = rows(&data["process_tree"]).iter().any(|process| {
        let argv = if let Some(argv) = process["argv"].as_str() {
            argv.to_owned()
        } else {
            rows(&process["argv"])
                .iter()
                .map(string)
                .collect::<Vec<_>>()
                .join(" ")
        };
        argv.match_indices("gh").any(|(i, _)| {
            let before = argv[..i].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                return false;
            }
            let mut tail = &argv[i + 2..];
            for token in ["pr", "merge"] {
                if !tail.starts_with(char::is_whitespace) {
                    return false;
                }
                let Some(next) = tail.trim_start().strip_prefix(token) else {
                    return false;
                };
                tail = next;
            }
            !tail.starts_with(|c: char| c.is_alphanumeric() || c == '_')
        })
    });
    json!({"busy":busy,"reason":if busy {"merge in progress"} else {""}})
}
fn preflight(data: &Value, host: &mut impl Host) -> Value {
    if data["side"] != "src" {
        return json!({"checks":[]});
    }
    let head = data["spec"]["branch"]
        .as_str()
        .or_else(|| data["unit"]["tags"]["branch"].as_str());
    let prs =
        forge::call(host, "pr-list", &data["spec"], json!({"head":head})).unwrap_or(Value::Null);
    let running = rows(&prs).iter().any(|pr| {
        rows(&pr["statusCheckRollup"]).iter().any(|c| {
            matches!(
                c["status"].as_str(),
                Some("IN_PROGRESS" | "QUEUED" | "PENDING")
            )
        })
    });
    json!({"checks":if running {vec![json!({"id":"framework.checks","level":"info","title":"checks continue on the forge; unaffected"})]} else {vec![]}})
}
fn status(request: &Value, host: &mut impl Host) -> Result<Value> {
    let now = request["now"].as_f64().unwrap_or(0.0);
    let settings = &request["settings"];
    let mut cache: BTreeMap<String, (Value, Value)> = BTreeMap::new();
    let mut output = json!({});
    let mut output_bytes = 0usize;
    for unit in rows(&request["input"]["units"]) {
        let dir = unit["dir"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| unit["cwd"].as_str());
        let spec = json!({"cwd":dir,"repo":unit.get("repo").cloned().unwrap_or(json!({}))});
        let key = if let Some(remote) = unit["repo"]["remote"].as_str().filter(|s| !s.is_empty()) {
            remote.to_owned()
        } else if let Some(dir) = dir {
            let common =
                git(host, &spec, &["rev-parse", "--git-common-dir"], false).unwrap_or_default();
            if common.is_empty() {
                dir.to_owned()
            } else {
                let path = Path::new(dir).join(common);
                path.canonicalize().unwrap_or(path).display().to_string()
            }
        } else {
            String::new()
        };
        let mut chips = rows(&unit["result"]["chips"]).to_vec();
        let mut data = json!({});
        let collected = (|| -> Result<()> {
            if !cache.contains_key(&key) {
                let opened = forge::call(host, "pr-list", &spec, json!({}))?;
                let merged = forge::call(
                    host,
                    "pr-merged-since",
                    &spec,
                    json!({"since":time::since(now)}),
                )?;
                cache.insert(key.clone(), (opened, merged));
            }
            let (opened, merged) = cache.get(&key).ok_or("missing status cache")?;
            if unit["role"] == "orchestrator" {
                let owner = format!(
                    "{}{}",
                    text(settings, "labels.owner_prefix", "airship:"),
                    string(&unit["name"])
                );
                let opened = rows(opened)
                    .iter()
                    .filter(|p| labels(p, &owner))
                    .collect::<Vec<_>>();
                let merged = rows(merged)
                    .iter()
                    .filter(|p| labels(p, &owner))
                    .collect::<Vec<_>>();
                let recent = merged
                    .iter()
                    .filter(|p| now - time::timestamp(&p["mergedAt"]) < 7200.0)
                    .count();
                let oldest = opened
                    .iter()
                    .min_by_key(|p| text(p, "createdAt", ""))
                    .copied();
                data = json!({"merged_24h":merged.len(),"merged_2h":recent,"open":opened.len(),"oldest_open":oldest});
                chips.push(json!({"text":format!("{recent} merged/2h"),"tone":"ok"}));
            } else {
                let branch = unit["branch"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| unit["tags"]["branch"].as_str())
                    .or_else(|| unit["result"]["data"]["branch"].as_str())
                    .unwrap_or("");
                if let Some(pr) = rows(opened)
                    .iter()
                    .find(|p| !branch.is_empty() && p["headRefName"] == branch)
                {
                    chips.push(json!({"text":format!("PR #{}",string(&pr["number"])),"tone":"info","url":text(pr,"url","")}));
                    let checks = rows(&pr["statusCheckRollup"]);
                    let failed = checks.iter().any(|c| {
                        matches!(
                            c["conclusion"].as_str(),
                            Some("FAILURE" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED")
                        )
                    });
                    let pending = checks.iter().any(|c| c["status"] != "COMPLETED");
                    chips.push(json!({"text":if failed {"✗"} else if pending || checks.is_empty() {"…"} else {"✓"},"tone":if failed {"bad"} else if pending {"muted"} else {"ok"}}));
                    if matches!(
                        pr["reviewDecision"].as_str(),
                        Some("APPROVED" | "CHANGES_REQUESTED")
                    ) {
                        chips.push(json!({"text":if pr["reviewDecision"] == "APPROVED" {"approved"} else {"changes"},"tone":if pr["reviewDecision"] == "APPROVED" {"ok"} else {"warn"}}));
                    }
                }
            }
            Ok(())
        })();
        let _ = collected;
        let row = json!({"chips":chips,"data":data});
        output_bytes += serde_json::to_vec(&row).map_err(|e| e.to_string())?.len()
            + string(&unit["name"]).len();
        if output_bytes > 1024 * 1024 {
            return Err("hook output exceeds 1 MiB".into());
        }
        output[string(&unit["name"])] = row;
    }
    Ok(json!({"units":output,"host":{"chips":[],"data":{}}}))
}
fn awake_since(request: &Value, since: f64, now: f64) -> f64 {
    let asleep: f64 = rows(&request["sleeps"])
        .iter()
        .filter_map(|interval| Some((interval[0].as_f64()?, interval[1].as_f64()?)))
        .map(|(from, to)| (to.min(now) - from.max(since)).max(0.0))
        .sum();
    now - since - asleep
}
fn ticks(request: &Value, host: &mut impl Host) -> Result<(Value, Value)> {
    let data = &request["input"];
    let settings = &request["settings"];
    let mut state = request.get("state").cloned().unwrap_or(json!({}));
    if !state.is_object() {
        return Err("hook state must be a JSON object".into());
    }
    let now = request["now"].as_f64().unwrap_or(0.0);
    let id = text(request, "id", "");
    let all = rows(&data["all"]["hosts"])
        .iter()
        .flat_map(|h| rows(&h["units"]))
        .collect::<Vec<_>>();
    let number = |key: &str, default: f64| settings[key].as_f64().unwrap_or(default);
    let mut actions = vec![];
    let mut action_bytes = 0usize;
    for unit in rows(&data["units"]) {
        if unit["role"] != "orchestrator"
            || truth(&unit["move"])
            || truth(&unit["refresh"]["phase"])
            || unit["auto"] == false
        {
            continue;
        }
        let name = string(&unit["name"]);
        let owner = text(unit, "unit_id", &name);
        let owned = all
            .iter()
            .copied()
            .filter(|u| !owner.is_empty() && u["parent"] == owner && u["role"] == "lane")
            .collect::<Vec<_>>();
        let key = if id == "gate-due" { owner } else { &name };
        let mut previous = state.get(key).cloned().unwrap_or(json!({}));
        if !previous.is_object() {
            return Err("unit hook state must be a JSON object".into());
        }
        let mut gate_fetch = None;
        if id == "gate-due"
            && !owner.is_empty()
            && unit["unit_id"] == owner
            && unit["common_identity"].is_array()
        {
            if previous["main_gate_repository"] == unit["common_identity"] {
                gate_fetch = previous["main_gate_fetch_started"].as_u64();
            }
            if let Some(started) = data["main_gates"][owner].as_u64()
                && started as f64 <= now
                && started > gate_fetch.unwrap_or(0)
            {
                gate_fetch = Some(started);
                previous["main_gate_fetch_started"] = json!(started);
                previous["main_gate_repository"] = unit["common_identity"].clone();
                state[key] = previous.clone();
            }
        }
        let mut update = previous.clone();
        let mut message = String::new();
        let mut completions = vec![];
        if id == "lane-done" {
            let mut seen = BTreeSet::new();
            let mut lines = vec![];
            for lane in &owned {
                let token = (string(&lane["unit_id"]), string(&lane["launch_id"]));
                let result = &lane["result"];
                if truth(result)
                    && !token.0.is_empty()
                    && !token.1.is_empty()
                    && seen.insert(token.clone())
                {
                    let mut line = format!(
                        "{} {}: {}",
                        string(&lane["name"]),
                        text(result, "status", "done"),
                        text(result, "summary", "")
                    );
                    let blocked = rows(&result["blocked"])
                        .iter()
                        .map(|b| {
                            format!(
                                "{} — recommend {}",
                                string(&b["question"]),
                                string(&b["recommend"])
                            )
                        })
                        .collect::<Vec<_>>();
                    if !blocked.is_empty() {
                        line.push_str(&format!("; {}", blocked.join("; ")));
                    }
                    lines.push(line);
                    completions.push(token);
                    if completions.len() == COMPLETION_BATCH {
                        break;
                    }
                }
            }
            message = lines.join("\n");
        } else {
            let sent = previous["sent"]
                .as_f64()
                .unwrap_or(0.0)
                .max(data["last_sent"][&name].as_f64().unwrap_or(0.0));
            if now - sent < number("tick.nudge_gap_minutes", 60.0) * 60.0 {
                continue;
            }
            let due = if id == "idle" {
                let running = owned.iter().any(|u| {
                    !matches!(u["activity"].as_str(), Some("done" | "failed" | "stopped"))
                });
                let minutes = if running {
                    number("tick.idle_minutes_with_lanes", 20.0)
                } else {
                    number("tick.idle_minutes", 45.0)
                };
                unit["activity"] == "idle"
                    && awake_since(request, unit["since"].as_f64().unwrap_or(now), now)
                        >= minutes * 60.0
            } else {
                let spec = json!({"cwd":unit["dir"].as_str().or_else(||unit["cwd"].as_str()),"repo":unit.get("repo").cloned().unwrap_or(json!({}))});
                let prefix = text(settings, "labels.owner_prefix", "airship:");
                if id == "gate-due" {
                    let cutoff = gate_fetch
                        .map(|started| started as f64)
                        .or_else(|| unit["started"].as_f64())
                        .unwrap_or(now);
                    let Some(count) = gates::uncovered(
                        host,
                        &spec,
                        prefix,
                        [owner, &name],
                        now,
                        cutoff,
                        gate_fetch.is_some(),
                    ) else {
                        continue;
                    };
                    count as f64 >= number("gate.every_merges", 6.0)
                        || count > 0 && now - cutoff >= number("gate.every_hours", 2.0) * 3600.0
                } else if id == "stall" {
                    let label = format!("{prefix}{name}");
                    let Ok(merged) = forge::call(
                        host,
                        "pr-merged-since",
                        &spec,
                        json!({"label":label,"since":time::since(now)}),
                    ) else {
                        continue;
                    };
                    let Ok(opened) = forge::call(host, "pr-list", &spec, json!({"label":label}))
                    else {
                        continue;
                    };
                    let last = rows(&merged)
                        .iter()
                        .map(|p| time::timestamp(&p["mergedAt"]))
                        .reduce(f64::max)
                        .unwrap_or(unit["started"].as_f64().unwrap_or(now));
                    truth(&opened)
                        && awake_since(request, last, now)
                            >= number("tick.stall_hours", 2.0) * 3600.0
                } else {
                    false
                }
            };
            if due {
                message = match id {
                    "idle" => include_str!("../../data/default/prompts/tick-idle.md"),
                    "stall" => include_str!("../../data/default/prompts/tick-stall.md"),
                    "gate-due" => include_str!("../../data/default/prompts/tick-gate-due.md"),
                    _ => "",
                }
                .trim()
                .to_owned();
                let path = host
                    .framework_dir()
                    .join("prompts")
                    .join(format!("tick-{id}.md"));
                match read_template(&path) {
                    Ok(template) => message = template.trim().to_owned(),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.to_string()),
                }
                update["sent"] = request["now"].clone();
            }
        }
        if !message.is_empty() && !message.to_lowercase().contains("[answer") {
            let mut action = json!({"unit":name,"kind":"send","text":message});
            if !completions.is_empty() {
                action["unit_id"] = json!(owner);
                action["completions"] = json!(completions);
            }
            action_bytes += serde_json::to_vec(&action)
                .map_err(|e| e.to_string())?
                .len();
            if action_bytes > 1024 * 1024 {
                return Err("hook output exceeds 1 MiB".into());
            }
            actions.push(action);
            if update != previous {
                state[key] = update;
            }
        }
    }
    if id == "gate-due" {
        gates::bound(&mut state);
    }
    Ok((json!({"actions":actions}), state))
}

fn read_template(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    #[cfg(target_os = "macos")]
    let nonblocking = 0x4;
    #[cfg(not(target_os = "macos"))]
    let nonblocking = 0x800;
    if !std::fs::metadata(path)?.is_file() {
        return Err(std::io::Error::other(
            "hook template must be a regular file",
        ));
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nonblocking)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other(
            "hook template must be a regular file",
        ));
    }
    let mut template = String::new();
    file.take(1024 * 1024 + 1).read_to_string(&mut template)?;
    if template.len() > 1024 * 1024 {
        return Err(std::io::Error::other("hook template exceeds 1 MiB"));
    }
    Ok(template)
}
