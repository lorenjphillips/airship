use super::index;
use crate::{
    paths::Paths,
    runtimes::ReadAdapter,
    storage::{Result, optional_unsigned},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant},
};

fn at(value: &Value) -> f64 {
    value
        .as_f64()
        .filter(|value| value.is_finite())
        .unwrap_or(0.0)
}

fn window(mut value: Value, now: u64) -> Value {
    let observed = at(&value["observed_at"]);
    let freshness = if observed <= 0.0 {
        "unknown"
    } else if observed > now as f64 + 60.0 || observed + 900.0 < now as f64 {
        "stale"
    } else {
        "fresh"
    };
    value["reported_used_percent"] = value["used_percent"].clone();
    value["freshness"] = json!(freshness);
    if value["resets_at"]
        .as_f64()
        .is_some_and(|reset| reset <= now as f64)
    {
        value["used_percent"] = Value::Null;
        value["state"] = json!("reset_passed");
    } else {
        value["state"] = json!(freshness);
    }
    value
}

pub(super) fn accounts(connection: &Connection) -> Result<Value> {
    let mut statement = connection.prepare("SELECT u.runtime,u.data,(SELECT s.env FROM retained_sessions s WHERE s.unit=u.unit AND s.runtime=u.runtime ORDER BY s.observed DESC LIMIT 1) FROM retained_usage u ORDER BY u.observed DESC LIMIT 256")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut accounts: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for row in rows {
        let (runtime, data, env) = row?;
        let env = env
            .and_then(|env| serde_json::from_str(&env).ok())
            .unwrap_or_default();
        accounts
            .entry(crate::runtimes::accounts::of(&runtime, &env))
            .or_default()
            .push(serde_json::from_str(&data)?);
    }
    Ok(json!(accounts))
}

pub(super) fn run(connection: &Connection, paths: &Paths, host: &str, now: u64) -> Result<Value> {
    let references = index::references(connection, "")?;
    let mut index = index::open(paths, now)?;
    index::synchronize_retention(&index, connection)?;
    let mut warnings = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    let prepared = index::prepare(&mut index, &references, &mut warnings, deadline, 0)?;
    let _ = index::ingest(connection, &mut index, &references, &mut warnings, deadline)?;
    let mut accounts_seen = BTreeSet::new();
    let account_deadline = Instant::now() + Duration::from_secs(2);
    let moves: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='move_records')",
        [],
        |row| row.get(0),
    )?;
    let mut accounts: BTreeMap<(String, String, String), Value> = BTreeMap::new();
    let mut units = Vec::new();
    let mut seen_units = BTreeSet::new();
    let mut sessions = BTreeSet::new();
    let mut total = None::<u64>;
    let mut complete = prepared == references.len();
    let mut observed = 0.0f64;
    for reference in &references {
        let moved: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM unit_history h JOIN unit_history_details d ON d.launch=h.launch_id WHERE h.unit_id=?1 AND h.session_id=?2 AND json_extract(d.payload,'$.moved_to') IS NOT NULL AND NOT EXISTS(SELECT 1 FROM units u WHERE u.id=h.unit_id AND u.closed IS NULL AND u.session_id=h.session_id))",params![reference.unit,reference.session],|row|row.get(0))?;
        let native_moved = if moves {
            connection.query_row("SELECT EXISTS(SELECT 1 FROM move_records WHERE role='source' AND json_extract(payload,'$.state')='released' AND json_extract(payload,'$.binding.unit')=?1 AND coalesce(json_extract(payload,'$.session_id'),json_extract(payload,'$.spec.session_id'))=?2 AND NOT EXISTS(SELECT 1 FROM units u WHERE u.id=?1 AND u.session_id=?2 AND u.closed IS NULL AND u.launch_id<>json_extract(move_records.payload,'$.binding.source_launch')))",params![reference.unit,reference.session],|row|row.get::<_,bool>(0))?
        } else {
            false
        };
        if moved || native_moved {
            continue;
        }
        let key = reference.key();
        let source: Option<(String, bool, Option<String>)> = index
            .query_row(
                "SELECT path,complete,warning FROM sources WHERE id=?1",
                [&key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let totals: (Option<u64>, Option<f64>) = index.query_row(
            "SELECT sum(tokens),max(observed) FROM token_totals WHERE source=?1",
            [&key],
            |row| Ok((optional_unsigned(row, 0)?, row.get(1)?)),
        )?;
        let tokens = if source
            .as_ref()
            .is_some_and(|(_, complete, warning)| *complete && warning.is_none())
        {
            totals.0
        } else {
            None
        };
        if sessions.insert(key.clone()) {
            if let Some(tokens) = tokens {
                total = total.unwrap_or(0).checked_add(tokens);
                if total.is_none() {
                    complete = false;
                }
            } else {
                complete = false;
            }
        }
        observed = observed.max(totals.1.unwrap_or(0.0));
        if seen_units.insert((reference.unit.clone(), key.clone())) {
            units.push(json!({"unit":reference.name,"runtime":reference.runtime,"session_id":reference.session,"tokens":tokens,"observed_at":totals.1}));
        }
        if !accounts_seen.insert((key.clone(), reference.unit.clone())) {
            continue;
        }
        if Instant::now() >= account_deadline {
            complete = false;
            continue;
        }
        let Some(adapter) = ReadAdapter::retained(&reference.runtime) else {
            continue;
        };
        let projection: Option<String> = connection
            .query_row(
                "SELECT data FROM retained_usage WHERE unit=?1 AND runtime=?2",
                params![reference.unit, reference.runtime],
                |row| row.get(0),
            )
            .optional()?;
        let projection: Value = projection
            .map(|value| serde_json::from_str(&value))
            .transpose()?
            .unwrap_or(Value::Null);
        let account = adapter.retained_account(
            source.as_ref().map(|(path, _, _)| Path::new(path)),
            &reference.session,
            &projection,
        );
        let id = crate::runtimes::accounts::of(&reference.runtime, &reference.env);
        let account_key = (
            reference.runtime.clone(),
            account["account"].as_str().unwrap_or_default().to_owned(),
            id.clone(),
        );
        let entry = accounts.entry(account_key).or_insert_with(||json!({"id":id,"runtime":reference.runtime,"account":account["account"],"plan":null,"observed_at":null,"source":account["source"],"windows":[]}));
        if at(&entry["observed_at"]) <= at(&account["observed_at"]) {
            entry["plan"] = account["plan"].clone();
            entry["observed_at"] = account["observed_at"].clone();
        }
        observed = observed.max(at(&account["observed_at"]));
        if let Some(windows) = account["windows"].as_array() {
            for native in windows {
                let candidate = window(native.clone(), now);
                if let Some(windows) = entry["windows"].as_array_mut() {
                    if let Some(old) = windows.iter_mut().find(|old| old["id"] == candidate["id"]) {
                        if at(&old["observed_at"]) <= at(&candidate["observed_at"]) {
                            *old = candidate;
                        }
                    } else {
                        windows.push(candidate);
                    }
                }
            }
        }
    }
    if sessions.is_empty() {
        complete = false;
    }
    let accounts: Vec<_> = accounts.into_values().collect();
    Ok(
        json!({"hosts":[{"id":host,"accounts":accounts,"units":units,"tokens":total,"tokens_complete":complete,"scope":"retained_sessions","observed_at":if observed>0.0 {Some(observed)} else {None}}],"warnings":warnings}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reset_does_not_report_zero_and_future_observations_are_stale() {
        let expired = window(
            json!({"used_percent":42,"observed_at":1000,"resets_at":1100}),
            1200,
        );
        assert!(expired["used_percent"].is_null());
        assert_eq!(expired["reported_used_percent"], 42);
        assert_eq!(expired["state"], "reset_passed");
        assert_eq!(
            window(json!({"observed_at":1300}), 1200)["freshness"],
            "stale"
        );
    }
}
