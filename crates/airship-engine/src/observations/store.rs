use super::{Fence, Projection, Reply, Request};
use crate::{
    operations::random_hex,
    storage::{Error, Result, db, unsigned},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct CommitCache {
    pub(crate) session_changes: u64,
    revision: Option<u64>,
    entries: std::collections::BTreeMap<String, (String, u64)>,
    #[cfg(test)]
    hits: usize,
}

impl CommitCache {
    pub(crate) fn maintenance(&mut self, before: u64, after: u64) {
        if self.revision != Some(before) {
            self.entries.clear();
        }
        self.revision = Some(after);
    }

    fn proof(request: &Request) -> Result<Option<(String, String)>> {
        Ok(match request {
            Request::Commit {
                projection,
                events,
                retain,
                reset,
            } if !reset
                && projection.fence.unit.len() <= 256
                && projection.data["complete"] == true
                && projection.data["continuation"] != true
                && projection.data["reconciliation"] != true
                && !projection.data["degraded"].is_string()
                && projection.data["observation"]["blocked"].is_null()
                && projection.data.get("notification_event").is_none()
                && events.len() <= 1024
                && retain.as_ref().is_none_or(|ids| ids.len() <= 1024) =>
            {
                Some((
                    projection.fence.unit.clone(),
                    crate::operations::hash(&serde_json::to_vec(&(
                        projection, events, retain, reset,
                    ))?),
                ))
            }
            _ => None,
        })
    }

    pub(crate) fn replay(
        &mut self,
        connection: &Connection,
        request: &Request,
    ) -> Result<Option<Reply>> {
        if self.revision != Some(connection.total_changes()) {
            return Ok(None);
        }
        let Request::Commit { projection, .. } = request else {
            return Ok(None);
        };
        if !self.entries.contains_key(&projection.fence.unit) {
            return Ok(None);
        }
        let Some((unit, digest)) = Self::proof(request)? else {
            return Ok(None);
        };
        let Some((_, revision)) = self
            .entries
            .get(&unit)
            .filter(|(saved, _)| *saved == digest)
        else {
            return Ok(None);
        };
        #[cfg(test)]
        {
            self.hits += 1;
        }
        Ok(Some(Reply::Committed {
            revision: *revision,
            changed: false,
        }))
    }

    pub(crate) fn apply(
        &mut self,
        connection: &mut Connection,
        request: Request,
        now: u64,
    ) -> Result<Reply> {
        let before = connection.total_changes();
        if self.revision != Some(before) {
            self.entries.clear();
            self.revision = Some(before);
        }
        if let Some(reply) = self.replay(connection, &request)? {
            return Ok(reply);
        }
        let proof = Self::proof(&request)?;
        let result = apply_counted(connection, request, now, &mut self.session_changes);
        let after = connection.total_changes();
        if before != after {
            self.entries.clear();
            self.revision = Some(after);
        }
        if let Ok(Reply::Committed {
            revision,
            changed: false,
        }) = &result
            && let Some((unit, digest)) = proof
        {
            if self.entries.len() >= 1024 {
                self.entries.clear();
            }
            self.entries.insert(unit, (digest, *revision));
        }
        result
    }
}

pub(crate) const UPSERT_EVENT: &str = "INSERT INTO runtime_transcript_events(unit,launch,id,payload,position)
    VALUES(?1,?2,?3,?4,(SELECT coalesce(max(position)+1,0) FROM runtime_transcript_events WHERE unit=?1 AND launch=?2))
    ON CONFLICT(unit,launch,id) DO UPDATE SET payload=excluded.payload WHERE payload<>excluded.payload";

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS runtime_pending_policy(unit TEXT PRIMARY KEY REFERENCES units(id),payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS runtime_observations(unit TEXT PRIMARY KEY REFERENCES units(id),launch TEXT NOT NULL REFERENCES unit_launches(id),session TEXT,runtime TEXT NOT NULL,unit_revision INTEGER NOT NULL,revision INTEGER NOT NULL,data TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS runtime_transcript_events(unit TEXT NOT NULL REFERENCES units(id),launch TEXT NOT NULL REFERENCES unit_launches(id),id TEXT NOT NULL,payload TEXT NOT NULL,position INTEGER NOT NULL,PRIMARY KEY(unit,launch,id));
CREATE INDEX IF NOT EXISTS runtime_transcript_order ON runtime_transcript_events(unit,launch,position,id);
";

pub(crate) fn read(connection: &Connection, unit: &str) -> Result<Option<Projection>> {
    let row = connection.query_row("SELECT launch,session,runtime,unit_revision,revision,data FROM runtime_observations WHERE unit=?1", [unit], |row| {
        Ok((row.get::<_,String>(0)?,row.get::<_,Option<String>>(1)?,row.get::<_,String>(2)?,unsigned(row,3)?,unsigned(row,4)?,row.get::<_,String>(5)?))
    }).optional()?;
    row.map(
        |(launch, session, runtime, unit_revision, revision, data)| {
            Ok(Projection {
                fence: Fence {
                    unit: unit.into(),
                    launch,
                    session,
                    unit_revision,
                    revision,
                },
                runtime,
                data: serde_json::from_str(&data)?,
            })
        },
    )
    .transpose()
}

fn stored_ids(connection: &Connection, fence: &Fence) -> Result<Vec<String>> {
    Ok(connection
        .prepare_cached("SELECT id FROM runtime_transcript_events WHERE unit=?1 AND launch=?2 ORDER BY position,id")?
        .query_map(params![fence.unit, fence.launch], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn keep(connection: &Connection, fence: &Fence, retain: &[String]) -> Result<bool> {
    let mut ids = stored_ids(connection, fence)?;
    if ids == retain {
        return Ok(false);
    }
    let kept: std::collections::BTreeSet<_> = retain.iter().collect();
    for id in ids.iter().filter(|id| !kept.contains(id)) {
        connection
            .prepare_cached(
                "DELETE FROM runtime_transcript_events WHERE unit=?1 AND launch=?2 AND id=?3",
            )?
            .execute(params![fence.unit, fence.launch, id])?;
    }
    ids.retain(|id| kept.contains(id));
    if ids.len() != kept.len() {
        return Err(Error::RevisionChanged);
    }
    if ids != retain {
        for (position, id) in retain.iter().enumerate() {
            connection
                .prepare_cached("UPDATE runtime_transcript_events SET position=?1 WHERE unit=?2 AND launch=?3 AND id=?4 AND position<>?1")?
                .execute(params![i64::try_from(position).map_err(|_| Error::StoreBusy)?, fence.unit, fence.launch, id])?;
        }
    }
    Ok(true)
}

#[cfg(test)]
pub(crate) fn apply(connection: &mut Connection, request: Request, now: u64) -> Result<Reply> {
    apply_counted(connection, request, now, &mut 0)
}

fn session_changed(before: &Value, after: &Value) -> bool {
    [
        "complete",
        "first_input_ready",
        "continuation",
        "reconciliation",
        "state",
        "moving",
        "move",
        "move_id",
        "refreshing",
        "phase",
    ]
    .into_iter()
    .any(|key| before[key] != after[key])
        || [
            "activity",
            "blocked",
            "draft",
            "turn_active",
            "session_id",
            "transcript",
        ]
        .into_iter()
        .any(|key| before["observation"][key] != after["observation"][key])
}

fn apply_counted(
    connection: &mut Connection,
    request: Request,
    now: u64,
    session_changes: &mut u64,
) -> Result<Reply> {
    match request {
        Request::Policy(request) => {
            super::policy::apply(connection, request, now).map(Reply::Policy)
        }
        Request::Read(unit) => Ok(Reply::Projection(read(connection, &unit)?)),
        Request::Progress(unit) => Ok(Reply::Progress(crate::units::steps::progress(
            connection, &unit,
        )?)),
        Request::Events { unit, launch } => {
            let mut statement = connection.prepare("SELECT payload FROM runtime_transcript_events WHERE unit=?1 AND launch=?2 ORDER BY position,id LIMIT 1025")?;
            let mut events = Vec::new();
            let mut bytes = 0;
            for row in statement.query_map(params![unit, launch], |row| row.get::<_, String>(0))? {
                let payload = row?;
                bytes += payload.len();
                if bytes > 4 * 1024 * 1024 || events.len() >= 1024 {
                    return Err(Error::StoreBusy);
                }
                events.push(serde_json::from_str::<Value>(&payload)?);
            }
            Ok(Reply::Events(events))
        }
        Request::Commit {
            mut projection,
            mut events,
            mut retain,
            mut reset,
        } => {
            if projection.data["continuation"] == true
                || projection.data["reconciliation"] == true
                || projection.data["degraded"].is_string()
            {
                projection.data["complete"] = json!(false);
            }

            if !projection.data.is_object()
                || serde_json::to_vec(&projection.data)?.len() > 512 * 1024
            {
                return Err(Error::StoreBusy);
            }
            if events.len() > 1024 || retain.as_ref().is_some_and(|ids| ids.len() > 1024) {
                super::mark_bound(&mut projection.data);
                events.clear();
                retain = None;
                reset = true;
            }
            let fence = &projection.fence;
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let valid: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND session_id IS ?3 AND revision=?4 AND closed IS NULL AND phase IN ('live','stop_intent','restart_intent','stopped'))",params![fence.unit,fence.launch,fence.session,db(fence.unit_revision)?],|row|row.get(0))?;
            if !valid {
                return Err(Error::RevisionChanged);
            }
            let name: String = transaction.query_row(
                "SELECT name FROM units WHERE id=?1",
                [&fence.unit],
                |row| row.get(0),
            )?;
            if projection.data["complete"] == true
                || projection.data["observation"]["blocked"].is_object()
            {
                crate::notifications::blocked(
                    &transaction,
                    &name,
                    &projection.data["observation"]["blocked"],
                    now,
                )?;
            }
            if let Some(event) = projection
                .data
                .get("notification_event")
                .filter(|event| event.is_object())
            {
                crate::notifications::emit(
                    &transaction,
                    &serde_json::from_value::<crate::notifications::Event>(event.clone())?,
                    now,
                )?;
            }
            if let Some(object) = projection.data.as_object_mut() {
                object.remove("notification_event");
            }
            let saved = read(&transaction, &fence.unit)?;
            let current = saved.as_ref().filter(|saved| {
                saved.fence.launch == fence.launch && saved.fence.session == fence.session
            });
            if current.map_or(0, |saved| saved.fence.revision) != fence.revision {
                return Err(Error::RevisionChanged);
            }
            if current.is_some_and(|saved| saved.data["history_seen"] == true)
                || projection.data["history_seen"] == true
                || events.iter().any(|event| event.kind != "notice")
                || current.is_some() && transaction.query_row("SELECT EXISTS(SELECT 1 FROM runtime_transcript_events WHERE unit=?1 AND launch=?2 AND json_extract(payload,'$.kind')<>'notice')", params![fence.unit, fence.launch], |row| row.get::<_,bool>(0))?
            {
                crate::units::conversation::record_history(&transaction, &fence.launch)?;
            }
            if !projection.data["submitted_at"].is_null()
                || events.iter().any(|event| event.kind == "user")
                || current.is_some() && transaction.query_row("SELECT EXISTS(SELECT 1 FROM runtime_transcript_events WHERE unit=?1 AND launch=?2 AND json_extract(payload,'$.kind')='user')", params![fence.unit, fence.launch], |row| row.get::<_,bool>(0))?
            {
                crate::units::conversation::record_input(&transaction, &fence.launch)?;
                projection.data["first_input_ready"] = json!(false);
            }
            if projection.data["first_input_ready"] == true {
                let conversation =
                    crate::units::conversation::read(&transaction, &fence.unit, &fence.launch)?;
                if !conversation.first_input()
                    || conversation.transcript_bound
                        && (projection.data["complete"] != true
                            || !projection.data["observation"]["transcript"].is_string())
                {
                    projection.data["first_input_ready"] = json!(false);
                }
            }
            if let Some(saved) = current
                && let Some(observation) = projection.data.get_mut("observation")
            {
                super::keep_dialog_start(&saved.data["observation"], observation);
            }
            if let Some(user) = events.iter().rev().find(|event| event.kind == "user") {
                projection.data["last_user_id"] = json!(user.id);
            }
            if projection.data["observation"]["activity"] == "working" {
                let previous = current.filter(|saved| {
                    saved.data["submitted_at"] == projection.data["submitted_at"]
                        && (projection.data["submitted_at"].is_number()
                            || saved.data["last_user_id"] == projection.data["last_user_id"])
                });
                projection.data["turn_id"] = match previous.and_then(|p| p.data.get("turn_id")) {
                    Some(id) => id.clone(),
                    None => json!(random_hex(16)?),
                };
            } else if let Some(data) = projection.data.as_object_mut() {
                data.remove("turn_id");
            }
            let mut changed = current.is_none_or(|saved| {
                saved.data != projection.data || saved.runtime != projection.runtime
            });
            changed |= crate::titles::observe(
                &transaction,
                &fence.unit,
                &events,
                projection.data["runtime_title"].as_str(),
                now,
            )?;
            let mut stored = reset && super::clear(&transaction, fence)?;
            stored |= current.is_none();
            for event in events {
                let payload = serde_json::to_string(&event)?;
                stored |= transaction.prepare_cached(UPSERT_EVENT)?.execute(params![
                    fence.unit,
                    fence.launch,
                    event.id,
                    payload
                ])? > 0;
            }
            if let Some(retain) = retain {
                stored |= keep(&transaction, fence, &retain)?;
            }
            changed |= stored;
            let (mut count, bytes) = super::retained(&transaction, fence, stored, changed)?;
            if count > 1024 || bytes > 4 * 1024 * 1024 {
                transaction.execute(
                    "DELETE FROM runtime_transcript_events WHERE unit=?1 AND launch=?2",
                    params![fence.unit, fence.launch],
                )?;
                super::mark_bound(&mut projection.data);
                changed = true;
                count = 0;
            }
            let revision = fence
                .revision
                .checked_add(u64::from(changed))
                .ok_or(Error::StoreBusy)?;
            if changed {
                crate::sessions::observe(&transaction, &projection, now)?;
                transaction.execute("INSERT INTO runtime_observations(unit,launch,session,runtime,unit_revision,revision,data) VALUES(?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(unit) DO UPDATE SET launch=excluded.launch,session=excluded.session,runtime=excluded.runtime,unit_revision=excluded.unit_revision,revision=excluded.revision,data=excluded.data",params![fence.unit,fence.launch,fence.session,projection.runtime,db(fence.unit_revision)?,db(revision)?,serde_json::to_string(&projection.data)?])?;
                transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'runtime.observed',?2,?3,'public',?4,?5)",params![random_hex(16)?,fence.unit,db(revision)?,json!({"launch":fence.launch,"session_id":fence.session,"complete":projection.data["complete"],"events":count}).to_string(),db(now)?])?;
                transaction.execute(
                    "UPDATE meta SET clock_floor=max(clock_floor,?1) WHERE singleton=1",
                    [db(now)?],
                )?;
            }
            transaction.commit()?;
            if changed
                && saved.is_some()
                && current.is_none_or(|old| session_changed(&old.data, &projection.data))
            {
                *session_changes += 1;
            }
            Ok(Reply::Committed { revision, changed })
        }
    }
}

#[cfg(test)]
mod tests;
