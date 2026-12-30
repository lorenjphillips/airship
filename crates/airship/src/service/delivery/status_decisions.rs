use super::*;
use std::collections::HashMap;

pub(super) fn asker_id(decision: &Decision) -> Option<&str> {
    match &decision.input.asker {
        Asker::Unit { unit } => Some(unit),
        Asker::External { via_unit, .. } => via_unit.as_deref(),
        Asker::Core { .. } => None,
    }
}

pub(super) fn decision_row<'a>(
    decision: &Decision,
    at: u64,
    attempt: Option<&Attempt>,
    lookup: impl FnOnce(&str) -> Option<&'a str>,
) -> Value {
    let mut value = delivery::decision_public(decision, at, attempt);
    let name = asker_id(decision).and_then(lookup);
    if matches!(decision.input.asker, Asker::Unit { .. }) {
        value["asker_live"] = json!(name.is_some());
        if let Some(name) = name {
            value["asker"]["unit"] = json!(name);
        }
    } else if let Some(name) = name {
        value["asker"]["via_unit"] = json!(name);
    }
    value
}

pub(super) async fn status_decisions<'a, F>(
    decisions: &'a [Decision],
    units: impl Iterator<Item = (&'a str, &'a str)>,
    at: u64,
    mut read: impl FnMut(&'a str) -> F,
) -> Result<Vec<Value>, ErrorRecord>
where
    F: Future<Output = Result<Vec<Attempt>, ErrorRecord>>,
{
    let mut names = HashMap::new();
    let mut groups = HashMap::<&str, Vec<_>>::new();
    let mut askers = Vec::new();
    let mut rows = Vec::new();
    let mut others = Vec::new();
    for decision in decisions.iter().filter(|decision| {
        matches!(
            decision.status.as_str(),
            "open" | "moving" | "delivery_unknown"
        )
    }) {
        if let Some(id) = asker_id(decision) {
            names.insert(id, None);
        }
        if let Asker::Unit { unit } = &decision.input.asker {
            let group = groups.entry(unit).or_default();
            if group.is_empty() {
                askers.push(unit.as_str());
            }
            group.push((rows.len(), decision));
        } else {
            others.push((rows.len(), decision));
        }
        rows.push(Value::Null);
    }
    if !names.is_empty() {
        for (id, name) in units {
            if let Some(entry) = names.get_mut(id) {
                entry.get_or_insert(name);
            }
        }
    }
    let lookup = |id: &str| names.get(id).copied().flatten();
    for (index, decision) in others {
        rows[index] = decision_row(decision, at, None, lookup);
    }
    for unit in askers {
        let attempts = read(unit).await?;
        let group = &groups[unit];
        let mut first: HashMap<_, _> = group
            .iter()
            .map(|(_, decision)| (decision.id.as_str(), None))
            .collect();
        for attempt in &attempts {
            for id in &attempt.decisions {
                if let Some(entry) = first.get_mut(id.as_str()) {
                    entry.get_or_insert(attempt);
                }
            }
        }
        for &(index, decision) in group {
            rows[index] = decision_row(decision, at, first[decision.id.as_str()], lookup);
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::ready;

    fn decision(id: &str, unit: &str) -> serde_json::Result<Decision> {
        serde_json::from_value(json!({
            "id":id,"host":"fixture","status":"delivery_unknown","revision":1,
            "created_at":20,"updated_at":30,"delivery":"send","delivered":false,
            "input":{"asker":{"kind":"unit","unit":unit},"question":id,
                "recommendation":"wait","options":[],"context":""}
        }))
    }

    fn attempt(ids: &[&str], hint: &str) -> serde_json::Result<Attempt> {
        serde_json::from_value(json!({
            "id":"attempt","created_at":95,"decisions":ids,"receipt_diagnostic":hint,
            "channel":"terminal","text":"","runtime":"stub","pane":"","socket":"",
            "process":{"launch_id":"start","unit_id":"alpha","pid":42,"native_start":"ticks:1",
                "boot_id":"fixture","uid":42,"gid":42,"oneshot":false,"read_only":false,"created_at":10},
            "fence":{"unit":"alpha","launch":"start","unit_revision":1,"revision":1},
            "baseline":[],"attachments":[],"original":"","confirmed":false
        }))
    }

    #[tokio::test]
    async fn one_read_enriches_a_hundred_decisions_in_order()
    -> Result<(), Box<dyn std::error::Error>> {
        let decisions = (0..100)
            .map(|n| decision(&format!("d-{n}"), "alpha"))
            .collect::<Result<Vec<_>, _>>()?;
        let attempts = vec![
            attempt(&["d-4", "d-77"], "first")?,
            attempt(&["d-4", "d-90"], "next")?,
        ];
        let mut reads = Vec::new();
        let units = [("alpha", "original"), ("alpha", "duplicate")];
        let rows = status_decisions(&decisions, units.into_iter(), 100, |id| {
            reads.push(id);
            ready(Ok(attempts.clone()))
        })
        .await
        .map_err(|e| e.message)?;
        assert_eq!(reads, ["alpha"]);
        let expected = decisions
            .iter()
            .map(|decision| {
                let matched = attempts
                    .iter()
                    .find(|attempt| attempt.decisions.contains(&decision.id));
                let mut row = delivery::decision_public(decision, 100, matched);
                row["asker"]["unit"] = json!("original");
                row["asker_live"] = json!(true);
                row
            })
            .collect::<Vec<_>>();
        assert_eq!(rows, expected);
        Ok(())
    }

    #[tokio::test]
    async fn distinct_askers_keep_attempts_separate_and_read_failures_propagate()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut via = decision("via", "unused")?;
        via.input.asker = Asker::External {
            label: "test".into(),
            caller_host: "peer".into(),
            via_unit: Some("beta".into()),
        };
        via.status = "open".into();
        let mut core = decision("core", "unused")?;
        core.input.asker = Asker::Core { label: None };
        let mut moving = decision("moving", "alpha")?;
        moving.status = "moving".into();
        let mut closed = decision("closed", "skip")?;
        closed.status = "resolved".into();
        let decisions = [
            decision("first", "alpha")?,
            via,
            closed,
            decision("second", "missing")?,
            core,
            moving,
        ];
        let unrelated = attempt(&["second"], "other unit")?;
        let mut reads = Vec::new();
        let rows = status_decisions(
            &decisions,
            [("alpha", "one"), ("beta", "two")].into_iter(),
            100,
            |id| {
                reads.push(id);
                ready(Ok(if id == "alpha" {
                    vec![unrelated.clone()]
                } else {
                    vec![]
                }))
            },
        )
        .await
        .map_err(|e| e.message)?;
        assert_eq!(reads, ["alpha", "missing"]);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0]["asker"]["unit"], "one");
        assert_eq!(rows[1]["asker"]["via_unit"], "two");
        assert!(rows[1]["asker_live"].is_null());
        assert_eq!(rows[2]["asker"]["unit"], "missing");
        assert_eq!(rows[2]["asker_live"], false);
        assert_eq!(rows[2]["delivery_pending"], false);
        assert_eq!(rows[3]["asker"]["kind"], "core");
        assert_eq!(rows[4]["status"], "moving");
        let failed = status_decisions(&decisions, std::iter::empty(), 100, |id| {
            ready(if id == "missing" {
                Err(error("store_busy", "fixture"))
            } else {
                Ok(Vec::new())
            })
        })
        .await;
        assert!(failed.is_err_and(|failure| failure.code == "store_busy"));
        Ok(())
    }
}
