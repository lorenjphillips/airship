use super::index;
use crate::{
    paths::Paths,
    runtimes::{
        ReadAdapter,
        sessions::{TokenSplit, Tokens},
    },
    storage::{Result, db, optional_unsigned},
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
    let mut statement = connection.prepare(
        "SELECT account,data FROM retained_account_usage ORDER BY observed DESC LIMIT 256",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut accounts: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for row in rows {
        let (account, data) = row?;
        accounts
            .entry(account)
            .or_default()
            .push(serde_json::from_str(&data)?);
    }
    Ok(json!(accounts))
}

pub(super) fn record(index: &Connection, source: &str, tokens: &Tokens) -> Result<()> {
    let split = &tokens.split;
    let count = |value: Option<u64>| value.map(db).transpose();
    let changed = index.execute(
        "INSERT INTO usage_totals VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)
         ON CONFLICT(source,id) DO UPDATE SET
         tokens=excluded.tokens,observed=max(coalesce(observed,0),coalesce(excluded.observed,0)),
         input=excluded.input,cache_write=excluded.cache_write,
         cache_write_5m=excluded.cache_write_5m,cache_write_1h=excluded.cache_write_1h,
         cache_read=excluded.cache_read,output=excluded.output,reasoning=excluded.reasoning,
         requests=iif(?14,requests+excluded.requests,excluded.requests),
         cold_requests=iif(?14,cold_requests+excluded.cold_requests,excluded.cold_requests)
         WHERE excluded.tokens>=tokens+?14",
        params![
            source,
            tokens.key,
            db(tokens.total)?,
            tokens.observed,
            count(split.input)?,
            count(split.cache_write)?,
            count(split.cache_write_5m)?,
            count(split.cache_write_1h)?,
            count(split.cache_read)?,
            count(split.output)?,
            count(split.reasoning)?,
            count(split.requests)?,
            count(split.cold_requests)?,
            tokens.cumulative
        ],
    )?;
    if changed == 0 {
        index.execute(
            "UPDATE usage_totals SET observed=max(coalesce(observed,0),coalesce(?3,0)) WHERE source=?1 AND id=?2",
            params![source, tokens.key, tokens.observed],
        )?;
    }
    Ok(())
}

type Totals = (Option<u64>, Option<f64>, TokenSplit);

fn totals(index: &Connection, source: &str) -> Result<Totals> {
    Ok(index.query_row(
        "SELECT sum(tokens),max(observed),sum(input),sum(cache_write),sum(cache_write_5m),sum(cache_write_1h),sum(cache_read),sum(output),sum(reasoning),sum(requests),sum(cold_requests) FROM usage_totals WHERE source=?1",
        [source],
        |row| {
            let count = |column| optional_unsigned(row, column);
            Ok((
                count(0)?,
                row.get(1)?,
                TokenSplit {
                    input: count(2)?,
                    cache_write: count(3)?,
                    cache_write_5m: count(4)?,
                    cache_write_1h: count(5)?,
                    cache_read: count(6)?,
                    output: count(7)?,
                    reasoning: count(8)?,
                    requests: count(9)?,
                    cold_requests: count(10)?,
                },
            ))
        },
    )?)
}

fn report(row: &mut Value, split: &TokenSplit) {
    for (name, value) in [
        ("requests", split.requests),
        ("cold_requests", split.cold_requests),
    ] {
        if let Some(value) = value {
            row[name] = json!(value);
        }
    }
    for (name, value) in [
        ("input", split.input),
        ("cache_write", split.cache_write),
        ("cache_write_5m", split.cache_write_5m),
        ("cache_write_1h", split.cache_write_1h),
        ("cache_read", split.cache_read),
        ("output", split.output),
        ("reasoning", split.reasoning),
    ] {
        if let Some(value) = value {
            row["token_kinds"][name] = json!(value);
        }
    }
}

pub(super) fn history(
    connection: &Connection,
    paths: &Paths,
    key: Option<&str>,
    now: u64,
) -> Result<Value> {
    let mut rows = crate::units::store::history(connection, 1000, true, key)?;
    let mut index = index::open(paths, now)?;
    index::synchronize_retention(&index, connection)?;
    if rows.is_empty() {
        return Ok(json!(rows));
    }
    let sessions: BTreeMap<_, _> = rows
        .iter()
        .enumerate()
        .rev()
        .filter_map(|(position, row)| {
            Some((
                (
                    row.record["runtime"].as_str()?,
                    row.record["session_id"].as_str()?,
                ),
                position,
            ))
        })
        .collect();
    let references = index::selected(
        connection,
        "(runtime,session) IN (SELECT json_extract(value,'$[0]'),json_extract(value,'$[1]') FROM json_each(?1))",
        [serde_json::to_string(&sessions.keys().collect::<Vec<_>>())?],
    )?;
    let mut warnings = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut priority = references.clone();
    priority.sort_by_key(|reference| {
        sessions[&(reference.runtime.as_str(), reference.session.as_str())]
    });
    let prepared = refresh(
        connection,
        &mut index,
        &references,
        &priority,
        &mut warnings,
        deadline,
    )?;
    let mut usage = BTreeMap::new();
    for reference in &references {
        let pair = (reference.runtime.as_str(), reference.session.as_str());
        if usage.contains_key(&pair) {
            continue;
        }
        let key = reference.key();
        if !prepared.contains(&key) {
            continue;
        }
        let path: Option<String> = index
            .query_row(
                "SELECT path FROM sources WHERE id=?1 AND complete AND warning IS NULL",
                [&key],
                |row| row.get(0),
            )
            .optional()?;
        if path.is_some_and(|path| {
            std::fs::File::open(path)
                .and_then(|file| file.metadata())
                .is_ok_and(|metadata| metadata.is_file())
        }) {
            usage.insert(pair, totals(&index, &key)?);
        }
    }
    for row in &mut rows {
        let totals = row.record["runtime"]
            .as_str()
            .zip(row.record["session_id"].as_str())
            .and_then(|pair| usage.get(&pair))
            .copied();
        let tokens = totals.as_ref().and_then(|(tokens, _, _)| *tokens);
        row.record["tokens"] = json!(tokens);
        row.record["tokens_complete"] = json!(tokens.is_some());
        row.record["token_kinds"] = Value::Null;
        row.record["requests"] = Value::Null;
        row.record["cold_requests"] = Value::Null;
        if tokens.is_some()
            && let Some((_, _, split)) = totals
        {
            report(&mut row.record, &split);
        }
    }
    Ok(json!(rows))
}

fn refresh(
    connection: &Connection,
    index: &mut Connection,
    references: &[index::Reference],
    priority: &[index::Reference],
    warnings: &mut Vec<Value>,
    deadline: Instant,
) -> Result<BTreeSet<String>> {
    let priority_deadline = Instant::now() + deadline.saturating_duration_since(Instant::now()) / 2;
    let preferred = index::prepare(connection, index, priority, warnings, priority_deadline, 0)?;
    let mut remaining = index::LIMIT;
    let progress = index::ingest_bounded(
        connection,
        index,
        &priority[..preferred],
        warnings,
        priority_deadline,
        &mut remaining,
        index::LIMIT / 2,
    )?;
    let (revisit, backlog): (Vec<_>, Vec<_>) = references
        .iter()
        .cloned()
        .partition(|reference| progress.serviced.contains(&reference.key()));
    let mut prepared: BTreeSet<_> = priority[..preferred]
        .iter()
        .map(index::Reference::key)
        .collect();
    for references in [backlog, revisit] {
        let count = index::prepare(connection, index, &references, warnings, deadline, 0)?;
        let references = &references[..count];
        index::ingest_bounded(
            connection,
            index,
            references,
            warnings,
            deadline,
            &mut remaining,
            0,
        )?;
        prepared.extend(references.iter().map(index::Reference::key));
    }
    Ok(prepared)
}

pub(super) fn run(connection: &Connection, paths: &Paths, host: &str, now: u64) -> Result<Value> {
    let references = index::references(connection, "")?;
    let mut index = index::open(paths, now)?;
    index::synchronize_retention(&index, connection)?;
    let mut warnings = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut statement = connection.prepare(
        "SELECT id,session_id FROM units WHERE closed IS NULL AND session_id IS NOT NULL LIMIT 10001",
    )?;
    let active = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    if active.len() > 10_000 {
        return Err(crate::storage::Error::StoreBusy);
    }
    let priority_sessions: BTreeSet<_> = references
        .iter()
        .filter(|reference| active.contains(&(reference.unit.clone(), reference.session.clone())))
        .map(|reference| (reference.runtime.as_str(), reference.session.as_str()))
        .collect();
    let priority: Vec<_> = references
        .iter()
        .filter(|reference| {
            priority_sessions.contains(&(reference.runtime.as_str(), reference.session.as_str()))
        })
        .cloned()
        .collect();
    let prepared = refresh(
        connection,
        &mut index,
        &references,
        &priority,
        &mut warnings,
        deadline,
    )?;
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
    let mut host_split = TokenSplit::default();
    let mut complete = references
        .iter()
        .all(|reference| prepared.contains(&reference.key()));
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
        let (counted, counted_at, split) = totals(&index, &key)?;
        let (tokens, split) = if source
            .as_ref()
            .is_some_and(|(_, complete, warning)| *complete && warning.is_none())
        {
            (counted, split)
        } else {
            (None, TokenSplit::default())
        };
        if sessions.insert(key.clone()) {
            if let Some(tokens) = tokens {
                total = total.unwrap_or(0).checked_add(tokens);
                host_split.add(&split);
                if total.is_none() {
                    complete = false;
                }
            } else {
                complete = false;
            }
        }
        observed = observed.max(counted_at.unwrap_or(0.0));
        if seen_units.insert((reference.unit.clone(), key.clone())) {
            let mut row = json!({"unit":reference.name,"runtime":reference.runtime,"session_id":reference.session,"tokens":tokens,"observed_at":counted_at});
            report(&mut row, &split);
            units.push(row);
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
        let id = crate::runtimes::accounts::of(&reference.runtime, &reference.env);
        let projection: Option<String> = connection
            .query_row(
                "SELECT data FROM retained_account_usage WHERE unit=?1 AND runtime=?2 AND account=?3",
                params![reference.unit, reference.runtime, id],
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
    let mut row = json!({"id":host,"accounts":accounts,"units":units,"tokens":total,"tokens_complete":complete,"scope":"retained_sessions","observed_at":if observed>0.0 {Some(observed)} else {None}});
    report(&mut row, &host_split);
    Ok(json!({"hosts":[row],"warnings":warnings}))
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
