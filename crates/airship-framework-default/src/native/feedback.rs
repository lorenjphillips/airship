use super::*;
use std::collections::{BTreeMap, BTreeSet};

const COMMENT_WAKES: u64 = 10;
const READS: usize = 8;
const TRACKED: usize = 256;

pub fn feedback_check(check: &Value) -> bool {
    check["id"] == "pr-feedback" && check["exec"]["builtin"] == "default.ticks"
}

fn checks(pr: &Value) -> &'static str {
    let checks = rows(&pr["statusCheckRollup"]);
    let failed = |check: &Value| {
        matches!(
            check["conclusion"].as_str(),
            Some("FAILURE" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE")
        ) || matches!(check["state"].as_str(), Some("FAILURE" | "ERROR"))
    };
    let pending = |check: &Value| check["status"] != "COMPLETED" && check["state"] != "SUCCESS";
    if checks.iter().any(failed) {
        "failed"
    } else if checks.is_empty() {
        "none"
    } else if checks.iter().any(pending) {
        "pending"
    } else {
        "passed"
    }
}

pub(super) fn known(unit: &Value) -> Value {
    let data = &unit["framework"]["data"];
    if data["unit_id"] == unit["unit_id"] {
        data["pr"].clone()
    } else {
        Value::Null
    }
}

pub(super) fn track(
    host: &mut impl Host,
    spec: &Value,
    unit: &Value,
    branch: &str,
    (opened, merged): (&Value, &Value),
    now: f64,
    reads: &mut usize,
) -> Result<Value> {
    let prior = known(unit);
    let started = unit["started"].as_f64().unwrap_or(0.0);
    let own = |pr: &&Value| {
        !branch.is_empty() && pr["headRefName"] == branch && pr["isCrossRepository"] != true
    };
    let recent = |pr: &&Value| own(pr) && time::timestamp(&pr["mergedAt"]) >= started;
    let listed = rows(opened).iter().find(own);
    let pr = match listed.or_else(|| rows(merged).iter().find(recent)) {
        Some(pr) => pr.clone(),
        None if prior["state"] == "OPEN" && *reads > 0 => {
            *reads -= 1;
            forge::call(host, "pr-get", spec, json!({"ref":prior["number"]}))?
        }
        None => return Ok(prior),
    };
    let checks = checks(&pr);
    let unchecked = match (checks, &prior["unchecked_since"]) {
        ("none", since) if prior["head"] == pr["headRefOid"] && !since.is_null() => since.clone(),
        ("none", _) if prior.is_null() => json!(time::timestamp(&pr["createdAt"])),
        ("none", _) => json!(now),
        _ => Value::Null,
    };
    let closed = time::timestamp(&pr["closedAt"]);
    Ok(json!({
        "number":pr["number"],"url":pr["url"],"state":text(&pr,"state","OPEN"),
        "head":text(&pr,"headRefOid",""),"draft":pr["isDraft"] == true,
        "checks":checks,"unchecked_since":unchecked,"review_state":text(&pr,"reviewDecision",""),
        "mergeable":text(&pr,"mergeable","UNKNOWN"),"updated":time::timestamp(&pr["updatedAt"]),
        "closed":if closed > 0.0 {json!(closed)} else {Value::Null}
    }))
}

pub(super) fn chips(pr: &Value, chips: &mut Vec<Value>) {
    if pr["state"] != "OPEN" {
        return;
    }
    chips.push(json!({"text":format!("PR #{}",string(&pr["number"])),"tone":"info","url":text(pr,"url","")}));
    let (mark, tone) = match pr["checks"].as_str() {
        Some("failed") => ("✗", "bad"),
        Some("passed") => ("✓", "ok"),
        _ => ("…", "muted"),
    };
    chips.push(json!({"text":mark,"tone":tone}));
    match pr["review_state"].as_str() {
        Some("APPROVED") => chips.push(json!({"text":"approved","tone":"ok"})),
        Some("CHANGES_REQUESTED") => chips.push(json!({"text":"changes","tone":"warn"})),
        _ => {}
    }
}

fn finding(seen: &Value, pr: &Value) -> Option<&'static str> {
    if pr["checks"] == "failed" && seen["ci"] != pr["head"] {
        Some("ci")
    } else if pr["review_state"] == "CHANGES_REQUESTED" && seen["findings"] != true {
        Some("findings")
    } else {
        None
    }
}

fn discussed(host: &mut impl Host, lane: &Value, since: f64, until: f64) -> Result<bool> {
    let spec = json!({"cwd":lane["dir"]});
    let number = &lane["framework"]["data"]["pr"]["number"];
    let request = json!({"ref":number,"with_reviews":true});
    let pr = forge::call(host, "pr-get", &spec, request)?;
    let comments = rows(&pr["comments"]).iter().map(|c| &c["createdAt"]);
    let reviews = rows(&pr["reviews"]).iter().map(|r| &r["submittedAt"]);
    Ok(comments
        .chain(reviews)
        .map(time::timestamp)
        .any(|at| at > since && at <= until))
}

fn message(kind: &str, lane: &Value, own: bool) -> String {
    let pr = &lane["framework"]["data"]["pr"];
    let (number, name, url) = (&pr["number"], string(&lane["name"]), string(&pr["url"]));
    let found = match kind {
        "ci" => "CI failed on",
        "findings" => "Changes were requested on",
        _ => "There are new comments on",
    };
    let next = if own {
        "Read them, fix what applies and push.".to_owned()
    } else {
        format!("Read them, then run airship lane resolve {number} if it needs work.")
    };
    format!("{found} PR #{number} from {name}: {url}. {next}")
}

fn wake<'a>(
    host: &mut impl Host,
    mine: &BTreeMap<&'a str, &Value>,
    state: &mut serde_json::Map<String, Value>,
    reads: &mut usize,
) -> Option<(&'static str, &'a str, Value)> {
    for (url, lane) in mine {
        let pr = &lane["framework"]["data"]["pr"];
        let seen = state.entry(*url).or_insert_with(
            || json!({"ci":null,"findings":false,"updated":pr["updated"],"comments":0}),
        );
        if pr["review_state"] != "CHANGES_REQUESTED" {
            seen["findings"] = json!(false);
        }
        if let Some(kind) = finding(seen, pr) {
            let mut told = seen.clone();
            if kind == "ci" {
                told["ci"] = pr["head"].clone();
            } else {
                told["findings"] = json!(true);
                told["updated"] = pr["updated"].clone();
            }
            told["comments"] = json!(0);
            return Some((kind, url, told));
        }
    }
    for (url, lane) in mine {
        let seen = &mut state[*url];
        let updated = &lane["framework"]["data"]["pr"]["updated"];
        let since = seen["updated"].as_f64().unwrap_or(0.0);
        let until = updated.as_f64().unwrap_or(0.0);
        let wakes = seen["comments"].as_u64().unwrap_or(0);
        if until <= since || *reads == 0 {
            continue;
        }
        if wakes < COMMENT_WAKES {
            *reads -= 1;
            let Ok(discussed) = discussed(host, lane, since, until) else {
                continue;
            };
            if discussed {
                let mut told = seen.clone();
                told["updated"] = updated.clone();
                told["comments"] = json!(wakes + 1);
                return Some(("comments", url, told));
            }
        }
        seen["updated"] = updated.clone();
    }
    None
}

pub(super) fn tick(request: &Value, host: &mut impl Host) -> Result<(Value, Value)> {
    let data = &request["input"];
    let mut state = request["state"].as_object().cloned().unwrap_or_default();
    let lanes = rows(&data["all"]["hosts"])
        .iter()
        .flat_map(|host| rows(&host["units"]))
        .filter(|unit| unit["role"] == "lane" && unit["framework"]["data"]["pr"]["state"] == "OPEN")
        .filter_map(|lane| Some((lane["framework"]["data"]["pr"]["url"].as_str()?, lane)))
        .collect::<Vec<_>>();
    let urls = lanes.iter().map(|(url, _)| *url).collect::<BTreeSet<_>>();
    let tracked = urls.into_iter().take(TRACKED).collect::<BTreeSet<_>>();
    state.retain(|url, _| tracked.contains(url.as_str()));
    let ended = ["stopped", "done", "failed"].map(Value::from);
    let running = lanes
        .iter()
        .filter(|(_, l)| !ended.contains(&l["activity"]));
    let worked = running.map(|(url, _)| *url).collect::<BTreeSet<_>>();
    let mut reads = READS;
    let mut actions = vec![];
    for unit in rows(&data["units"]) {
        let own = unit["role"] == "lane";
        let assigned = |(url, lane): &&(&str, &Value)| {
            let idle = !worked.contains(url) && lane["parent"] == unit["unit_id"];
            tracked.contains(url) && (own && lane["unit_id"] == unit["unit_id"] || !own && idle)
        };
        let mine = lanes.iter().filter(assigned).copied();
        let mine = mine.collect::<BTreeMap<_, _>>();
        if let Some((kind, url, seen)) = wake(host, &mine, &mut state, &mut reads) {
            let lane = mine[url];
            let head = &lane["framework"]["data"]["pr"]["head"];
            actions.push(
                json!({"unit":unit["name"],"kind":"send","text":message(kind, lane, own),
                "nudge":{"url":url,"head":head,"kind":kind},"seen":seen}),
            );
        }
    }
    Ok((json!({"actions":actions}), Value::Object(state)))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Forge {
        pr: Value,
        reads: usize,
    }

    impl Host for Forge {
        fn run(&mut self, argv: &[String], _: Option<&Path>) -> Result<Output> {
            let open = self.pr["state"] == "OPEN";
            let stdout = match argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["git", ..] => ".git".into(),
                ["gh", "pr", "view", "7", ..] => {
                    self.reads += 1;
                    self.pr.to_string()
                }
                ["gh", "pr", "list", "--state", "open", ..] if open => format!("[{}]", self.pr),
                ["gh", "pr", "list", ..] => "[]".into(),
                _ => return Err("unexpected fixture command".into()),
            };
            Ok(Output {
                code: 0,
                stdout,
                stderr: String::new(),
            })
        }
        fn airship_bin(&self) -> &Path {
            Path::new("/fixture/airship")
        }
        fn framework_dir(&self) -> &Path {
            Path::new("/fixture/default")
        }
        fn warning(&mut self, _: &str) {}
    }

    struct Loop {
        forge: Forge,
        lane: Value,
        state: Value,
        now: u64,
        refused: bool,
    }

    impl Loop {
        fn new() -> Self {
            Self {
                forge: Forge {
                    pr: json!({"number":7,"url":"https://forge.example/pull/7","state":"OPEN","headRefName":"topic",
                        "headRefOid":"one","createdAt":900,"updatedAt":1000,"mergeable":"MERGEABLE",
                        "statusCheckRollup":[{"status":"COMPLETED","conclusion":"SUCCESS"}],"comments":[],"reviews":[]}),
                    reads: 0,
                },
                lane: json!({"name":"build-7","unit_id":"u-lane","parent":"u-owner","role":"lane",
                    "activity":"stopped","branch":"topic","dir":"/fixture/lane","started":800}),
                state: json!({}),
                now: 1000,
                refused: false,
            }
        }

        fn collect(&mut self) -> Result<Value> {
            self.now += 600;
            let request =
                json!({"hook":"status.collect","now":self.now,"input":{"units":[self.lane]}});
            let reply = hook("default.status", &request, &mut self.forge)?;
            assert_eq!(reply["ok"], true, "{reply}");
            self.lane["framework"] = reply["result"]["units"]["build-7"].clone();
            Ok(self.lane["framework"]["data"]["pr"].clone())
        }

        fn tick(&mut self) -> Result<Vec<Value>> {
            self.collect()?;
            let request = json!({"hook":"tick.check","id":"pr-feedback","now":self.now,"state":self.state,
                "input":{"units":[{"name":"planner","unit_id":"u-owner","role":"orchestrator"}],
                    "all":{"hosts":[{"units":[self.lane]}]}}});
            let mut reply = hook("default.ticks", &request, &mut self.forge)?;
            assert_eq!(reply["ok"], true, "{reply}");
            self.state = reply["state"].take();
            let actions = rows(&reply["result"]["actions"]).to_vec();
            for action in actions.iter().filter(|_| !self.refused) {
                self.state[text(&action["nudge"], "url", "")] = action["seen"].clone();
            }
            Ok(actions)
        }

        fn comment(&mut self) {
            let at = json!(self.now + 1);
            self.forge.pr["updatedAt"] = at.clone();
            self.forge.pr["comments"] = json!([{"createdAt":at}]);
        }
    }

    #[test]
    fn comment_only_wakes_stop_after_ten_until_a_real_finding() -> Result<()> {
        let mut feedback = Loop::new();
        assert!(feedback.tick()?.is_empty());
        for _ in 0..COMMENT_WAKES {
            feedback.comment();
            assert_eq!(feedback.tick()?[0]["nudge"]["kind"], "comments");
            assert!(feedback.tick()?.is_empty());
        }
        feedback.comment();
        assert!(feedback.tick()?.is_empty());
        feedback.forge.pr["statusCheckRollup"][0]["conclusion"] = json!("FAILURE");
        let failed = feedback.tick()?;
        assert_eq!(
            failed[0]["nudge"],
            json!({"url":"https://forge.example/pull/7","head":"one","kind":"ci"})
        );
        assert!(feedback.tick()?.is_empty());
        feedback.comment();
        assert_eq!(feedback.tick()?[0]["nudge"]["kind"], "comments");
        Ok(())
    }

    #[test]
    fn a_finding_is_raised_again_until_its_message_is_queued() -> Result<()> {
        let mut feedback = Loop::new();
        feedback.tick()?;
        for kind in ["comments", "findings", "ci"] {
            match kind {
                "comments" => feedback.comment(),
                "findings" => feedback.forge.pr["reviewDecision"] = json!("CHANGES_REQUESTED"),
                _ => feedback.forge.pr["statusCheckRollup"][0]["conclusion"] = json!("FAILURE"),
            }
            for refused in [true, true, false] {
                feedback.refused = refused;
                assert_eq!(feedback.tick()?[0]["nudge"]["kind"], kind);
            }
            assert!(feedback.tick()?.is_empty());
        }
        Ok(())
    }

    #[test]
    fn edits_without_discussion_and_lanes_at_work_wake_nobody() -> Result<()> {
        let mut feedback = Loop::new();
        feedback.tick()?;
        feedback.forge.pr["updatedAt"] = json!(feedback.now + 1);
        assert!(feedback.tick()?.is_empty());
        assert_eq!(feedback.forge.reads, 1);
        feedback.tick()?;
        assert_eq!(feedback.forge.reads, 1);
        feedback.lane["activity"] = json!("working");
        feedback.forge.pr["reviewDecision"] = json!("CHANGES_REQUESTED");
        assert!(feedback.tick()?.is_empty());
        feedback.lane["activity"] = json!("stopped");
        assert_eq!(feedback.tick()?[0]["nudge"]["kind"], "findings");
        feedback.forge.pr["headRefOid"] = json!("two");
        assert!(feedback.tick()?.is_empty());
        Ok(())
    }

    #[test]
    fn a_pr_that_leaves_the_open_list_is_read_once_and_remembered() -> Result<()> {
        let mut feedback = Loop::new();
        feedback.forge.pr["statusCheckRollup"] = json!([]);
        assert_eq!(feedback.collect()?["unchecked_since"], 900.0);
        feedback.forge.pr["headRefOid"] = json!("two");
        let pushed = feedback.collect()?;
        assert_eq!(pushed["unchecked_since"], json!(feedback.now as f64));
        assert_eq!(
            feedback.collect()?["unchecked_since"],
            pushed["unchecked_since"]
        );
        feedback.forge.pr["state"] = json!("CLOSED");
        feedback.forge.pr["closedAt"] = json!(5000);
        for _ in 0..3 {
            let pr = feedback.collect()?;
            assert_eq!(
                (&pr["state"], &pr["closed"]),
                (&json!("CLOSED"), &json!(5000.0))
            );
        }
        assert_eq!(feedback.forge.reads, 1);
        assert!(feedback.tick()?.is_empty());
        assert_eq!(feedback.state, json!({}));
        feedback.lane["unit_id"] = json!("u-new-lane-with-this-name");
        assert_eq!(feedback.collect()?, Value::Null);
        Ok(())
    }
}
