use super::{Fence, Projection, Reply, Request};
use crate::{
    operations::random_hex,
    storage::{Error, Result, db, unsigned},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct CommitCache {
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
        let result = apply(connection, request, now);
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

pub fn apply(connection: &mut Connection, request: Request, now: u64) -> Result<Reply> {
    match request {
        Request::Policy(request) => {
            super::policy::apply(connection, request, now).map(Reply::Policy)
        }
        Request::Read(unit) => Ok(Reply::Projection(read(connection, &unit)?)),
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
            if current.is_some() && transaction.query_row("SELECT EXISTS(SELECT 1 FROM runtime_transcript_events WHERE unit=?1 AND launch=?2 AND json_extract(payload,'$.kind')='user')", params![fence.unit, fence.launch], |row| row.get::<_,bool>(0))?
                || !projection.data["submitted_at"].is_null()
                || events.iter().any(|event| event.kind == "user")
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
            let mut changed = current.is_none_or(|saved| {
                saved.data != projection.data || saved.runtime != projection.runtime
            });
            if reset {
                changed |= transaction.execute(
                    "DELETE FROM runtime_transcript_events WHERE unit=?1 AND launch=?2",
                    params![fence.unit, fence.launch],
                )? > 0;
            }
            for event in events {
                let payload = serde_json::to_string(&event)?;
                changed |= transaction.execute("INSERT INTO runtime_transcript_events(unit,launch,id,payload,position) VALUES(?1,?2,?3,?4,(SELECT coalesce(max(position)+1,0) FROM runtime_transcript_events WHERE unit=?1 AND launch=?2)) ON CONFLICT(unit,launch,id) DO UPDATE SET payload=excluded.payload WHERE payload<>excluded.payload",params![fence.unit,fence.launch,event.id,payload])? > 0;
            }
            if let Some(retain) = retain {
                for (position, id) in retain.iter().enumerate() {
                    changed |= transaction.execute("UPDATE runtime_transcript_events SET position=?1 WHERE unit=?2 AND launch=?3 AND id=?4 AND position<>?1",params![i64::try_from(position).map_err(|_|Error::StoreBusy)?,fence.unit,fence.launch,id])? > 0;
                }
                let ids = serde_json::to_string(&retain)?;
                changed |= transaction.execute("DELETE FROM runtime_transcript_events WHERE unit=?1 AND launch=?2 AND id NOT IN (SELECT value FROM json_each(?3))",params![fence.unit,fence.launch,ids])? > 0;
            }
            let (mut count, bytes): (u64,u64) = transaction.query_row("SELECT count(*),coalesce(sum(length(CAST(payload AS BLOB))),0) FROM runtime_transcript_events WHERE unit=?1 AND launch=?2",params![fence.unit,fence.launch],|row|Ok((unsigned(row,0)?,unsigned(row,1)?)))?;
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
            Ok(Reply::Committed { revision, changed })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtimes::TranscriptEvent;
    use crate::storage;
    fn database() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(storage::SCHEMA)?;
        db.execute_batch(crate::units::store::SCHEMA)?;
        db.execute_batch(crate::units::move_hooks::SCHEMA)?;
        db.execute_batch(crate::delivery::store::SCHEMA)?;
        db.execute_batch(SCHEMA)?;
        db.execute_batch(crate::notifications::SCHEMA)?;
        db.execute(
            "INSERT INTO meta VALUES(1,2,'local','generation',0,0,0,1000,0)",
            [],
        )?;
        db.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES('generation','operation','request',1000,'external:fixture','hash',x'7b7d','start','succeeded','confirmed',1,1000,1000,0)",[])?;
        db.execute("INSERT INTO units VALUES('unit','fixture','local','{}','launch','session','%1','live',NULL,2,1000,NULL,'operation')",[])?;
        db.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at) VALUES('launch','operation','unit','released',1000)",[])?;
        Ok(db)
    }
    #[test]
    fn first_input_projection_cannot_reopen_consumed_launch() -> Result<()> {
        let mut connection = database()?;
        crate::units::conversation::record_input(&connection, "launch")?;
        let mut observed = commit(0, "unused");
        if let Request::Commit {
            projection, events, ..
        } = &mut observed
        {
            projection.data["complete"] = json!(false);
            projection.data["first_input_ready"] = json!(true);
            events.clear();
        }
        apply(&mut connection, observed, 1000)?;
        assert_eq!(
            read(&connection, "unit")?.ok_or(Error::NotFound)?.data["first_input_ready"],
            false
        );
        Ok(())
    }

    #[test]
    fn bound_header_requires_complete_source_observation() -> Result<()> {
        for (complete, source, continuation, expected) in [
            (false, true, false, false),
            (true, false, false, false),
            (true, true, true, false),
            (true, true, false, true),
        ] {
            let mut connection = database()?;
            crate::units::conversation::initialize(&connection, "launch", 0, None)?;
            crate::units::conversation::record_source(&connection, "launch")?;
            let mut observed = commit(0, "unused");
            if let Request::Commit {
                projection, events, ..
            } = &mut observed
            {
                projection.data = json!({"complete":complete,"continuation":continuation,"first_input_ready":true,"observation":{"transcript":source.then_some("/fixture/native.jsonl")}});
                events.clear();
            }
            apply(&mut connection, observed, 1000)?;
            assert_eq!(
                read(&connection, "unit")?.ok_or(Error::NotFound)?.data["first_input_ready"],
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn observed_conversation_survives_transcript_reset_and_event_retention() -> Result<()> {
        let mut connection = database()?;
        let mut observed = commit(0, "manual user input");
        if let Request::Commit { events, .. } = &mut observed {
            events[0].kind = "user".into();
        }
        apply(&mut connection, observed, 1000)?;
        connection.execute("DELETE FROM events", [])?;
        let mut missing = commit(1, "unused");
        if let Request::Commit {
            projection,
            events,
            retain,
            reset,
        } = &mut missing
        {
            projection.data["complete"] = json!(false);
            projection.data["first_input_ready"] = json!(true);
            events.clear();
            *retain = Some(Vec::new());
            *reset = true;
        }
        apply(&mut connection, missing, 1001)?;
        let retained: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM unit_conversation_transcripts WHERE launch='launch') AND EXISTS(SELECT 1 FROM unit_conversation_inputs WHERE launch='launch')", [], |row| row.get(0))?;
        assert!(retained);
        assert_eq!(
            read(&connection, "unit")?.ok_or(Error::NotFound)?.data["first_input_ready"],
            false
        );
        Ok(())
    }
    #[test]
    fn identical_commit_proofs_survive_retention_and_reject_changed_fences() -> Result<()> {
        let mut connection = database()?;
        let mut cache = CommitCache::default();
        assert!(matches!(
            cache.apply(&mut connection, commit(0, "same"), 1000)?,
            Reply::Committed {
                revision: 1,
                changed: true
            }
        ));
        assert!(matches!(
            cache.apply(&mut connection, commit(1, "same"), 1001)?,
            Reply::Committed {
                revision: 1,
                changed: false
            }
        ));
        let before = connection.total_changes();
        assert!(matches!(
            cache.apply(&mut connection, commit(1, "same"), 1002)?,
            Reply::Committed {
                revision: 1,
                changed: false
            }
        ));
        assert_eq!(cache.hits, 1);
        assert_eq!(connection.total_changes(), before);
        let mut notification = commit(1, "same");
        if let Request::Commit { projection, .. } = &mut notification {
            projection.data["notification_event"] = Value::Null;
        }
        assert!(matches!(
            cache.apply(&mut connection, notification, 1002)?,
            Reply::Committed { changed: false, .. }
        ));
        assert_eq!(cache.hits, 1);
        connection.execute("UPDATE meta SET clock_floor=1003 WHERE singleton=1", [])?;
        connection.execute("DELETE FROM events", [])?;
        cache.maintenance(before, connection.total_changes());
        assert!(matches!(
            cache.apply(&mut connection, commit(1, "same"), 1003)?,
            Reply::Committed {
                revision: 1,
                changed: false
            }
        ));
        assert_eq!(cache.hits, 2);
        assert!(matches!(
            cache.apply(&mut connection, commit(1, "changed"), 1004)?,
            Reply::Committed {
                revision: 2,
                changed: true
            }
        ));
        assert!(matches!(
            cache.apply(&mut connection, commit(1, "same"), 1005),
            Err(Error::RevisionChanged)
        ));
        connection.execute("UPDATE units SET revision=3 WHERE id='unit'", [])?;
        assert!(matches!(
            cache.apply(&mut connection, commit(2, "changed"), 1006),
            Err(Error::RevisionChanged)
        ));
        assert_eq!(cache.hits, 2);
        Ok(())
    }

    #[test]
    fn policy_presence_tracks_new_and_removed_work() -> Result<()> {
        let mut connection = database()?;
        let presence = || Request::Policy(super::super::policy::Request::Presence);
        assert!(matches!(
            apply(&mut connection, presence(), 1000)?,
            Reply::Policy(super::super::policy::Reply::Presence(false))
        ));
        connection.execute(
            "INSERT INTO runtime_pending_policy(unit,payload) VALUES('unit','{}')",
            [],
        )?;
        assert!(matches!(
            apply(&mut connection, presence(), 1000)?,
            Reply::Policy(super::super::policy::Reply::Presence(true))
        ));
        connection.execute("DELETE FROM runtime_pending_policy WHERE unit='unit'", [])?;
        assert!(matches!(
            apply(&mut connection, presence(), 1000)?,
            Reply::Policy(super::super::policy::Reply::Presence(false))
        ));
        Ok(())
    }

    fn commit(revision: u64, text: &str) -> Request {
        Request::Commit {
            projection: Box::new(Projection {
                fence: Fence {
                    unit: "unit".into(),
                    launch: "launch".into(),
                    session: Some("session".into()),
                    unit_revision: 2,
                    revision,
                },
                runtime: "fixture".into(),
                data: json!({"complete":true}),
            }),
            events: vec![TranscriptEvent {
                id: "event".into(),
                ts: 1.0,
                kind: "assistant".into(),
                text: text.into(),
                truncated: false,
                model: None,
                tool: None,
                attachments: None,
            }],
            retain: Some(vec!["event".into()]),
            reset: false,
        }
    }
    #[test]
    fn replay_is_idempotent_and_rewrite_is_atomic() -> Result<()> {
        let mut db = database()?;
        assert!(matches!(
            apply(&mut db, commit(0, "original"), 1000)?,
            Reply::Committed {
                revision: 1,
                changed: true
            }
        ));
        let count: i64 = db.query_row("SELECT count(*) FROM events", [], |row| row.get(0))?;
        let changes = db.total_changes();
        assert!(matches!(
            apply(&mut db, commit(1, "original"), 1001)?,
            Reply::Committed {
                revision: 1,
                changed: false
            }
        ));
        assert_eq!(db.total_changes(), changes);
        assert_eq!(
            db.query_row("SELECT count(*) FROM events", [], |row| row
                .get::<_, i64>(0))?,
            count
        );
        assert!(matches!(
            apply(&mut db, commit(1, "rewritten"), 1002)?,
            Reply::Committed {
                revision: 2,
                changed: true
            }
        ));
        let Reply::Events(events) = apply(
            &mut db,
            Request::Events {
                unit: "unit".into(),
                launch: "launch".into(),
            },
            1003,
        )?
        else {
            return Err(Error::Closed);
        };
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["text"], "rewritten");
        Ok(())
    }
    #[test]
    fn equal_timestamps_preserve_source_order_across_reconciliation() -> Result<()> {
        let mut db = database()?;
        let mut request = commit(0, "first");
        if let Request::Commit { events, retain, .. } = &mut request {
            events[0].id = "z-first".into();
            let mut second = events[0].clone();
            second.id = "a-second".into();
            second.text = "second".into();
            events.push(second);
            *retain = Some(vec!["z-first".into(), "a-second".into()]);
        }
        apply(&mut db, request, 1000)?;
        let read = || Request::Events {
            unit: "unit".into(),
            launch: "launch".into(),
        };
        let Reply::Events(events) = apply(&mut db, read(), 1001)? else {
            return Err(Error::Closed);
        };
        assert_eq!(events[0]["id"], "z-first");
        assert_eq!(events[1]["id"], "a-second");
        let mut reordered = commit(1, "");
        if let Request::Commit { events, retain, .. } = &mut reordered {
            events.clear();
            *retain = Some(vec!["a-second".into(), "z-first".into()]);
        }
        apply(&mut db, reordered, 1002)?;
        let Reply::Events(events) = apply(&mut db, read(), 1003)? else {
            return Err(Error::Closed);
        };
        assert_eq!(events[0]["id"], "a-second");
        assert_eq!(events[1]["id"], "z-first");
        Ok(())
    }

    #[test]
    fn reopen_replay_then_append_keeps_exact_native_events() -> Result<()> {
        let root = std::env::temp_dir().join(format!("as-observation-{}", random_hex(16)?));
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            let mut initial = database()?;
            apply(&mut initial, commit(0, "before restart"), 1000)?;
            let path = root.join("observations.sqlite3");
            let mut destination = Connection::open(&path)?;
            {
                let backup = rusqlite::backup::Backup::new(&initial, &mut destination)?;
                backup.run_to_completion(100, std::time::Duration::from_millis(1), None)?;
            }
            drop(destination);
            drop(initial);
            let mut reopened = Connection::open(path)?;
            assert!(matches!(
                apply(&mut reopened, commit(1, "before restart"), 1001)?,
                Reply::Committed { changed: false, .. }
            ));
            let mut next = commit(1, "before restart");
            if let Request::Commit { events, retain, .. } = &mut next {
                events.push(TranscriptEvent {
                    id: "later".into(),
                    ts: 2.0,
                    kind: "assistant".into(),
                    text: "after restart".into(),
                    truncated: false,
                    model: None,
                    tool: None,
                    attachments: None,
                });
                *retain = Some(vec!["event".into(), "later".into()]);
            }
            apply(&mut reopened, next, 1002)?;
            let Reply::Events(events) = apply(
                &mut reopened,
                Request::Events {
                    unit: "unit".into(),
                    launch: "launch".into(),
                },
                1003,
            )?
            else {
                return Err(Error::Closed);
            };
            assert_eq!(events.len(), 2);
            assert_eq!(events[0]["text"], "before restart");
            assert_eq!(events[1]["text"], "after restart");
            Ok(())
        })();
        std::fs::remove_dir_all(root)?;
        result
    }

    fn batch(
        revision: u64,
        prefix: &str,
        start: usize,
        count: usize,
        bytes: usize,
        reset: bool,
        complete: bool,
    ) -> Request {
        let mut request = commit(revision, "");
        if let Request::Commit {
            projection,
            events,
            retain,
            reset: clear,
        } = &mut request
        {
            *clear = reset;
            projection.data = json!({"complete":complete,"reconciliation":!complete});
            let template = events[0].clone();
            *events = (start..start + count)
                .map(|index| {
                    let mut event = template.clone();
                    event.id = format!("{prefix}-{index}");
                    event.text = "x".repeat(bytes);
                    event
                })
                .collect();
            *retain = complete.then(|| (0..800).map(|index| format!("{prefix}-{index}")).collect());
        }
        request
    }

    #[test]
    fn reset_replay_discards_obsolete_events_before_enforcing_both_bounds() -> Result<()> {
        for bytes in [1, 4500] {
            let mut db = database()?;
            apply(&mut db, batch(0, "old", 0, 800, bytes, false, true), 1000)?;
            apply(&mut db, batch(1, "new", 0, 300, bytes, true, false), 1001)?;
            let saved = read(&db, "unit")?.ok_or(Error::Closed)?;
            assert_eq!(saved.data["complete"], false);
            let count: i64 = db.query_row(
                "SELECT count(*) FROM runtime_transcript_events",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 300);
            apply(&mut db, batch(2, "new", 300, 500, bytes, false, true), 1002)?;
            let count: i64 = db.query_row(
                "SELECT count(*) FROM runtime_transcript_events WHERE id LIKE 'new-%'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 800);
            assert_eq!(
                read(&db, "unit")?.ok_or(Error::Closed)?.data["complete"],
                true
            );
        }
        Ok(())
    }

    #[test]
    fn full_bounded_snapshot_has_admission_space_for_projection_and_ids() -> Result<()> {
        let mut request = batch(0, "new", 0, 800, 1, false, true);
        if let Request::Commit { events, .. } = &mut request {
            let used = events.iter().try_fold(0usize, |total, event| {
                serde_json::to_vec(event).map(|bytes| total + bytes.len())
            })?;
            let extra = 4 * 1024 * 1024 - 128 - used;
            for (index, event) in events.iter_mut().enumerate() {
                event
                    .text
                    .push_str(&"x".repeat(extra / 800 + usize::from(index < extra % 800)));
            }
        }
        assert!(request.bytes()? > 4 * 1024 * 1024);
        let mut db = database()?;
        apply(&mut db, request, 1000)?;
        assert_eq!(
            read(&db, "unit")?.ok_or(Error::Closed)?.data["complete"],
            true
        );
        let bytes: i64 = db.query_row(
            "SELECT sum(length(CAST(payload AS BLOB))) FROM runtime_transcript_events",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(bytes, 4 * 1024 * 1024 - 128);
        Ok(())
    }

    #[test]
    fn exhausted_store_commits_degraded_visibility_instead_of_stale_completeness() -> Result<()> {
        for bytes in [1, 4500] {
            let mut db = database()?;
            apply(&mut db, batch(0, "old", 0, 800, bytes, false, true), 1000)?;
            apply(&mut db, batch(1, "new", 0, 300, bytes, false, false), 1001)?;
            let saved = read(&db, "unit")?.ok_or(Error::Closed)?;
            assert_eq!(saved.data["complete"], false);
            assert_eq!(saved.data["reconciliation"], true);
            assert_eq!(saved.data["diagnostic"], "transcript store bound reached");
            let count: i64 = db.query_row(
                "SELECT count(*) FROM runtime_transcript_events",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 0);
        }
        Ok(())
    }

    #[test]
    fn launch_session_and_both_revisions_fence_every_write() -> Result<()> {
        let mut db = database()?;
        apply(&mut db, commit(0, "original"), 1000)?;
        for field in ["launch", "session", "unit", "revision", "unit_revision"] {
            let mut request = commit(1, "must not commit");
            let Request::Commit { projection, .. } = &mut request else {
                return Err(Error::Closed);
            };
            match field {
                "launch" => projection.fence.launch = "other".into(),
                "session" => projection.fence.session = Some("other".into()),
                "unit" => projection.fence.unit = "other".into(),
                "revision" => projection.fence.revision = 0,
                _ => projection.fence.unit_revision = 1,
            }
            assert!(matches!(
                apply(&mut db, request, 1001),
                Err(Error::RevisionChanged)
            ));
        }
        let Reply::Events(events) = apply(
            &mut db,
            Request::Events {
                unit: "unit".into(),
                launch: "launch".into(),
            },
            1002,
        )?
        else {
            return Err(Error::Closed);
        };
        assert_eq!(events[0]["text"], "original");
        Ok(())
    }
}
