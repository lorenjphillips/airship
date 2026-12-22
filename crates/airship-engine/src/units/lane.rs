use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const CHECKS_DUE: u64 = 15 * 60;
const IDLE_SETTLES: u64 = 7 * 86400;

#[derive(Clone, Copy, Debug)]
pub struct Facts {
    pub asked: bool,
    pub saved: bool,
    pub now: u64,
    pub elapsed: fn(u64, u64) -> u64,
}

fn seconds(value: &Value) -> Option<u64> {
    value.as_f64().map(|at| at as u64).filter(|at| *at > 0)
}

fn pr(unit: &Value) -> &Value {
    let data = &unit["framework"]["data"];
    if data["unit_id"] == unit["unit_id"] {
        &data["pr"]
    } else {
        &Value::Null
    }
}

fn terminated(unit: &Value) -> bool {
    ["stopped", "done", "failed"]
        .map(Value::from)
        .contains(&unit["activity"])
}

fn idle(unit: &Value) -> bool {
    terminated(unit) || matches!(unit["activity"].as_str(), Some("idle" | "shell"))
}

fn needs_input(unit: &Value, facts: &Facts) -> bool {
    let waiting = matches!(unit["activity"].as_str(), Some("needs_you" | "asked"));
    facts.asked || !terminated(unit) && (waiting || !unit["blocked"].is_null())
}

fn no_checks(pr: &Value, now: u64) -> bool {
    pr["state"] == "OPEN"
        && pr["checks"] == "none"
        && seconds(&pr["unchecked_since"])
            .is_some_and(|since| now.saturating_sub(since) >= CHECKS_DUE)
}

pub fn status(unit: &Value, facts: &Facts) -> &'static str {
    if needs_input(unit, facts) {
        return "needs_input";
    }
    let pr = pr(unit);
    if pr["state"] == "OPEN" {
        if pr["checks"] == "failed" {
            return "ci_failed";
        }
        if pr["review"] == "CHANGES_REQUESTED" {
            return "changes_requested";
        }
        if pr["mergeable"] == "CONFLICTING" {
            return "merge_conflict";
        }
        if pr["mergeable"] == "MERGEABLE"
            && pr["draft"] != true
            && pr["review"] != "REVIEW_REQUIRED"
            && (pr["checks"] == "passed" || no_checks(pr, facts.now))
        {
            return "mergeable";
        }
    }
    if idle(unit) { "idle" } else { "working" }
}

pub fn settling(unit: &Value, facts: &Facts) -> Option<(&'static str, u64)> {
    let queued = unit["queue"]["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|message| message["status"] != "delivered");
    if needs_input(unit, facts) || !idle(unit) || queued {
        return None;
    }
    let pr = pr(unit);
    let since = seconds(&unit["finished"]).or_else(|| seconds(&unit["since"]));
    let ended = |reason| Some((reason, seconds(&pr["closed"])?.max(since.unwrap_or(0))));
    match pr["state"].as_str() {
        Some("MERGED") => ended("merged"),
        Some("CLOSED") => ended("closed"),
        _ => since
            .filter(|since| (facts.elapsed)(*since, facts.now) >= IDLE_SETTLES)
            .map(|since| ("idle", since + IDLE_SETTLES)),
    }
}

pub fn decorate(unit: &mut Value, facts: &Facts) {
    if unit["role"] != "lane" {
        return;
    }
    let settled = settling(unit, facts)
        .filter(|_| facts.saved)
        .map(|(reason, at)| json!({"reason":reason,"at":at}));
    unit["lane"] = json!({
        "status":status(unit, facts),"no_checks":no_checks(pr(unit), facts.now),"settled":settled
    });
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Nudge {
    pub url: String,
    pub head: String,
    pub kind: String,
}

impl Nudge {
    pub fn stale(&self, units: &Value) -> bool {
        let mut units = units
            .as_object()
            .into_iter()
            .flat_map(|units| units.values());
        let unit = units.find(|unit| unit["data"]["pr"]["url"] == self.url);
        unit.map(|unit| &unit["data"]["pr"]).is_none_or(|pr| {
            pr["state"] != "OPEN"
                || match self.kind.as_str() {
                    "ci" => pr["checks"] != "failed" || pr["head"] != self.head,
                    "findings" => pr["review"] != "CHANGES_REQUESTED",
                    _ => false,
                }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86400;

    fn facts(asked: bool, saved: bool) -> Facts {
        Facts {
            asked,
            saved,
            now: 20 * DAY,
            elapsed: |since, now| now.saturating_sub(since),
        }
    }

    fn lane(activity: &str, pr: Value) -> Value {
        json!({"role":"lane","unit_id":"u-lane","activity":activity,"since":19 * DAY,"blocked":null,
            "framework":{"data":{"unit_id":"u-lane","pr":pr}}})
    }

    #[test]
    fn status_reports_the_first_matching_fact_in_order() {
        let pr = json!({"state":"OPEN","checks":"failed","review":"CHANGES_REQUESTED","mergeable":"CONFLICTING"});
        let mut unit = lane("needs_you", pr);
        assert_eq!(status(&unit, &facts(false, true)), "needs_input");
        unit["activity"] = json!("working");
        assert_eq!(status(&unit, &facts(true, true)), "needs_input");
        for (field, cleared, expected) in [
            ("draft", "", "ci_failed"),
            ("checks", "passed", "changes_requested"),
            ("review", "APPROVED", "merge_conflict"),
            ("mergeable", "MERGEABLE", "mergeable"),
            ("checks", "pending", "working"),
        ] {
            unit["framework"]["data"]["pr"][field] = json!(cleared);
            assert_eq!(status(&unit, &facts(false, true)), expected);
        }
        unit["activity"] = json!("idle");
        unit["framework"]["data"]["pr"]["checks"] = json!("failed");
        unit["framework"]["data"]["unit_id"] = json!("u-earlier-lane-with-this-name");
        assert_eq!(status(&unit, &facts(false, true)), "idle");
    }

    #[test]
    fn missing_checks_are_flagged_after_fifteen_minutes() {
        for (age, flagged, expected) in [(899, false, "idle"), (900, true, "mergeable")] {
            let since = 20 * DAY - age;
            let pr = json!({"state":"OPEN","checks":"none","mergeable":"MERGEABLE","unchecked_since":since});
            let mut unit = lane("stopped", pr);
            decorate(&mut unit, &facts(false, true));
            let expected = json!({"status":expected,"no_checks":flagged,"settled":null});
            assert_eq!(unit["lane"], expected);
        }
    }

    #[test]
    fn lanes_settle_on_a_finished_pr_or_a_week_idle_unless_something_is_pending() {
        let settled = |unit: &Value, facts: &Facts| {
            let mut unit = unit.clone();
            decorate(&mut unit, facts);
            unit["lane"]["settled"].clone()
        };
        let clear = facts(false, true);
        let merged = lane("stopped", json!({"state":"MERGED","closed":18 * DAY}));
        let expected = json!({"reason":"merged","at":19 * DAY});
        assert_eq!(settled(&merged, &clear), expected);
        let closed = lane("idle", json!({"state":"CLOSED","closed":19 * DAY + 5}));
        assert_eq!(settled(&closed, &clear)["reason"], "closed");
        let mut open = lane("idle", json!({"state":"OPEN"}));
        assert_eq!(settled(&open, &clear), Value::Null);
        open["since"] = json!(13 * DAY);
        assert_eq!(settled(&open, &clear)["reason"], "idle");
        let slept = Facts {
            elapsed: |since, now| now.saturating_sub(since + DAY),
            ..clear
        };
        assert_eq!(settled(&open, &slept), Value::Null);
        assert_eq!(settled(&merged, &facts(true, true)), Value::Null);
        assert_eq!(settled(&merged, &facts(false, false)), Value::Null);
        for (field, value) in [
            ("activity", json!("working")),
            ("activity", json!("unknown")),
            ("queue", json!({"messages":[{"status":"pending"}]})),
        ] {
            let mut busy = merged.clone();
            busy[field] = value;
            assert_eq!(settled(&busy, &clear), Value::Null);
        }
    }

    #[test]
    fn a_nudge_is_stale_once_its_finding_is_gone() {
        for (kind, field, value, stale) in [
            ("ci", "head", "abc", false),
            ("ci", "checks", "passed", true),
            ("ci", "head", "def", true),
            ("ci", "state", "CLOSED", true),
            ("findings", "head", "def", false),
            ("findings", "review", "APPROVED", true),
            ("comments", "checks", "passed", false),
            ("comments", "state", "MERGED", true),
            ("comments", "url", "pr/8", true),
        ] {
            let nudge = json!({"url":"pr/7","head":"abc","kind":kind});
            let mut pr = json!({"url":"pr/7","state":"OPEN","head":"abc","checks":"failed","review":"CHANGES_REQUESTED"});
            pr[field] = json!(value);
            let units = json!({"lane":{"data":{"pr":pr}}});
            let checked = serde_json::from_value(nudge).map(|nudge: Nudge| nudge.stale(&units));
            assert_eq!(checked.ok(), Some(stale), "{kind} {field}");
        }
    }
}
