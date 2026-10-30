use super::*;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS canary_runs (
 generation TEXT NOT NULL, runtime TEXT NOT NULL, id TEXT NOT NULL,
 PRIMARY KEY(generation,runtime)
);
CREATE TABLE IF NOT EXISTS canary_steps (
 run TEXT NOT NULL, position INTEGER NOT NULL, request_key TEXT NOT NULL,
 issued_at INTEGER NOT NULL, result TEXT,
 PRIMARY KEY(run,position)
);";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    pub key: crate::operations::RequestKey,
    pub result: Option<serde_json::Value>,
    pub operation: Option<Operation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub steps: Vec<Step>,
}

pub enum Request {
    Load {
        runtime: String,
    },
    Begin {
        runtime: String,
        position: usize,
    },
    Complete {
        runtime: String,
        position: usize,
        result: serde_json::Value,
    },
}

impl Request {
    pub(super) fn bytes(&self) -> Result<usize> {
        let (runtime, result) = match self {
            Self::Load { runtime } | Self::Begin { runtime, .. } => (runtime, None),
            Self::Complete {
                runtime, result, ..
            } => (runtime, Some(result)),
        };
        if runtime.is_empty() || runtime.len() > 200 {
            return Err(Error::InvalidRequest("runtime"));
        }
        let bytes = result
            .map(serde_json::to_vec)
            .transpose()?
            .map_or(0, |bytes| bytes.len());
        if bytes > 1024 * 1024 {
            return Err(Error::FieldTooLong("canary_receipt"));
        }
        Ok(runtime.len() + bytes)
    }
}

pub(super) fn apply(connection: &mut Connection, request: Request, now: u64) -> Result<Run> {
    request.bytes()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let generation: String =
        transaction.query_row("SELECT generation FROM meta WHERE singleton=1", [], |row| {
            row.get(0)
        })?;
    let runtime = match &request {
        Request::Load { runtime }
        | Request::Begin { runtime, .. }
        | Request::Complete { runtime, .. } => runtime,
    };
    transaction.execute(
        "INSERT OR IGNORE INTO canary_runs(generation,runtime,id) VALUES(?1,?2,?3)",
        params![generation, runtime, format!("tour-{}", random_hex(12)?)],
    )?;
    let id: String = transaction.query_row(
        "SELECT id FROM canary_runs WHERE generation=?1 AND runtime=?2",
        params![generation, runtime],
        |row| row.get(0),
    )?;
    match request {
        Request::Load { .. } => {}
        Request::Begin { position, .. } => {
            let position =
                i64::try_from(position).map_err(|_| Error::InvalidRequest("canary_step"))?;
            let count: i64 = transaction.query_row(
                "SELECT count(*) FROM canary_steps WHERE run=?1",
                [&id],
                |row| row.get(0),
            )?;
            if position > count || position >= 9 {
                return Err(Error::InvalidRequest("canary_step"));
            }
            let key = crate::operations::RequestKey::generate(now)?;
            transaction.execute("INSERT OR IGNORE INTO canary_steps(run,position,request_key,issued_at) VALUES(?1,?2,?3,?4)",params![id,position,key.random,db(key.issued_at)?])?;
        }
        Request::Complete {
            position, result, ..
        } => {
            let position =
                i64::try_from(position).map_err(|_| Error::InvalidRequest("canary_step"))?;
            let changed = transaction.execute(
                "UPDATE canary_steps SET result=?3 WHERE run=?1 AND position=?2 AND result IS NULL",
                params![id, position, serde_json::to_string(&result)?],
            )?;
            if changed == 0 {
                let previous: Option<String> = transaction
                    .query_row(
                        "SELECT result FROM canary_steps WHERE run=?1 AND position=?2",
                        params![id, position],
                        |row| row.get(0),
                    )
                    .optional()?
                    .flatten();
                if previous
                    .as_deref()
                    .map(serde_json::from_str::<serde_json::Value>)
                    .transpose()?
                    .as_ref()
                    != Some(&result)
                {
                    return Err(Error::RevisionChanged);
                }
            }
        }
    }
    let mut statement = transaction.prepare(
        "SELECT request_key,issued_at,result FROM canary_steps WHERE run=?1 ORDER BY position",
    )?;
    let saved = statement
        .query_map([&id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                unsigned(row, 1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    let mut steps = Vec::new();
    for (random, issued_at, result) in saved {
        let operation = transaction.query_row(
            "SELECT id,principal_key,phase,outcome,revision,result,created_at,updated_at,policy_revision FROM operations WHERE generation=?1 AND request_key=?2",
            params![generation,random],
            |row| Ok(Operation {
                id: row.get(0)?, principal_key: row.get(1)?, phase: row.get(2)?, outcome: row.get(3)?,
                revision: unsigned(row,4)?, result: row.get(5)?, created_at: unsigned(row,6)?,
                updated_at: unsigned(row,7)?, policy_revision: unsigned(row,8)?,
            }),
        ).optional()?;
        steps.push(Step {
            key: crate::operations::RequestKey { random, issued_at },
            result: result.as_deref().map(serde_json::from_str).transpose()?,
            operation,
        });
    }
    transaction.commit()?;
    Ok(Run { id, steps })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_canary_recovery_finds_admitted_operation_from_persisted_step_key() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        connection.execute_batch(super::super::SCHEMA)?;
        connection.execute_batch(SCHEMA)?;
        connection.execute(
            "INSERT INTO meta VALUES(1,2,'fixture-host','fixture-generation',0,0,1,1,0)",
            [],
        )?;
        let run = apply(
            &mut connection,
            Request::Begin {
                runtime: "synthetic".into(),
                position: 0,
            },
            1,
        )?;
        let key = &run.steps[0].key;
        connection.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES('fixture-generation','op-fixture',?1,?2,'external:fixture','fixture','start','accepted','unknown',1,1,1,0)",params![key.random,db(key.issued_at)?])?;
        let recovered = apply(
            &mut connection,
            Request::Load {
                runtime: "synthetic".into(),
            },
            2,
        )?;
        assert_eq!(recovered.id, run.id);
        assert_eq!(recovered.steps[0].key, *key);
        let operation = recovered.steps[0]
            .operation
            .as_ref()
            .ok_or(Error::NotFound)?;
        assert_eq!(operation.id, "op-fixture");
        assert_eq!(operation.outcome, "unknown");
        assert!(recovered.steps[0].result.is_none());
        let repeated = apply(
            &mut connection,
            Request::Begin {
                runtime: "synthetic".into(),
                position: 0,
            },
            3,
        )?;
        assert_eq!(repeated.steps.len(), 1);
        assert_eq!(repeated.steps[0].key, *key);
        assert!(
            apply(
                &mut connection,
                Request::Begin {
                    runtime: "synthetic".into(),
                    position: 2
                },
                3
            )
            .is_err()
        );
        Ok(())
    }
}
