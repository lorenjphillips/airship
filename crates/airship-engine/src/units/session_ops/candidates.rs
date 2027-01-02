use super::*;

#[derive(Clone, Debug)]
pub struct CompletionUnits {
    pub units: Vec<Unit>,
    pub pending: BTreeSet<String>,
}

pub(super) const BEFORE_FORWARDING: &str =
    "u.closed IS NOT NULL AND u.closed <= (SELECT since FROM completion_forwarding)";

const POSSIBLE_RESULT: &str = "u.phase='stopped'
    OR json_extract(u.spec,'$.runner.failure') IS NOT NULL
    OR json_extract(u.spec,'$.runner.specification.kind')='command'
    OR EXISTS(SELECT 1 FROM runner_steps s WHERE s.unit=u.id AND s.key='_finish'
              AND s.launch=u.launch_id AND s.unfinished=0)";

const INSERT_LANES: &str = "INSERT INTO completion_lanes
    SELECT unit,owner,gone.id IS NULL
    FROM (SELECT unit,substr(parent,instr(parent,':')+1) AS owner FROM unreported_lanes)
    LEFT JOIN gone_completion_owners gone ON gone.id=owner";

pub(crate) fn initialize_completions(connection: &Connection) -> Result<bool> {
    connection.execute_batch(&format!(
        "CREATE TEMP VIEW unreported_lanes AS
         SELECT u.id AS unit, json_extract(u.spec,'$.parent') AS parent
         FROM units u LEFT JOIN unit_session_state st ON st.unit=u.id
         WHERE json_valid(u.spec) AND json_extract(u.spec,'$.role')='lane'
           AND json_extract(u.spec,'$.parent') IS NOT NULL
           AND json_extract(u.spec,'$.runner') IS NOT NULL
           AND json_extract(st.payload,'$.reported_launch') IS NOT u.launch_id
           AND NOT ({BEFORE_FORWARDING} AND instr(parent,':')>0
                    AND substr(parent,1,instr(parent,':')-1)<>u.host)
           AND (u.closed IS NULL OR {POSSIBLE_RESULT});
         CREATE TEMP VIEW gone_completion_owners AS
         SELECT id FROM units
         WHERE closed IS NOT NULL AND coalesce(diagnostic,'') NOT GLOB 'moved to *';
         CREATE TEMP TABLE completion_lanes(
            unit TEXT PRIMARY KEY, owner TEXT NOT NULL, deliverable INTEGER NOT NULL
         );
         {INSERT_LANES};
         CREATE INDEX temp.completion_by_owner ON completion_lanes(owner);
         CREATE INDEX temp.deliverable_lanes ON completion_lanes(unit,owner) WHERE deliverable;
         CREATE TEMP VIEW completion_candidates AS
         SELECT unit,owner FROM completion_lanes INDEXED BY deliverable_lanes WHERE deliverable;
         CREATE TEMP TRIGGER remove_candidate AFTER DELETE ON main.units BEGIN
           DELETE FROM completion_lanes WHERE unit=OLD.id;
           UPDATE completion_lanes SET deliverable=1 WHERE owner=OLD.id;
         END;"
    ))?;
    for (name, event) in [
        ("insert", "INSERT ON main.units"),
        (
            "update",
            "UPDATE OF closed,diagnostic ON main.units
             WHEN OLD.closed IS NOT NEW.closed
               OR (NEW.closed IS NOT NULL AND OLD.diagnostic IS NOT NEW.diagnostic)",
        ),
    ] {
        connection.execute_batch(&format!(
            "CREATE TEMP TRIGGER completion_owner_{name} AFTER {event} BEGIN
               UPDATE completion_lanes SET deliverable=NOT EXISTS(
                 SELECT 1 FROM gone_completion_owners WHERE id=NEW.id
               ) WHERE owner=NEW.id;
             END;"
        ))?;
    }
    for (name, event, id) in [
        ("launch", "INSERT ON main.units", "NEW.id"),
        (
            "restart",
            "UPDATE OF launch_id,spec,host,closed,phase ON main.units",
            "NEW.id",
        ),
        (
            "finish",
            "INSERT ON main.runner_steps WHEN NEW.key='_finish'",
            "NEW.unit",
        ),
        ("receipt", "INSERT ON main.unit_session_state", "NEW.unit"),
        (
            "state",
            "UPDATE OF payload ON main.unit_session_state",
            "NEW.unit",
        ),
        ("forget", "DELETE ON main.unit_session_state", "OLD.unit"),
    ] {
        connection.execute_batch(&format!(
            "CREATE TEMP TRIGGER completion_{name} AFTER {event} BEGIN
               DELETE FROM completion_lanes WHERE unit={id};
               {INSERT_LANES} WHERE unit={id};
             END;"
        ))?;
    }
    Ok(connection.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM completion_candidates c
                  CROSS JOIN units u ON u.id=c.unit WHERE {POSSIBLE_RESULT})"
        ),
        [],
        |row| row.get(0),
    )?)
}

pub(super) fn read(connection: &Connection) -> Result<CompletionUnits> {
    let units = store::select_units(
        connection,
        "id IN (SELECT id FROM units WHERE closed IS NULL
                UNION ALL SELECT unit FROM completion_candidates
                UNION ALL SELECT owner FROM completion_candidates)",
        [],
    )?;
    let mut pending = BTreeSet::new();
    let mut query = connection.prepare("SELECT unit FROM completion_candidates")?;
    for row in query.query_map([], |row| row.get(0))? {
        pending.insert(row?);
    }
    Ok(CompletionUnits { units, pending })
}
