pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS conversation_titles(unit TEXT NOT NULL,key TEXT NOT NULL,manual TEXT,runtime TEXT,generated TEXT,local TEXT,first_user TEXT,first_reply TEXT,attempts INTEGER NOT NULL DEFAULT 0,next_at INTEGER NOT NULL DEFAULT 0,epoch INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(unit,key));
UPDATE conversation_titles SET first_user=NULL,first_reply=NULL,attempts=2;
CREATE INDEX IF NOT EXISTS conversation_title_rate ON conversation_titles(next_at);
CREATE TABLE IF NOT EXISTS title_settings(id INTEGER PRIMARY KEY,mode TEXT NOT NULL);
INSERT OR IGNORE INTO title_settings VALUES(1,'local');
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
CREATE TABLE IF NOT EXISTS unit_jobs(operation TEXT PRIMARY KEY REFERENCES operations(id),unit TEXT NOT NULL,command TEXT NOT NULL,launch TEXT NOT NULL,spec TEXT NOT NULL,phase TEXT NOT NULL); CREATE INDEX IF NOT EXISTS unit_jobs_launch ON unit_jobs(launch);
CREATE TABLE IF NOT EXISTS units(id TEXT PRIMARY KEY,name TEXT NOT NULL,host TEXT NOT NULL,spec TEXT NOT NULL,launch_id TEXT NOT NULL,session_id TEXT,pane TEXT,phase TEXT NOT NULL,diagnostic TEXT,revision INTEGER NOT NULL,started INTEGER NOT NULL,closed INTEGER,operation_id TEXT NOT NULL);
CREATE TRIGGER IF NOT EXISTS prune_provisional_titles AFTER UPDATE ON units BEGIN
 DELETE FROM conversation_titles WHERE unit=NEW.id AND key LIKE 'launch:%' AND (NEW.closed IS NOT NULL OR key NOT LIKE 'launch:'||NEW.launch_id||':%');
END;
CREATE TRIGGER IF NOT EXISTS delete_provisional_titles AFTER DELETE ON units BEGIN
 DELETE FROM conversation_titles WHERE unit=OLD.id AND key LIKE 'launch:%';
END;
CREATE UNIQUE INDEX IF NOT EXISTS units_active_name ON units(name) WHERE closed IS NULL;
CREATE TABLE IF NOT EXISTS unit_launches(id TEXT PRIMARY KEY,operation_id TEXT NOT NULL REFERENCES operations(id),unit_id TEXT NOT NULL REFERENCES units(id),previous TEXT,phase TEXT NOT NULL,client_pid INTEGER,client_start TEXT,client_boot TEXT,client_uid INTEGER,root_launch TEXT REFERENCES launch_roots(launch_id),created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS unit_history_details(launch TEXT PRIMARY KEY REFERENCES unit_launches(id),payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_outcomes(launch TEXT PRIMARY KEY REFERENCES unit_launches(id),payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS unit_history(id TEXT PRIMARY KEY,unit_id TEXT NOT NULL REFERENCES units(id),launch_id TEXT NOT NULL REFERENCES unit_launches(id),name TEXT NOT NULL,host TEXT NOT NULL,role TEXT NOT NULL,runtime TEXT NOT NULL,cwd TEXT NOT NULL,session_id TEXT,started INTEGER NOT NULL,closed INTEGER NOT NULL,model TEXT,tags TEXT NOT NULL,UNIQUE(unit_id,launch_id));
CREATE TABLE IF NOT EXISTS unit_reservations(unit_id TEXT PRIMARY KEY REFERENCES units(id),weight TEXT,created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS launch_recents(cwd TEXT PRIMARY KEY,runtime TEXT NOT NULL,account TEXT NOT NULL,model TEXT,effort TEXT,uses INTEGER NOT NULL,last_used INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS launch_requests(request TEXT PRIMARY KEY,operation TEXT NOT NULL,created_at INTEGER NOT NULL);
INSERT OR IGNORE INTO unit_conversation_generations SELECT l.unit_id,1 FROM unit_session_bindings b JOIN unit_launches l ON l.id=b.launch WHERE b.evidence='\"ClearingHook\"' GROUP BY l.unit_id;
";
