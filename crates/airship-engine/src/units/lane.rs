use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const CHECKS_DUE: u64 = 15 * 60;
pub const INTERRUPTED: &str =
    "Stopped before it reported a result. Restart it to resume, or close it.";
const SETTLING: &str = "Stopped; it moves to history once checked.";
pub const RESUMING: &str = "Resuming after a service restart.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub reason: &'static str,
    pub message: String,
    pub result: Option<Value>,
}

impl Held {
    fn new(reason: &'static str, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
            result: None,
        }
    }

    pub fn question(message: &str) -> Self {
        Self::new("question", message)
    }

    pub fn unsaved(message: String) -> Self {
        Self::new("unsaved_work", message)
    }

    pub fn interrupted() -> Self {
        Self::new("interrupted", INTERRUPTED)
    }

    pub fn close_failed(cause: &str) -> Self {
        Self::new(
            "close_failed",
            format!("Could not move to history: {cause}"),
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub asked: bool,
    pub held: Option<Held>,
    pub resuming: bool,
    pub now: u64,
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
    facts.asked
        || facts.held.is_some()
        || !terminated(unit) && (waiting || !unit["blocked"].is_null())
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
    if facts.resuming {
        return "working";
    }
    let pr = pr(unit);
    if pr["state"] == "OPEN" {
        if pr["checks"] == "failed" {
            return "ci_failed";
        }
        if pr["review_state"] == "CHANGES_REQUESTED" {
            return "changes_requested";
        }
        if pr["mergeable"] == "CONFLICTING" {
            return "merge_conflict";
        }
        if pr["mergeable"] == "MERGEABLE"
            && pr["draft"] != true
            && pr["review_state"] != "REVIEW_REQUIRED"
            && (pr["checks"] == "passed" || no_checks(pr, facts.now))
        {
            return "mergeable";
        }
    }
    if idle(unit) { "idle" } else { "working" }
}

pub fn decorate(unit: &mut Value, facts: &Facts) {
    if unit["role"] != "lane" {
        return;
    }
    let held = facts.held.as_ref();
    if let Some(held) = held {
        unit["reason"] = json!(held.message);
        if let Some(result) = held.result.as_ref().filter(|_| unit["result"].is_null()) {
            unit["result"] = result.clone();
        }
    } else if facts.resuming {
        unit["reason"] = json!(RESUMING);
    } else if unit["phase"] == "stopped" && matches!(unit["reason"].as_str(), None | Some("")) {
        unit["reason"] = json!(SETTLING);
    }
    unit["lane"] = json!({
        "status":status(unit, facts),"no_checks":no_checks(pr(unit), facts.now),
        "held":held.map(|held| json!({"reason":held.reason,"message":held.message}))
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
                    "findings" => pr["review_state"] != "CHANGES_REQUESTED",
                    _ => false,
                }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86400;

    fn facts(asked: bool) -> Facts {
        Facts {
            asked,
            held: None,
            resuming: false,
            now: 20 * DAY,
        }
    }

    fn lane(activity: &str, pr: Value) -> Value {
        json!({"role":"lane","unit_id":"u-lane","activity":activity,"since":19 * DAY,"blocked":null,
            "framework":{"data":{"unit_id":"u-lane","pr":pr}}})
    }

    #[test]
    fn status_reports_the_first_matching_fact_in_order() {
        let pr = json!({"state":"OPEN","checks":"failed","review_state":"CHANGES_REQUESTED","mergeable":"CONFLICTING"});
        let mut unit = lane("needs_you", pr);
        assert_eq!(status(&unit, &facts(false)), "needs_input");
        unit["activity"] = json!("working");
        assert_eq!(status(&unit, &facts(true)), "needs_input");
        for (field, cleared, expected) in [
            ("draft", "", "ci_failed"),
            ("checks", "passed", "changes_requested"),
            ("review_state", "APPROVED", "merge_conflict"),
            ("mergeable", "MERGEABLE", "mergeable"),
            ("checks", "pending", "working"),
        ] {
            unit["framework"]["data"]["pr"][field] = json!(cleared);
            assert_eq!(status(&unit, &facts(false)), expected);
        }
        unit["activity"] = json!("idle");
        unit["framework"]["data"]["pr"]["checks"] = json!("failed");
        unit["framework"]["data"]["unit_id"] = json!("u-earlier-lane-with-this-name");
        assert_eq!(status(&unit, &facts(false)), "idle");
    }

    #[test]
    fn missing_checks_are_flagged_after_fifteen_minutes_and_held_lanes_need_input() {
        for (age, flagged, expected) in [(899, false, "idle"), (900, true, "mergeable")] {
            let since = 20 * DAY - age;
            let pr = json!({"state":"OPEN","checks":"none","mergeable":"MERGEABLE","unchecked_since":since});
            let mut unit = lane("stopped", pr);
            decorate(&mut unit, &facts(false));
            let expected = json!({"status":expected,"no_checks":flagged,"held":null});
            assert_eq!(unit["lane"], expected);
        }
        let mut unit = lane("stopped", Value::Null);
        unit["phase"] = json!("stopped");
        for (recorded, shown) in [("", SETTLING), ("Workspace was kept", "Workspace was kept")] {
            unit["reason"] = json!(recorded);
            decorate(&mut unit, &facts(false));
            assert_eq!(unit["reason"], shown);
        }
        let held = Some(Held::unsaved("uncommitted changes".into()));
        decorate(
            &mut unit,
            &Facts {
                held,
                ..facts(false)
            },
        );
        assert_eq!(unit["lane"]["status"], "needs_input");
        assert_eq!(unit["lane"]["held"]["reason"], "unsaved_work");
    }

    #[test]
    fn a_nudge_is_stale_once_its_finding_is_gone() {
        for (kind, field, value, stale) in [
            ("ci", "head", "abc", false),
            ("ci", "checks", "passed", true),
            ("ci", "head", "def", true),
            ("ci", "state", "CLOSED", true),
            ("findings", "head", "def", false),
            ("findings", "review_state", "APPROVED", true),
            ("comments", "checks", "passed", false),
            ("comments", "state", "MERGED", true),
            ("comments", "url", "pr/8", true),
        ] {
            let nudge = json!({"url":"pr/7","head":"abc","kind":kind});
            let mut pr = json!({"url":"pr/7","state":"OPEN","head":"abc","checks":"failed","review_state":"CHANGES_REQUESTED"});
            pr[field] = json!(value);
            let units = json!({"lane":{"data":{"pr":pr}}});
            let checked = serde_json::from_value(nudge).map(|nudge: Nudge| nudge.stale(&units));
            assert_eq!(checked.ok(), Some(stale), "{kind} {field}");
        }
    }
}
