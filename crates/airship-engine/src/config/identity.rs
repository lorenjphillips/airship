use crate::{
    operations::random_hex,
    storage::{self, db},
};
use rusqlite::{Transaction, params};
use serde_json::{Value, json};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS controller_tag_intents(unit TEXT PRIMARY KEY,pane TEXT NOT NULL,name TEXT NOT NULL,launch TEXT NOT NULL,host TEXT NOT NULL,phase TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS config_identity_intents(operation TEXT PRIMARY KEY,old_host TEXT NOT NULL,new_host TEXT NOT NULL);
";

pub(crate) fn rename_document(
    raw: &mut Value,
    id: &str,
) -> Result<(), airship_protocol::public::ErrorRecord> {
    if !super::valid_id(id) || id == "local" {
        return Err(super::document::error(
            "invalid_value",
            "invalid controller identity",
        ));
    }
    if raw["self"].as_str().unwrap_or("local") != "local" {
        return Ok(());
    }
    if raw["hosts"].get(id).is_some() {
        return Err(super::document::error(
            "already_exists",
            "controller identity collides with inventory",
        ));
    }
    if raw["hosts"].is_null() {
        raw["hosts"] = json!({});
    }
    let hosts = raw["hosts"]
        .as_object_mut()
        .ok_or_else(|| super::document::error("config_invalid", "invalid hosts"))?;
    let entry = hosts.remove("local").unwrap_or(json!({}));
    hosts.insert(id.into(), entry);
    raw["self"] = json!(id);
    Ok(())
}

fn target(value: &mut Value, old: &str, new: &str) {
    if let Some(text) = value.as_str() {
        if let Some(suffix) = text.strip_prefix(&format!("{old}:")) {
            *value = json!(format!("{new}:{suffix}"));
        }
    }
}
fn tags(value: &mut Value, old: &str, new: &str) {
    for key in ["host", "controller", "airship_host"] {
        if value[key] == old {
            value[key] = json!(new);
        }
    }
}
fn spec(value: &mut Value, old: &str, new: &str) {
    target(&mut value["parent"], old, new);
    if value["tags"].is_object() {
        tags(&mut value["tags"], old, new);
    }
    if value["launch"]["env"]["AIRSHIP_HOST"] == old {
        value["launch"]["env"]["AIRSHIP_HOST"] = json!(new);
    }
}

pub(crate) fn apply(
    transaction: &Transaction<'_>,
    old: &str,
    new: &str,
    now: u64,
) -> storage::Result<()> {
    let current: String = transaction.query_row(
        "SELECT host_identity FROM meta WHERE singleton=1",
        [],
        |r| r.get(0),
    )?;
    if current == new {
        return Ok(());
    }
    if current != old || old != "local" || !super::valid_id(new) || new == old {
        return Err(storage::Error::RevisionChanged);
    }
    let rows = transaction
        .prepare("SELECT id,spec FROM units WHERE host=?1")?
        .query_map([old], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, bytes) in rows {
        let mut value: Value = serde_json::from_str(&bytes)?;
        spec(&mut value, old, new);
        transaction.execute(
            "UPDATE units SET host=?2,spec=?3,revision=revision+1 WHERE id=?1",
            params![id, new, value.to_string()],
        )?;
    }
    let rows = transaction
        .prepare("SELECT id,tags FROM unit_history WHERE host=?1")?
        .query_map([old], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, bytes) in rows {
        let mut value: Value = serde_json::from_str(&bytes)?;
        if value.is_object() {
            tags(&mut value, old, new);
        }
        transaction.execute(
            "UPDATE unit_history SET host=?2,tags=?3 WHERE id=?1",
            params![id, new, value.to_string()],
        )?;
    }
    for (table, key, column) in [
        ("unit_jobs", "operation", "spec"),
        ("unit_launch_specs", "launch", "spec"),
    ] {
        let rows = transaction
            .prepare(&format!("SELECT {key},{column} FROM {table}"))?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, bytes) in rows {
            let mut value: Value = serde_json::from_str(&bytes)?;
            spec(&mut value, old, new);
            transaction.execute(
                &format!("UPDATE {table} SET {column}=?2 WHERE {key}=?1"),
                params![id, value.to_string()],
            )?;
        }
    }
    let rows = transaction
        .prepare("SELECT id,asker FROM decisions WHERE host=?1")?
        .query_map([old], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, bytes) in rows {
        let mut value: Value = serde_json::from_str(&bytes)?;
        if value["caller_host"] == old {
            value["caller_host"] = json!(new);
        }
        for key in ["unit", "via_unit"] {
            target(&mut value[key], old, new);
        }
        transaction.execute(
            "UPDATE decisions SET host=?2,asker=?3,revision=revision+1 WHERE id=?1",
            params![id, new, value.to_string()],
        )?;
    }
    let pending = transaction.prepare("SELECT p.unit,p.payload,u.revision FROM runtime_pending_policy p JOIN units u ON u.id=p.unit")?.query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,crate::storage::unsigned(r,2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for (unit, bytes, revision) in pending {
        let mut value: Value = serde_json::from_str(&bytes)?;
        spec(&mut value["spec"], old, new);
        value["fence"]["unit_revision"] = json!(revision);
        if let Some(principal) = value["principal"]
            .as_str()
            .and_then(|s| s.strip_prefix(&format!("external:{old}:")))
        {
            value["principal"] = json!(format!("external:{new}:{principal}"));
        }
        transaction.execute(
            "UPDATE runtime_pending_policy SET payload=?2 WHERE unit=?1",
            params![unit, value.to_string()],
        )?;
    }
    let old_prefix = format!("external:{old}:");
    let new_prefix = format!("external:{new}:");
    transaction.execute("UPDATE operations SET principal_key=?2||substr(principal_key,length(?1)+1) WHERE substr(principal_key,1,length(?1))=?1", params![old_prefix,new_prefix])?;
    transaction.execute("INSERT INTO controller_tag_intents SELECT id,pane,name,launch_id,?1,'intent' FROM units WHERE host=?1 AND pane IS NOT NULL AND closed IS NULL ON CONFLICT(unit) DO UPDATE SET pane=excluded.pane,name=excluded.name,launch=excluded.launch,host=excluded.host,phase='intent'", params![new])?;
    transaction.execute("UPDATE meta SET host_identity=?1 WHERE singleton=1", [new])?;
    let rotation:bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='controller_transport_rename')",[],|r|r.get(0))?;
    if rotation {
        transaction.execute("UPDATE controller_transport_rename SET phase='committed' WHERE old_host=?1 AND new_host=?2 AND phase='activated'",params![old,new])?;
    }

    transaction.execute("DELETE FROM config_host_push WHERE host=?1", [old])?;
    transaction.execute(
        "UPDATE permission_state SET host=?2 WHERE host=?1",
        params![old, new],
    )?;
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'config.controller_renamed',?2,1,'public',?3,?4)", params![random_hex(16)?,new,json!({"from":old,"to":new,"unit_ids_preserved":true,"launch_roots_preserved":true}).to_string(),db(now)?])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn controller_rename_preserves_ids_sessions_roots_and_decision_text() -> storage::Result<()> {
        let mut connection = rusqlite::Connection::open_in_memory()?;
        for schema in [
            crate::storage::SCHEMA,
            crate::units::store::SCHEMA,
            crate::observations::store::SCHEMA,
            crate::config::write::SCHEMA,
            crate::config::permissions::SCHEMA,
            SCHEMA,
        ] {
            connection.execute_batch(schema)?;
        }
        connection.execute(
            "INSERT INTO meta VALUES(1,2,'local','generation',0,0,1,1000,0)",
            [],
        )?;
        connection.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES('generation','operation','request',1000,'external:local:fixture','hash','start','succeeded','confirmed',1,1000,1000,0)", [])?;
        connection.execute("INSERT INTO units VALUES('stable-unit','fixture','local',?1,'launch','session','%1','live',NULL,2,1000,NULL,'operation')", [json!({"parent":"local:parent","tags":{"host":"local","note":"local text"},"launch":{"env":{"AIRSHIP_HOST":"local"}}}).to_string()])?;
        connection.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at) VALUES('launch','operation','stable-unit','released',1000)", [])?;
        connection.execute("INSERT INTO unit_history VALUES('history','stable-unit','launch','fixture','local','fixture','fixture','/fixture','session',1000,1001,NULL,'{}')", [])?;
        connection.execute("INSERT INTO launch_roots VALUES('launch','stable-unit',1,'ticks:1','boot',1000,1000,'[]',1000)", [])?;
        connection.execute("INSERT INTO decisions(id,host,asker_key,asker_kind,asker,question,recommendation,options,context,status,revision,created_at,updated_at,delivery) VALUES('decision','local','label:fixture','external',?1,'keep local: words','recommendation','[]','context','open',1,1000,1000,'poll')", [json!({"kind":"external","label":"fixture","caller_host":"local","via_unit":"local:fixture"}).to_string()])?;
        let transaction = connection.transaction()?;
        apply(&transaction, "local", "box-a", 1002)?;
        transaction.commit()?;
        assert_eq!(
            connection.query_row("SELECT host_identity FROM meta", [], |r| r
                .get::<_, String>(0))?,
            "box-a"
        );
        assert_eq!(
            connection.query_row("SELECT unit_id FROM launch_roots", [], |r| r
                .get::<_, String>(0))?,
            "stable-unit"
        );
        assert_eq!(
            connection.query_row("SELECT session_id FROM unit_history", [], |r| r
                .get::<_, String>(0))?,
            "session"
        );
        assert_eq!(
            connection.query_row("SELECT host FROM unit_history", [], |r| r
                .get::<_, String>(0))?,
            "box-a"
        );
        assert_eq!(
            connection.query_row("SELECT question FROM decisions", [], |r| r
                .get::<_, String>(0))?,
            "keep local: words"
        );
        let asker: Value = serde_json::from_str(&connection.query_row(
            "SELECT asker FROM decisions",
            [],
            |r| r.get::<_, String>(0),
        )?)?;
        assert_eq!(asker["caller_host"], "box-a");
        assert_eq!(asker["via_unit"], "box-a:fixture");
        let transaction = connection.transaction()?;
        apply(&transaction, "local", "box-a", 1003)?;
        transaction.commit()?;
        assert_eq!(
            connection.query_row(
                "SELECT count(*) FROM events WHERE kind='config.controller_renamed'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            1
        );
        Ok(())
    }
}
