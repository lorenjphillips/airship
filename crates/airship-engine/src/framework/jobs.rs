use crate::{
    identity::{CallbackScope, HelperRoot},
    storage::{self, Error, LaunchRoot, Result, db, unsigned},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::Value;
use std::sync::Arc;

const RETAINED_JOBS: u64 = 512;

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS framework_jobs(id TEXT PRIMARY KEY,framework TEXT NOT NULL,hook TEXT NOT NULL,hook_id TEXT NOT NULL,scope TEXT NOT NULL,phase TEXT NOT NULL,root TEXT,policy_revision INTEGER NOT NULL,deadline INTEGER NOT NULL,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL);
CREATE UNIQUE INDEX IF NOT EXISTS framework_job_active ON framework_jobs(framework,hook,hook_id) WHERE phase IN ('intent','running');
CREATE TABLE IF NOT EXISTS framework_state(framework TEXT NOT NULL,hook TEXT NOT NULL,hook_id TEXT NOT NULL,state TEXT NOT NULL,cache TEXT NOT NULL,revision INTEGER NOT NULL,updated_at INTEGER NOT NULL,failure TEXT,PRIMARY KEY(framework,hook,hook_id));
CREATE TABLE IF NOT EXISTS framework_notifications(framework TEXT NOT NULL,hook TEXT NOT NULL,hook_id TEXT NOT NULL,notified_at INTEGER NOT NULL,PRIMARY KEY(framework,hook,hook_id));
CREATE TABLE IF NOT EXISTS framework_logs(job TEXT PRIMARY KEY REFERENCES framework_jobs(id),lines TEXT NOT NULL);
";

#[derive(Clone, Debug)]
pub struct Intent {
    pub id: String,
    pub framework: String,
    pub hook: String,
    pub hook_id: String,
    pub scope: CallbackScope,
    pub policy_revision: u64,
    pub deadline: u64,
}
#[derive(Clone, Debug)]
pub enum Request {
    CheckFailure {
        framework: String,
        check: String,
        code: String,
    },
    Due {
        framework: String,
        hook: String,
        hook_id: String,
        interval: u64,
    },
    Policy,
    Admission {
        authorization: crate::operations::Authorization,
        generation: String,
        key: crate::operations::RequestKey,
    },
    Roots,
    Recover,
    Begin(Intent),
    Bind {
        job: String,
        root: LaunchRoot,
    },
    Complete {
        job: String,
        response: Option<Value>,
        failure: Option<String>,
        logs: Vec<String>,
    },
    CachedStatus {
        framework: String,
        checks: Vec<String>,
    },
    Cached {
        framework: String,
        hook: String,
        hook_id: String,
    },
}
#[derive(Clone, Debug)]
pub enum Reply {
    Due(bool),
    Policy(u64),
    Roots(Arc<Vec<HelperRoot>>),
    CachedStatus {
        result: Value,
        updated_at: u64,
        failure: Option<String>,
        check_failures: Vec<(String, String)>,
    },
    Cached {
        state: Value,
        result: Value,
        updated_at: u64,
        failure: Option<String>,
    },
    Updated,
    Completed {
        notify: bool,
        authorized: bool,
    },
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct Finding {
    pub framework: String,
    pub check: String,
    pub key: String,
    pub seen: Value,
}

pub(crate) fn remember(tx: &rusqlite::Transaction<'_>, finding: &Finding) -> Result<()> {
    let target = params![finding.framework, finding.check];
    let state: String = tx.query_row(
        "SELECT state FROM framework_state WHERE framework=?1 AND hook='tick.check' AND hook_id=?2",
        target,
        |row| row.get(0),
    )?;
    let mut state: serde_json::Map<String, Value> = serde_json::from_str(&state)?;
    state.insert(finding.key.clone(), finding.seen.clone());
    while state.len() > 256 {
        let Some(key) = state.keys().find(|key| **key != finding.key).cloned() else {
            break;
        };
        state.remove(&key);
    }
    tx.execute("UPDATE framework_state SET state=?3,revision=revision+1 WHERE framework=?1 AND hook='tick.check' AND hook_id=?2", params![finding.framework, finding.check, serde_json::to_string(&state)?])?;
    Ok(())
}

impl Request {
    pub(crate) fn changes_state(&self) -> bool {
        !matches!(
            self,
            Self::Due { .. }
                | Self::Policy
                | Self::Admission { .. }
                | Self::Roots
                | Self::Cached { .. }
                | Self::CachedStatus { .. }
        )
    }
    pub(crate) fn bytes(&self) -> Result<usize> {
        Ok(match self {
            Self::CheckFailure {
                framework,
                check,
                code,
            } => framework.len() + check.len() + code.len(),
            Self::Admission {
                authorization,
                generation,
                key,
            } => authorization.principal_key.len() + generation.len() + key.random.len() + 128,
            Self::Begin(intent) => {
                intent.id.len()
                    + intent.framework.len()
                    + intent.hook.len()
                    + intent.hook_id.len()
                    + serde_json::to_vec(&intent.scope)?.len()
                    + 128
            }
            Self::Bind { job, root } => job.len() + serde_json::to_vec(root)?.len(),
            Self::Complete {
                job,
                response,
                failure,
                logs,
            } => {
                job.len()
                    + serde_json::to_vec(response)?.len()
                    + serde_json::to_vec(logs)?.len()
                    + failure.as_ref().map_or(0, String::len)
            }
            Self::Due {
                framework,
                hook,
                hook_id,
                ..
            } => framework.len() + hook.len() + hook_id.len() + 128,
            Self::CachedStatus { framework, checks } => {
                framework.len()
                    + checks
                        .iter()
                        .map(|id| std::mem::size_of::<String>() + id.len())
                        .sum::<usize>()
            }
            Self::Cached {
                framework,
                hook,
                hook_id,
            } => framework.len() + hook.len() + hook_id.len(),
            _ => 0,
        })
    }
}
fn event(transaction: &Transaction<'_>, job: &str, phase: &str, now: u64) -> Result<()> {
    transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'framework.changed',?2,1,'public',?3,?4)", params![crate::operations::random_hex(16)?,job,serde_json::json!({"phase":phase}).to_string(),db(now)?])?;
    Ok(())
}
fn check_scope(connection: &Connection, scope: &CallbackScope) -> Result<()> {
    if let Some(served) = &scope.served {
        if served.unit_id.is_empty()
            || served.launch_id.is_empty()
            || served.origin_host.as_ref().is_some_and(String::is_empty)
        {
            return Err(Error::Refused);
        }
        if remote_scope(connection, scope)? {
            return Ok(());
        }
        let saved: Option<(String, String)> = connection
            .query_row(
                "SELECT launch_id,spec FROM units WHERE id=?1 AND closed IS NULL",
                [&served.unit_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (launch, spec) = saved.ok_or(Error::Refused)?;
        let spec: crate::units::Spec = serde_json::from_str(&spec)?;
        if launch != served.launch_id || spec.parent != served.parent {
            return Err(Error::Refused);
        }
    }
    Ok(())
}
fn remote_scope(connection: &Connection, scope: &CallbackScope) -> Result<bool> {
    let Some(origin) = scope
        .served
        .as_ref()
        .and_then(|served| served.origin_host.as_ref())
    else {
        return Ok(false);
    };
    let host: String = connection.query_row(
        "SELECT host_identity FROM meta WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    Ok(origin != &host)
}
fn roots(connection: &Connection, now: u64) -> Result<(Vec<HelperRoot>, bool)> {
    let mut statement = connection.prepare("SELECT id,scope,phase,root,policy_revision,deadline FROM framework_jobs WHERE root IS NOT NULL LIMIT 10001")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            unsigned(row, 4)?,
            unsigned(row, 5)?,
        ))
    })?;
    let (policy, floor): (u64, u64) = connection.query_row(
        "SELECT policy_revision,clock_floor FROM meta WHERE singleton=1",
        [],
        |row| Ok((unsigned(row, 0)?, unsigned(row, 1)?)),
    )?;
    let now = now.max(floor);
    let mut roots = Vec::new();
    let mut settled = true;
    for row in rows {
        if roots.len() >= 10000 {
            return Err(Error::StoreBusy);
        }
        let (job_id, scope, phase, root, revision, deadline) = row?;
        let scope: CallbackScope = serde_json::from_str(&scope)?;
        let root: LaunchRoot = serde_json::from_str(&root)?;
        let managed = root.managed()?;
        let running = phase == "running";
        settled &= !running;
        roots.push(HelperRoot {
            job_id,
            process: managed.process,
            restrictions: managed.restrictions,
            active: running
                && policy == revision
                && now <= deadline
                && check_scope(connection, &scope).is_ok(),
            scope,
        });
    }
    Ok((roots, settled))
}

#[derive(Default)]
pub(crate) struct RootCache {
    settled: Option<Arc<Vec<HelperRoot>>>,
    #[cfg(test)]
    pub(crate) hits: usize,
}

impl RootCache {
    pub(crate) fn apply(
        &mut self,
        connection: &mut Connection,
        request: Request,
        now: u64,
    ) -> Result<Reply> {
        if !matches!(request, Request::Roots) {
            if request.changes_state() {
                self.settled = None;
            }
            return apply(connection, request, now);
        }
        if let Some(saved) = &self.settled {
            #[cfg(test)]
            {
                self.hits += 1;
            }
            return Ok(Reply::Roots(saved.clone()));
        }
        let (roots, settled) = roots(connection, now)?;
        let roots = Arc::new(roots);
        if settled {
            self.settled = Some(roots.clone());
        }
        Ok(Reply::Roots(roots))
    }
}

fn prune(transaction: &Transaction<'_>) -> Result<()> {
    const STALE: &str = "SELECT id FROM framework_jobs WHERE phase NOT IN ('intent','running') ORDER BY created_at DESC,id DESC LIMIT -1 OFFSET ?1";
    transaction.execute(
        &format!("DELETE FROM framework_logs WHERE job IN ({STALE})"),
        [db(RETAINED_JOBS)?],
    )?;
    transaction.execute(
        &format!("DELETE FROM framework_jobs WHERE id IN ({STALE})"),
        [db(RETAINED_JOBS)?],
    )?;
    Ok(())
}

fn saved(connection: &Connection, framework: &str, hook: &str, hook_id: &str) -> Result<Reply> {
    let cached: Option<(String,String,u64,Option<String>)> = connection.query_row("SELECT state,cache,updated_at,failure FROM framework_state WHERE framework=?1 AND hook=?2 AND hook_id=?3",params![framework,hook,hook_id],|row|Ok((row.get(0)?,row.get(1)?,unsigned(row,2)?,row.get(3)?))).optional()?;
    let (state, result, updated_at, failure) =
        cached.unwrap_or_else(|| ("{}".into(), "{}".into(), 0, None));
    Ok(Reply::Cached {
        state: serde_json::from_str(&state)?,
        result: serde_json::from_str(&result)?,
        updated_at,
        failure,
    })
}

fn cached_status(connection: &Connection, framework: &str, checks: &[String]) -> Result<Reply> {
    let Reply::Cached {
        result,
        updated_at,
        failure,
        ..
    } = saved(connection, framework, "status.collect", "status")?
    else {
        return Err(Error::Closed);
    };
    let mut check_failures = Vec::new();
    if !checks.is_empty() {
        let mut statement = connection.prepare_cached(
            "SELECT s.hook_id,s.failure FROM json_each(?2) c
             CROSS JOIN framework_state s ON s.framework=?1 AND s.hook='tick.check' AND s.hook_id=c.value
             WHERE s.failure IS NOT NULL ORDER BY c.key",
        )?;
        let rows = statement
            .query_map(params![framework, serde_json::to_string(checks)?], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        for row in rows {
            check_failures.push(row?);
        }
    }
    Ok(Reply::CachedStatus {
        result,
        updated_at,
        failure,
        check_failures,
    })
}

pub(crate) fn apply(connection: &mut Connection, request: Request, now: u64) -> Result<Reply> {
    match request {
        Request::Due {
            framework,
            hook,
            hook_id,
            interval,
        } => {
            let last: Option<u64> = connection.query_row("SELECT max(created_at) FROM framework_jobs WHERE framework=?1 AND hook=?2 AND hook_id=?3",params![framework,hook,hook_id],|row|row.get::<_,Option<i64>>(0)).map(|value|value.and_then(|value|u64::try_from(value).ok()))?;
            Ok(Reply::Due(
                last.is_none_or(|last| now >= last.saturating_add(interval)),
            ))
        }
        Request::Admission {
            authorization,
            generation,
            key,
        } => {
            let (saved, policy, floor): (String, u64, u64) = connection.query_row(
                "SELECT generation,policy_revision,clock_floor FROM meta WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, unsigned(row, 1)?, unsigned(row, 2)?)),
            )?;
            if saved != generation {
                return Err(Error::IdempotencyConflict("generation"));
            }
            if policy != authorization.policy_revision {
                return Err(Error::RevisionChanged);
            }
            key.validate(now.max(floor))?;
            Ok(Reply::Updated)
        }
        Request::Policy => Ok(Reply::Policy(connection.query_row(
            "SELECT policy_revision FROM meta WHERE singleton=1",
            [],
            |row| unsigned(row, 0),
        )?)),
        Request::Roots => roots(connection, now).map(|(roots, _)| Reply::Roots(Arc::new(roots))),
        Request::CachedStatus { framework, checks } => {
            cached_status(connection, &framework, &checks)
        }
        Request::Cached {
            framework,
            hook,
            hook_id,
        } => saved(connection, &framework, &hook, &hook_id),
        request => {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = storage::update_floor(&tx, now)?;
            let mut notify = false;
            let mut completed = false;
            let mut authorized = true;
            match request {
                Request::CheckFailure {
                    framework,
                    check,
                    code,
                } => {
                    tx.execute("INSERT INTO framework_state VALUES(?1,'tick.check',?2,'{}','{}',1,?3,?4) ON CONFLICT(framework,hook,hook_id) DO UPDATE SET failure=excluded.failure,revision=revision+1",params![framework,check,db(now)?,code])?;
                    crate::notifications::emit(
                        &tx,
                        &crate::notifications::Event {
                            kind: crate::notifications::Kind::FrameworkError,
                            unit: None,
                            title: format!("Framework check {check} failed"),
                            body: code,
                            key: format!("fwerr:{check}:{}", now / 86400),
                            data: serde_json::json!({"check":check}),
                        },
                        now,
                    )?;
                }
                Request::Begin(intent) => {
                    super::hooks::isolation(&intent.hook)
                        .map_err(|_| Error::InvalidRequest("hook"))?;
                    if intent.id.is_empty()
                        || intent.id.len() > 128
                        || intent.framework.len() > 256
                        || intent.hook_id.len() > 128
                        || intent.scope.framework_label.len() > 32
                        || intent.deadline <= now
                        || intent.deadline > now.saturating_add(900)
                    {
                        return Err(Error::InvalidRequest("helper_job"));
                    }
                    let policy: u64 = tx.query_row(
                        "SELECT policy_revision FROM meta WHERE singleton=1",
                        [],
                        |row| unsigned(row, 0),
                    )?;
                    if policy != intent.policy_revision {
                        return Err(Error::RevisionChanged);
                    }
                    check_scope(&tx, &intent.scope)?;
                    let existing: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM framework_jobs WHERE id=?1)",
                        [&intent.id],
                        |row| row.get(0),
                    )?;
                    if existing {
                        return Err(Error::IdempotencyConflict("helper_job"));
                    }
                    let mut count: u64 =
                        tx.query_row("SELECT count(*) FROM framework_jobs", [], |row| {
                            unsigned(row, 0)
                        })?;
                    if count > RETAINED_JOBS + 64 {
                        prune(&tx)?;
                        count = tx.query_row("SELECT count(*) FROM framework_jobs", [], |row| {
                            unsigned(row, 0)
                        })?;
                    }
                    if count >= 10000 {
                        return Err(Error::StoreBusy);
                    }
                    let active: u64 = tx.query_row(
                        "SELECT count(*) FROM framework_jobs WHERE phase IN ('intent','running')",
                        [],
                        |row| unsigned(row, 0),
                    )?;
                    let running: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM framework_jobs WHERE framework=?1 AND hook=?2 AND hook_id=?3 AND phase IN ('intent','running'))",
                        params![intent.framework, intent.hook, intent.hook_id],
                        |row| row.get(0),
                    )?;
                    if active >= 4 || running {
                        return Err(Error::StoreBusy);
                    }
                    tx.execute("INSERT INTO framework_jobs VALUES(?1,?2,?3,?4,?5,'intent',NULL,?6,?7,?8,?8)",params![intent.id,intent.framework,intent.hook,intent.hook_id,serde_json::to_string(&intent.scope)?,db(intent.policy_revision)?,db(intent.deadline)?,db(now)?])?;
                    event(&tx, &intent.id, "intent", now)?;
                    let cached = saved(&tx, &intent.framework, &intent.hook, &intent.hook_id)?;
                    tx.commit()?;
                    return Ok(cached);
                }
                Request::Bind { job, mut root } => {
                    let (scope, revision, deadline): (String,u64,u64) = tx.query_row("SELECT scope,policy_revision,deadline FROM framework_jobs WHERE id=?1 AND phase='intent'",[&job],|row|Ok((row.get(0)?,unsigned(row,1)?,unsigned(row,2)?)))?;
                    let policy: u64 = tx.query_row(
                        "SELECT policy_revision FROM meta WHERE singleton=1",
                        [],
                        |row| unsigned(row, 0),
                    )?;
                    if revision != policy || now > deadline {
                        return Err(Error::RevisionChanged);
                    }
                    let scope = serde_json::from_str(&scope)?;
                    check_scope(&tx, &scope)?;
                    root.read_only |= remote_scope(&tx, &scope)?;
                    root.managed()?;
                    tx.execute("UPDATE framework_jobs SET root=?1,phase='running',updated_at=?2 WHERE id=?3",params![serde_json::to_string(&root)?,db(now)?,job])?;
                    event(&tx, &job, "running", now)?;
                }
                Request::Complete {
                    job,
                    response,
                    failure,
                    logs,
                } => {
                    let (framework,hook,hook_id,revision,scope):(String,String,String,u64,String)=tx.query_row("SELECT framework,hook,hook_id,policy_revision,scope FROM framework_jobs WHERE id=?1 AND phase IN ('intent','running')",[&job],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,unsigned(row,3)?,row.get(4)?)))?;
                    let policy: u64 = tx.query_row(
                        "SELECT policy_revision FROM meta WHERE singleton=1",
                        [],
                        |row| unsigned(row, 0),
                    )?;
                    authorized = policy == revision
                        && check_scope(&tx, &serde_json::from_str(&scope)?).is_ok();
                    let failure = if !authorized {
                        Some("policy_changed".into())
                    } else {
                        failure
                    };
                    completed = true;
                    if failure.is_some() && hook == "tick.check" {
                        let previous: Option<u64> = tx.query_row("SELECT notified_at FROM framework_notifications WHERE framework=?1 AND hook=?2 AND hook_id=?3",params![framework,hook,hook_id],|row|unsigned(row,0)).optional()?;
                        notify =
                            previous.is_none_or(|previous| now.saturating_sub(previous) >= 86400);
                        if notify {
                            tx.execute("INSERT INTO framework_notifications VALUES(?1,?2,?3,?4) ON CONFLICT(framework,hook,hook_id) DO UPDATE SET notified_at=excluded.notified_at",params![framework,hook,hook_id,db(now)?])?;
                            event(&tx, &job, "notification_due", now)?;
                        }
                    }
                    let phase = if failure.is_some() {
                        "failed"
                    } else {
                        "completed"
                    };
                    tx.execute(
                        "UPDATE framework_jobs SET phase=?1,updated_at=?2 WHERE id=?3",
                        params![phase, db(now)?, job],
                    )?;
                    if let Some(response) = response.filter(|_| failure.is_none()) {
                        let state = response
                            .get("state")
                            .cloned()
                            .unwrap_or_else(|| serde_json::json!({}));
                        if serde_json::to_vec(&state)?.len() > 65536
                            || serde_json::to_vec(&response)?.len() > 1024 * 1024
                        {
                            return Err(Error::InvalidRequest("hook_state"));
                        }
                        tx.execute("INSERT INTO framework_state VALUES(?1,?2,?3,?4,?5,1,?6,NULL) ON CONFLICT(framework,hook,hook_id) DO UPDATE SET state=excluded.state,cache=excluded.cache,revision=revision+1,updated_at=excluded.updated_at,failure=NULL",params![framework,hook,hook_id,state.to_string(),response["result"].to_string(),db(now)?])?;
                    } else {
                        tx.execute("INSERT INTO framework_state VALUES(?1,?2,?3,'{}','{}',1,?4,?5) ON CONFLICT(framework,hook,hook_id) DO UPDATE SET revision=revision+1,failure=excluded.failure",params![framework,hook,hook_id,db(now)?,failure])?;
                    }
                    if logs.len() > 40 || logs.iter().any(|line| line.len() > 1024) {
                        return Err(Error::InvalidRequest("hook_log"));
                    }
                    tx.execute(
                        "INSERT INTO framework_logs VALUES(?1,?2)",
                        params![job, serde_json::to_string(&logs)?],
                    )?;
                    event(&tx, &job, phase, now)?;
                }
                Request::Recover => {
                    let jobs = {
                        let mut statement = tx.prepare(
                            "SELECT id FROM framework_jobs WHERE phase IN ('intent','running')",
                        )?;
                        statement
                            .query_map([], |row| row.get::<_, String>(0))?
                            .collect::<rusqlite::Result<Vec<_>>>()?
                    };
                    for job in jobs {
                        tx.execute(
                            "UPDATE framework_jobs SET phase='unknown',updated_at=?1 WHERE id=?2",
                            params![db(now)?, job],
                        )?;
                        event(&tx, &job, "unknown", now)?;
                    }
                    prune(&tx)?;
                }
                _ => return Err(Error::InvalidRequest("framework_request")),
            }
            tx.commit()?;
            Ok(if completed {
                Reply::Completed { notify, authorized }
            } else {
                Reply::Updated
            })
        }
    }
}

pub async fn request(writer: &storage::Writer, request: Request) -> Result<Reply> {
    match writer
        .submit(storage::DbRequest::Framework(request))
        .await?
    {
        storage::DbReply::Framework(reply) => Ok(reply),
        _ => Err(Error::Closed),
    }
}

#[cfg(test)]
mod tests;

pub(crate) fn check_decision(
    connection: &Connection,
    authorization: &crate::operations::Authorization,
    asker: &crate::decisions::Asker,
    now: u64,
) -> Result<()> {
    let Some(job) = authorization.principal_key.strip_prefix("helper:") else {
        return Ok(());
    };
    let saved:Option<(String,String,u64,u64)>=connection.query_row("SELECT scope,root,policy_revision,deadline FROM framework_jobs WHERE id=?1 AND phase='running' AND root IS NOT NULL",[job],|row|Ok((row.get(0)?,row.get(1)?,unsigned(row,2)?,unsigned(row,3)?))).optional()?;
    let (scope, root, revision, deadline) = saved.ok_or(Error::Refused)?;
    if authorization.policy_revision != revision || now > deadline {
        return Err(Error::Refused);
    }
    let scope: CallbackScope = serde_json::from_str(&scope)?;
    check_scope(connection, &scope)?;
    let root: LaunchRoot = serde_json::from_str(&root)?;
    if root.oneshot
        || root.read_only
        || root.capabilities.as_ref().is_some_and(|caps| {
            !caps.contains("ask") || (scope.served.is_some() && !caps.contains("inbox"))
        })
    {
        return Err(Error::Refused);
    }
    match (&scope.served, asker) {
        (Some(served), crate::decisions::Asker::Unit { unit }) if unit == &served.unit_id => {
            let spec: String =
                connection.query_row("SELECT spec FROM units WHERE id=?1", [unit], |row| {
                    row.get(0)
                })?;
            let spec: crate::units::Spec = serde_json::from_str(&spec)?;
            if spec.oneshot
                || !spec.capabilities.contains("ask")
                || !spec.capabilities.contains("inbox")
            {
                return Err(Error::Refused);
            }
        }
        (
            None,
            crate::decisions::Asker::External {
                label,
                via_unit: None,
                ..
            },
        ) if label == &scope.framework_label => {}
        _ => return Err(Error::Refused),
    }
    Ok(())
}
