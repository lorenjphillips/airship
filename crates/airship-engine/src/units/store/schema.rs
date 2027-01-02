use super::*;

pub(crate) fn initialize(connection: &Connection) -> Result<()> {
    let install: bool = connection.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE tbl_name='unit_stop_pids' AND name='stop_pid_null')",
        [],
        |row| row.get(0),
    )?;
    connection.execute_batch(SCHEMA)?;
    locations::install(connection)?;
    activity::install(connection)?;
    if install {
        connection.execute_batch(
            "DELETE FROM unit_stop_pids;
            INSERT INTO unit_stop_pids SELECT DISTINCT launch,-1 FROM unit_stop_evidence;",
        )?;
    } else {
        connection.execute_batch(
            "DELETE FROM unit_stop_pids WHERE NOT EXISTS
             (SELECT 1 FROM unit_stop_evidence WHERE launch IS unit_stop_pids.launch)",
        )?;
    }
    let mut select = connection.prepare(
        "WITH pending AS MATERIALIZED (SELECT DISTINCT launch FROM unit_stop_pids WHERE pid=-1)
         SELECT e.launch,e.payload FROM pending p CROSS JOIN unit_stop_evidence e ON e.launch IS p.launch",
    )?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        if let (Ok(launch), Ok(payload)) = (row.get_ref(0)?.as_str(), row.get_ref(1)?.as_str()) {
            index_stop(connection, launch, payload)?;
        }
    }
    Ok(())
}

pub(super) fn index_stop(connection: &Connection, launch: &str, payload: &str) -> Result<()> {
    if let Ok(members) = serde_json::from_str::<Vec<launch::SavedStopMember>>(payload) {
        connection
            .prepare_cached("DELETE FROM unit_stop_pids WHERE launch=?1")?
            .execute([launch])?;
        let mut insert = connection.prepare_cached("INSERT INTO unit_stop_pids VALUES(?1,?2)")?;
        for member in members {
            insert.execute(params![launch, member.root.pid])?;
        }
    }
    Ok(())
}

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS conversation_titles(unit TEXT NOT NULL,key TEXT NOT NULL,manual TEXT,runtime TEXT,generated TEXT,local TEXT,first_user TEXT,first_reply TEXT,attempts INTEGER NOT NULL DEFAULT 0,next_at INTEGER NOT NULL DEFAULT 0,epoch INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(unit,key));
UPDATE conversation_titles SET first_user=NULL,first_reply=NULL,attempts=2;
CREATE INDEX IF NOT EXISTS conversation_title_rate ON conversation_titles(next_at);
CREATE TABLE IF NOT EXISTS title_settings(id INTEGER PRIMARY KEY,mode TEXT NOT NULL);
INSERT OR IGNORE INTO title_settings VALUES(1,'local');
CREATE TABLE IF NOT EXISTS completion_forwarding(id INTEGER PRIMARY KEY,since INTEGER NOT NULL);
INSERT OR IGNORE INTO completion_forwarding VALUES(1,unixepoch()-3600);
CREATE TABLE IF NOT EXISTS unit_session_work(operation TEXT PRIMARY KEY REFERENCES operations(id),payload TEXT NOT NULL,phase TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_session_state(unit TEXT PRIMARY KEY REFERENCES units(id),payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_session_intents(operation TEXT PRIMARY KEY REFERENCES operations(id),unit TEXT NOT NULL,revision INTEGER NOT NULL,action TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_job_origins(operation TEXT PRIMARY KEY REFERENCES operations(id),phase TEXT NOT NULL,prior_operation TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_session_bindings(launch TEXT PRIMARY KEY REFERENCES unit_launches(id),session TEXT NOT NULL,evidence TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_conversation_generations(unit TEXT PRIMARY KEY REFERENCES units(id),revision INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS unit_conversation_facts(launch TEXT NOT NULL REFERENCES unit_launches(id),revision INTEGER NOT NULL,cleared INTEGER NOT NULL,input_seen INTEGER NOT NULL,history_seen INTEGER NOT NULL,source_bound INTEGER NOT NULL,PRIMARY KEY(launch,revision));
CREATE INDEX IF NOT EXISTS unit_conversation_events ON events(entity_id,kind,revision);
CREATE TABLE IF NOT EXISTS unit_conversation_transcripts(launch TEXT PRIMARY KEY REFERENCES unit_launches(id));
CREATE TABLE IF NOT EXISTS unit_conversation_inputs(launch TEXT PRIMARY KEY REFERENCES unit_launches(id));
CREATE TABLE IF NOT EXISTS unit_fresh_launches(launch TEXT PRIMARY KEY REFERENCES unit_launches(id));
CREATE TABLE IF NOT EXISTS unit_launch_specs(launch TEXT PRIMARY KEY REFERENCES unit_launches(id),spec TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS runner_steps(unit TEXT NOT NULL REFERENCES units(id),key TEXT NOT NULL,revision INTEGER NOT NULL,launch TEXT NOT NULL REFERENCES unit_launches(id),unfinished INTEGER NOT NULL,payload TEXT NOT NULL,created_at INTEGER NOT NULL,PRIMARY KEY(unit,key,revision));
CREATE TABLE IF NOT EXISTS unit_stop_evidence(launch TEXT PRIMARY KEY REFERENCES unit_launches(id),payload TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS launch_roots_pid ON launch_roots(pid);
CREATE INDEX IF NOT EXISTS invalid_root ON launch_roots(launch_id) WHERE launch_id IS NULL OR typeof(pid)<>'integer' OR pid NOT BETWEEN 0 AND 4294967295;
CREATE INDEX IF NOT EXISTS stop_evidence_null ON unit_stop_evidence(launch) WHERE launch IS NULL;
CREATE TABLE IF NOT EXISTS unit_stop_pids(launch TEXT,pid INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS stop_pid ON unit_stop_pids(pid);
CREATE INDEX IF NOT EXISTS stop_launch ON unit_stop_pids(launch);
CREATE INDEX IF NOT EXISTS stop_pid_null ON unit_stop_pids(launch) WHERE launch IS NULL;
DROP TRIGGER IF EXISTS stop_pid_insert;
DROP TRIGGER IF EXISTS stop_pid_update;
DROP TRIGGER IF EXISTS stop_pid_delete;
CREATE TRIGGER IF NOT EXISTS stop_evidence_insert AFTER INSERT ON unit_stop_evidence BEGIN
 DELETE FROM unit_stop_pids WHERE launch IS NEW.launch;
 INSERT INTO unit_stop_pids VALUES(NEW.launch,-1);
END;
DROP TRIGGER IF EXISTS stop_evidence_update;
CREATE TRIGGER stop_evidence_update AFTER UPDATE ON unit_stop_evidence BEGIN
 DELETE FROM unit_stop_pids WHERE launch IS NEW.launch OR
  (launch IS OLD.launch AND NOT EXISTS(SELECT 1 FROM unit_stop_evidence WHERE launch IS OLD.launch));
 INSERT INTO unit_stop_pids VALUES(NEW.launch,-1);
END;
DROP TRIGGER IF EXISTS stop_evidence_delete;
CREATE TRIGGER stop_evidence_delete AFTER DELETE ON unit_stop_evidence BEGIN
 DELETE FROM unit_stop_pids WHERE launch IS OLD.launch AND NOT EXISTS(SELECT 1 FROM unit_stop_evidence WHERE launch IS OLD.launch);
END;
CREATE TABLE IF NOT EXISTS unit_jobs(operation TEXT PRIMARY KEY REFERENCES operations(id),unit TEXT NOT NULL,command TEXT NOT NULL,launch TEXT NOT NULL,spec TEXT NOT NULL,phase TEXT NOT NULL); CREATE INDEX IF NOT EXISTS unit_jobs_launch ON unit_jobs(launch);
CREATE INDEX IF NOT EXISTS unit_jobs_unfinished ON unit_jobs(operation) WHERE phase NOT IN ('finished','cancelled');
CREATE TABLE IF NOT EXISTS units(id TEXT PRIMARY KEY,name TEXT NOT NULL,host TEXT NOT NULL,spec TEXT NOT NULL,launch_id TEXT NOT NULL,session_id TEXT,pane TEXT,phase TEXT NOT NULL,diagnostic TEXT,revision INTEGER NOT NULL,started INTEGER NOT NULL,closed INTEGER,operation_id TEXT NOT NULL);
CREATE TRIGGER IF NOT EXISTS prune_provisional_titles AFTER UPDATE ON units BEGIN
 DELETE FROM conversation_titles WHERE unit=NEW.id AND key LIKE 'launch:%' AND (NEW.closed IS NOT NULL OR key NOT LIKE 'launch:'||NEW.launch_id||':%');
END;
CREATE TRIGGER IF NOT EXISTS delete_provisional_titles AFTER DELETE ON units BEGIN
 DELETE FROM conversation_titles WHERE unit=OLD.id AND key LIKE 'launch:%';
END;
CREATE UNIQUE INDEX IF NOT EXISTS units_active_name ON units(name) WHERE closed IS NULL;
CREATE TABLE IF NOT EXISTS unit_launches(id TEXT PRIMARY KEY,operation_id TEXT NOT NULL REFERENCES operations(id),unit_id TEXT NOT NULL REFERENCES units(id),previous TEXT,phase TEXT NOT NULL,client_pid INTEGER,client_start TEXT,client_boot TEXT,client_uid INTEGER,root_launch TEXT REFERENCES launch_roots(launch_id),created_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS unit_launches_unit ON unit_launches(unit_id);
CREATE TABLE IF NOT EXISTS unit_history_details(launch TEXT PRIMARY KEY REFERENCES unit_launches(id),payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_outcomes(launch TEXT PRIMARY KEY REFERENCES unit_launches(id),payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_history(id TEXT PRIMARY KEY,unit_id TEXT NOT NULL REFERENCES units(id),launch_id TEXT NOT NULL REFERENCES unit_launches(id),name TEXT NOT NULL,host TEXT NOT NULL,role TEXT NOT NULL,runtime TEXT NOT NULL,cwd TEXT NOT NULL,session_id TEXT,started INTEGER NOT NULL,closed INTEGER NOT NULL,model TEXT,tags TEXT NOT NULL,UNIQUE(unit_id,launch_id));
CREATE INDEX IF NOT EXISTS unit_history_recent ON unit_history(closed DESC,id DESC);
CREATE INDEX IF NOT EXISTS unit_history_name ON unit_history(name,closed DESC,id DESC);
CREATE INDEX IF NOT EXISTS unit_history_launch ON unit_history(launch_id);
CREATE INDEX IF NOT EXISTS units_name ON units(name,closed);
CREATE INDEX IF NOT EXISTS units_closed_panes ON units(name) WHERE closed IS NOT NULL AND pane IS NOT NULL;
CREATE INDEX IF NOT EXISTS units_closed_lanes ON units(name,closed DESC,id DESC)
 WHERE closed IS NOT NULL AND json_valid(spec) AND json_extract(spec,'$.role')='lane' AND coalesce(diagnostic,'') NOT GLOB 'moved to *';
DROP INDEX IF EXISTS units_fetches;
CREATE INDEX IF NOT EXISTS units_owner_fetches ON units(
 json_extract(spec,'$.parent'),json_extract(spec,'$.runner.specification.framework'),
 json_extract(spec,'$.runner.specification.role'),json_extract(spec,'$.worktree.common_identity'),
 json_extract(spec,'$.worktree.default_fetch_started'))
 WHERE closed IS NOT NULL AND json_valid(spec) AND json_extract(spec,'$.role')='lane'
 AND json_extract(spec,'$.worktree.detach')=1 AND json_extract(spec,'$.runner.failure') IS NULL
 AND json_extract(spec,'$.runner.specification.base')=json_extract(spec,'$.worktree.base')
 AND json_extract(spec,'$.worktree.default_fetch_started')<=started;
DROP INDEX IF EXISTS units_closed_branches;
CREATE INDEX IF NOT EXISTS units_owner_branches ON units(json_extract(spec,'$.parent'),closed DESC,name,id)
 WHERE closed IS NOT NULL AND json_valid(spec) AND json_extract(spec,'$.role')='lane'
 AND (json_extract(spec,'$.worktree') IS NOT NULL OR json_type(spec,'$.runner.specification.worktree.branch')='text')
 AND coalesce(json_extract(spec,'$.worktree.detach'),0)=0;
CREATE INDEX IF NOT EXISTS units_aliases ON unit_session_state(unit)
 WHERE json_valid(payload) AND json_extract(payload,'$.alias_launches') <> '{}';
DROP INDEX IF EXISTS units_closed_owner;
CREATE INDEX IF NOT EXISTS units_worktree ON units(
 coalesce(json_extract(spec,'$.worktree.path'),json_extract(spec,'$.runner.specification.worktree.path')),
 closed IS NULL DESC,closed DESC,name,id) WHERE json_valid(spec);
CREATE INDEX IF NOT EXISTS units_project ON units(json_extract(spec,'$.cwd'),started DESC,name,id)
 WHERE json_valid(spec) AND json_extract(spec,'$.worktree') IS NULL AND json_extract(spec,'$.runner') IS NULL;
CREATE INDEX IF NOT EXISTS units_cwd ON units(json_extract(spec,'$.cwd'),started DESC,name,id) WHERE json_valid(spec);
CREATE INDEX IF NOT EXISTS units_launch_cwd ON units(json_extract(spec,'$.launch.cwd'),started DESC,name,id) WHERE json_valid(spec);
DROP INDEX IF EXISTS units_env;
CREATE INDEX IF NOT EXISTS units_operation ON units(operation_id,name,id);
CREATE TABLE IF NOT EXISTS unit_reservations(unit_id TEXT PRIMARY KEY REFERENCES units(id),created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS launch_recents(cwd TEXT PRIMARY KEY,runtime TEXT NOT NULL,account TEXT NOT NULL,model TEXT,effort TEXT,uses INTEGER NOT NULL,last_used INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS launch_requests(request TEXT PRIMARY KEY,operation TEXT NOT NULL,created_at INTEGER NOT NULL);
INSERT OR IGNORE INTO unit_conversation_generations SELECT l.unit_id,1 FROM unit_session_bindings b JOIN unit_launches l ON l.id=b.launch WHERE b.evidence='\"ClearingHook\"' GROUP BY l.unit_id;
";
