use crate::{
    operations::{Authorization, InspectionScope, RequestKey},
    storage::{self, Error},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    SignedOut,
    Failed,
    Unknown,
    NotInstalled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeExit {
    Success,
    Failure,
    TimedOut,
    Signalled,
    NotInstalled,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub state: State,
    pub native_exit: NativeExit,
}

pub struct Request {
    pub authorization: Authorization,
    pub key: RequestKey,
    pub account: String,
    pub outcome: Option<Outcome>,
}

impl Request {
    pub(crate) fn bytes(&self) -> storage::Result<usize> {
        let size =
            self.authorization.principal_key.len() + self.account.len() + self.key.random.len();
        if size > 16384 {
            return Err(Error::InvalidRequest("sign_out"));
        }
        Ok(size)
    }
}

pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS runtime_sign_out(request_key TEXT PRIMARY KEY,principal TEXT NOT NULL,account TEXT NOT NULL,result TEXT,created_at INTEGER NOT NULL);";

pub(crate) fn apply(
    connection: &mut Connection,
    request: Request,
    now: u64,
) -> storage::Result<Option<Outcome>> {
    request.bytes()?;
    let Request {
        authorization,
        key,
        account,
        outcome,
    } = request;
    if outcome.is_none() {
        key.validate(now)?;
    }
    if !matches!(
        authorization.inspect,
        InspectionScope::External | InspectionScope::Operator
    ) {
        return Err(Error::Refused);
    }
    let policy = connection.query_row(
        "SELECT policy_revision FROM meta WHERE singleton=1",
        [],
        |row| storage::unsigned(row, 0),
    )?;
    if outcome.is_none() && policy != authorization.policy_revision {
        return Err(Error::RevisionChanged);
    }
    let (runtime, name) = account
        .split_once(':')
        .ok_or(Error::InvalidRequest("account"))?;
    if !super::accounts::valid_name(runtime) || !super::accounts::valid_name(name) {
        return Err(Error::InvalidRequest("account"));
    }
    let transaction = connection.transaction()?;
    let saved: Option<(String, String, Option<String>)> = transaction
        .query_row(
            "SELECT principal,account,result FROM runtime_sign_out WHERE request_key=?1",
            [&key.random],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((principal, saved_account, result)) = saved {
        if principal != authorization.principal_key || saved_account != account {
            return Err(Error::IdempotencyConflict("sign_out"));
        }
        if let Some(result) = result {
            return Ok(Some(serde_json::from_str(&result)?));
        }
        let Some(outcome) = outcome else {
            return Err(Error::DeliveryCode("operation_outcome_unknown"));
        };
        transaction.execute(
            "UPDATE runtime_sign_out SET result=?2 WHERE request_key=?1",
            params![key.random, serde_json::to_string(&outcome)?],
        )?;
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'runtime.sign_out',?2,1,'public',?3,?4)", params![format!("signout-{}", key.random), account, json!({"runtime":runtime,"account":account,"state":outcome.state}).to_string(), storage::db(now)?])?;
        transaction.commit()?;
        return Ok(Some(outcome));
    }
    if outcome.is_some() {
        return Err(Error::InvalidRequest("sign_out"));
    }
    transaction.execute(
        "DELETE FROM runtime_sign_out WHERE created_at<?1",
        [storage::db(now.saturating_sub(86400))?],
    )?;
    let count: i64 = transaction.query_row("SELECT count(*) FROM runtime_sign_out", [], |row| {
        row.get(0)
    })?;
    if count >= 10000 {
        return Err(Error::StoreBusy);
    }
    transaction.execute(
        "INSERT INTO runtime_sign_out VALUES(?1,?2,?3,NULL,?4)",
        params![
            key.random,
            authorization.principal_key,
            account,
            storage::db(now)?
        ],
    )?;
    transaction.commit()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncertain_effects_never_replay_and_completion_emits_one_minimal_event()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut connection = Connection::open_in_memory()?;
        connection.execute_batch("CREATE TABLE meta(singleton INTEGER,policy_revision INTEGER);INSERT INTO meta VALUES(1,0);CREATE TABLE events(transaction_id TEXT,kind TEXT,entity_id TEXT,revision INTEGER,visibility TEXT,payload TEXT,created_at INTEGER);")?;
        connection.execute_batch(SCHEMA)?;
        let request = |account: &str, outcome| Request {
            authorization: Authorization {
                principal_key: "external:synthetic".into(),
                asker_key: "synthetic".into(),
                policy_revision: 0,
                inspect: InspectionScope::External,
            },
            key: RequestKey {
                random: "a".repeat(32),
                issued_at: 100,
            },
            account: account.into(),
            outcome,
        };
        assert_eq!(
            apply(&mut connection, request("synthetic:work", None), 100)?,
            None
        );
        assert!(matches!(
            apply(&mut connection, request("synthetic:work", None), 100),
            Err(Error::DeliveryCode("operation_outcome_unknown"))
        ));
        assert!(matches!(
            apply(&mut connection, request("synthetic:other", None), 100),
            Err(Error::IdempotencyConflict(_))
        ));
        let outcome = Outcome {
            state: State::SignedOut,
            native_exit: NativeExit::Failure,
        };
        assert_eq!(
            apply(
                &mut connection,
                request("synthetic:work", Some(outcome.clone())),
                100
            )?,
            Some(outcome.clone())
        );
        assert_eq!(
            apply(&mut connection, request("synthetic:work", None), 100)?,
            Some(outcome.clone())
        );
        apply(
            &mut connection,
            request("synthetic:work", Some(outcome)),
            100,
        )?;
        let payloads: Vec<String> = connection
            .prepare("SELECT payload FROM events WHERE kind='runtime.sign_out'")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        assert_eq!(payloads.len(), 1);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&payloads[0])?,
            json!({"runtime":"synthetic","account":"synthetic:work","state":"signed_out"})
        );
        let mut pending = request("synthetic:other", None);
        pending.key.random = "b".repeat(32);
        apply(&mut connection, pending, 100)?;
        connection.execute("UPDATE meta SET policy_revision=1", [])?;
        let mut completed = request(
            "synthetic:other",
            Some(Outcome {
                state: State::Unknown,
                native_exit: NativeExit::Unavailable,
            }),
        );
        completed.key.random = "b".repeat(32);
        assert!(apply(&mut connection, completed, 86501)?.is_some());
        let mut unit = request("synthetic:work", None);
        unit.authorization.inspect = InspectionScope::Unit("synthetic-unit".into());
        assert!(matches!(
            apply(&mut connection, unit, 100),
            Err(Error::Refused)
        ));
        Ok(())
    }
}
