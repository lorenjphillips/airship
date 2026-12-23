use super::*;
use crate::{
    operations::random_hex,
    storage::{db as integer, unsigned},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MoveTrust {
    pub key: crate::moves::StepKey,
    pub driver: crate::moves::Driver,
    pub revision: u64,
    pub directory: std::path::PathBuf,
    #[serde(default)]
    pub policy_revision: Option<u64>,
}

impl MoveTrust {
    pub(crate) fn step(&self) -> crate::moves::Step {
        crate::moves::Step {
            key: self.key.clone(),
            driver: self.driver.clone(),
            expected_revision: self.revision,
            to: crate::moves::State::Verified,
            launch_id: None,
            evidence: crate::moves::Evidence::None,
        }
    }
}

pub const STARTUP_HOLD: u64 = 10;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    #[serde(default)]
    pub move_trust: Option<Box<MoveTrust>>,
    pub id: String,
    pub operation: String,
    pub fence: Fence,
    pub kind: String,
    pub fingerprint: String,
    pub choice: Option<usize>,
    pub key: String,
    pub position: Option<usize>,
    pub process: storage::LaunchRoot,
    pub pane: String,
    pub confirmed: bool,
    pub created_at: u64,
    #[serde(default)]
    pub source: Option<Source>,
    #[serde(default)]
    pub turn_token: Option<String>,
    #[serde(default)]
    pub startup_trust: bool,
    #[serde(default)]
    pub conversation_revision: Option<u64>,
    #[serde(default)]
    pub bound_session: Option<String>,
}
impl Step {
    pub fn holds_queue(&self, now: u64) -> bool {
        self.startup_trust
            && !self.confirmed
            && self.kind == "dialog"
            && self.key == "Enter"
            && self.recent(now)
    }

    pub fn answerable_again(&self, now: u64) -> bool {
        self.startup_trust
            && self.move_trust.is_none()
            && !self.recent(now)
            && match self.key.as_str() {
                "Enter" => !self.confirmed,
                "Up" | "Down" => true,
                _ => false,
            }
    }

    fn recent(&self, now: u64) -> bool {
        now.checked_sub(self.created_at)
            .is_some_and(|age| age < STARTUP_HOLD)
    }
}
pub enum Request {
    MoveFind(String),
    MoveAuthority {
        trust: Box<MoveTrust>,
        fence: Fence,
    },
    Current(String),
    Find {
        unit: String,
        launch: String,
        session: Option<String>,
        kind: String,
        fingerprint: String,
        choice: Option<usize>,
    },
    Intent(Box<Step>),
    Confirm {
        id: String,
        fence: Fence,
    },
    Unsent(String),
}
impl Request {
    pub(crate) fn bytes(&self) -> Result<usize> {
        Ok(match self {
            Self::Intent(step) => serde_json::to_vec(step)?.len(),
            _ => 4096,
        })
    }
}
pub(super) fn awaiting_startup_trust(
    db: &Connection,
    unit: &str,
    launch: &str,
    now: u64,
) -> Result<bool> {
    let payload: Option<String> = db.query_row(
        "SELECT c.payload FROM delivery_controls c JOIN delivery_input_tokens t ON t.token=c.id AND t.unit=c.unit WHERE c.unit=?1 AND c.launch=?2 AND c.confirmed=0",
        params![unit, launch], |row| row.get(0),
    ).optional()?;
    Ok(payload
        .map(|payload| serde_json::from_str::<Step>(&payload))
        .transpose()?
        .is_some_and(|step| step.holds_queue(now)))
}

pub(crate) fn bind_startup_trust(
    db: &Connection,
    unit: &crate::units::Unit,
    root: &storage::LaunchRoot,
    session: &str,
) -> Result<()> {
    if unit.session_id.is_some() {
        return Ok(());
    }
    let payload: Option<String> = db.query_row(
        "SELECT c.payload FROM delivery_controls c JOIN delivery_input_tokens t ON t.unit=c.unit AND t.token=c.id JOIN operations o ON o.id=c.operation JOIN meta m ON m.singleton=1 WHERE c.unit=?1 AND c.launch=?2 AND c.confirmed=0 AND o.policy_revision=m.policy_revision",
        params![unit.id,unit.launch_id], |row| row.get(0),
    ).optional()?;
    let Some(payload) = payload else {
        return Ok(());
    };
    let mut step: Step = serde_json::from_str(&payload)?;
    if !step.startup_trust
        || step.kind != "dialog"
        || !matches!(step.key.as_str(), "Enter" | "Escape" | "Up" | "Down")
        || step.fence.session.is_some()
        || step.bound_session.is_some()
        || step.source.is_some()
        || step.conversation_revision != Some(unit.conversation_revision)
        || step.fence.unit_revision != unit.revision
        || step.fence.unit != unit.id
        || step.fence.launch != unit.launch_id
        || unit.pane.as_deref() != Some(step.pane.as_str())
        || step.process.unit_id != unit.id
        || step.process.launch_id != unit.launch_id
        || step.process.managed()?.process != root.managed()?.process
    {
        return Ok(());
    }
    step.bound_session = Some(session.into());
    db.execute(
        "UPDATE delivery_controls SET session=?1,payload=?2 WHERE id=?3",
        params![session, serde_json::to_string(&step)?, step.id],
    )?;
    Ok(())
}

pub(super) fn apply(db: &mut Connection, request: Request, now: u64) -> Result<Reply> {
    match request {
        Request::MoveFind(id) => Ok(Reply::Result(
            move_control(db, &id)?
                .map(serde_json::to_value)
                .transpose()?
                .unwrap_or(Value::Null),
        )),
        Request::MoveAuthority { trust, fence } => Ok(Reply::Updated(
            crate::moves::store::trust_authorized(db, &trust, &fence)?,
        )),
        Request::Current(id) => {
            let payload: String = db.query_row(
                "SELECT payload FROM delivery_controls WHERE id=?1",
                [&id],
                |row| row.get(0),
            )?;
            let step: Step = serde_json::from_str(&payload)?;
            Ok(Reply::Updated(current(db, &step, true)?))
        }
        Request::Find {
            unit,
            launch,
            session,
            kind,
            fingerprint,
            choice,
        } => {
            let payload:Option<String>=db.query_row("SELECT payload FROM delivery_controls WHERE unit=?1 AND launch=?2 AND session IS ?6 AND kind=?3 AND (kind='interrupt' OR fingerprint=?4) AND (confirmed=0 OR choice IS ?5) ORDER BY CASE WHEN kind='interrupt' THEN 1 ELSE confirmed END,rowid DESC LIMIT 1",params![unit,launch,kind,fingerprint,choice.map(|choice|integer(choice as u64)).transpose()?,session.unwrap_or_default()],|row|row.get(0)).optional()?;
            Ok(Reply::Result(
                payload
                    .map(|payload| serde_json::from_str(&payload))
                    .transpose()?
                    .unwrap_or(Value::Null),
            ))
        }
        Request::Intent(mut step) => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let fence = &step.fence;
            if let Some(trust) = &step.move_trust {
                if move_control(&tx, &trust.key.move_id)?.is_some()
                    || !crate::moves::store::trust_authorized(&tx, trust, fence)?
                    || step.kind != "dialog"
                    || step.key != "Enter"
                    || step.choice != Some(1)
                    || !step.startup_trust
                {
                    return Err(Error::Refused);
                }
            } else {
                crate::units::move_hooks::require_input_available(&tx, &fence.unit)?;
            }
            let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND session_id IS ?3 AND revision=?4 AND closed IS NULL AND phase='live')",params![fence.unit,fence.launch,fence.session,integer(fence.unit_revision)?],|row|row.get(0))?;
            let authorized: bool = if step.move_trust.is_some() {
                tx.query_row("SELECT EXISTS(SELECT 1 FROM units u JOIN operations o ON o.id=u.operation_id WHERE u.id=?1 AND o.id=?2)", params![fence.unit,step.operation], |row|row.get(0))?
            } else {
                tx.query_row("SELECT EXISTS(SELECT 1 FROM operations o JOIN delivery_jobs j ON j.operation=o.id JOIN meta m ON m.singleton=1 WHERE o.id=?1 AND j.armed=1 AND o.policy_revision=m.policy_revision)",[&step.operation],|row|row.get(0))?
            };
            let before_session = step.move_trust.is_none() && fence.session.is_none();
            let startup_observed = !step.startup_trust || before_session || tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM runtime_observations WHERE unit=?1 AND launch=?2 AND session IS ?3 AND revision=?4 AND json_extract(data,'$.observation.blocked.kind')='trust')",
                params![fence.unit,fence.launch,fence.session,integer(fence.revision)?], |row| row.get::<_,bool>(0),
            )?;
            if !valid
                || !startup_observed
                || !authorized
                || step.process.unit_id != fence.unit
                || step.process.launch_id != fence.launch
                || !matches!(step.key.as_str(), "Enter" | "Escape" | "Up" | "Down")
            {
                return Err(Error::RevisionChanged);
            }
            let count: u64 = tx.query_row(
                "SELECT count(*) FROM delivery_controls WHERE unit=?1 AND confirmed=0",
                [&fence.unit],
                |row| unsigned(row, 0),
            )?;
            if count >= 200 {
                return Err(Error::StoreBusy);
            }
            if step.kind == "dialog" && step.move_trust.is_none() {
                step.startup_trust |=
                    crate::units::conversation::starting(&tx, &fence.unit, &fence.launch)?;
                tx.execute(
                    "DELETE FROM delivery_controls WHERE unit=?1 AND launch=?2 AND kind='dialog' AND fingerprint=?3 AND confirmed=0 AND json_extract(payload,'$.startup_trust')=1 AND json_extract(payload,'$.move_trust') IS NULL",
                    params![fence.unit, fence.launch, step.fingerprint],
                )?;
            }
            step.id = format!("k-{}", random_hex(16)?);
            step.created_at = now;
            step.confirmed = false;
            step.conversation_revision =
                Some(crate::units::conversation::revision(&tx, &fence.unit)?);
            step.bound_session = None;
            if let Some(trust) = &mut step.move_trust {
                trust.policy_revision = Some(tx.query_row(
                    "SELECT policy_revision FROM meta WHERE singleton=1",
                    [],
                    |row| unsigned(row, 0),
                )?);
            }
            if step.move_trust.is_some() && !same_root(&tx, &step, true)? {
                return Err(Error::RevisionChanged);
            }
            tx.execute(
                "INSERT INTO delivery_controls VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,0)",
                params![
                    step.id,
                    step.operation,
                    fence.unit,
                    fence.launch,
                    fence.session.as_deref().unwrap_or_default(),
                    step.kind,
                    step.fingerprint,
                    step.choice
                        .map(|choice| integer(choice as u64))
                        .transpose()?,
                    serde_json::to_string(&step)?
                ],
            )?;
            super::store::close_receipt_owner(
                &tx,
                &fence.unit,
                "A native control attempt closed receipt attribution",
                now,
            )?;
            tx.execute("INSERT INTO delivery_input_tokens VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET token=excluded.token",params![fence.unit,step.id])?;
            if let Some(trust) = &step.move_trust {
                crate::moves::store::record_trust_control(&tx, trust, &step.id, false, now)?;
            } else {
                tx.execute("UPDATE operations SET phase='delivery_unknown',outcome='unknown',revision=revision+1,updated_at=?1 WHERE id=?2",params![integer(now)?,step.operation])?;
            }
            super::store::event(&tx, "delivery.key_intent", &step.id, 1, now)?;
            tx.commit()?;
            Ok(Reply::Result(serde_json::to_value(step)?))
        }
        Request::Confirm { id, fence } => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let payload: Option<String> = tx
                .query_row(
                    "SELECT payload FROM delivery_controls WHERE id=?1",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(payload) = payload else {
                return Ok(Reply::Updated(false));
            };
            let mut step: Step = serde_json::from_str(&payload)?;
            let session = step.bound_session.as_ref().or(step.fence.session.as_ref());
            let valid:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM units WHERE id=?1 AND launch_id=?2 AND session_id IS ?3 AND closed IS NULL)",params![fence.unit,fence.launch,session],|row|row.get(0))?;
            let same_conversation = match step.conversation_revision {
                Some(revision) => {
                    crate::units::conversation::revision(&tx, &fence.unit)? == revision
                }
                None => true,
            };
            let bound_current = step.bound_session.is_none() || tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM units u JOIN unit_launches l ON l.id=u.launch_id JOIN launch_roots r ON r.launch_id=l.root_launch JOIN operations o ON o.id=?1 JOIN meta m ON m.singleton=1 WHERE u.id=?2 AND u.launch_id=?3 AND u.pane=?4 AND u.phase='live' AND r.unit_id=u.id AND r.pid=?5 AND r.native_start=?6 AND r.boot_id=?7 AND r.uid=?8 AND r.gid=?9 AND o.policy_revision=m.policy_revision)",
                params![step.operation,step.fence.unit,step.fence.launch,step.pane,step.process.pid,step.process.native_start,step.process.boot_id,step.process.uid,step.process.gid], |row| row.get::<_,bool>(0),
            )?;
            let latest: Option<String> = tx
                .query_row(
                    "SELECT token FROM delivery_input_tokens WHERE unit=?1",
                    [&fence.unit],
                    |row| row.get(0),
                )
                .optional()?;
            if !valid
                || !same_conversation
                || !bound_current
                || (step.move_trust.is_some() && !current(&tx, &step, false)?)
                || latest.as_deref() != Some(step.id.as_str())
                || step.fence.unit != fence.unit
                || step.fence.launch != fence.launch
                || (step.fence.session != fence.session
                    && !step
                        .bound_session
                        .as_ref()
                        .is_some_and(|session| fence.session.as_ref() == Some(session)))
                || step.confirmed
            {
                return Ok(Reply::Updated(false));
            }
            step.confirmed = true;
            tx.execute(
                "UPDATE delivery_controls SET payload=?1,confirmed=1 WHERE id=?2",
                params![serde_json::to_string(&step)?, id],
            )?;
            let result = json!({"unit":fence.unit,"result":if step.kind=="dialog"{"chosen"}else{"interrupted"},"chose":step.choice,"cleared":true});
            if let Some(trust) = &step.move_trust {
                crate::moves::store::record_trust_control(&tx, trust, &step.id, true, now)?;
            } else if matches!(step.key.as_str(), "Enter" | "Escape") {
                tx.execute("UPDATE operations SET phase='succeeded',outcome='confirmed',result=?1,revision=revision+1,updated_at=?2 WHERE id=?3",params![result.to_string(),integer(now)?,step.operation])?;
            }
            super::store::event(&tx, "delivery.key_confirmed", &id, 2, now)?;
            tx.commit()?;
            Ok(Reply::Updated(true))
        }
        Request::Unsent(id) => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let operation: Option<String> = tx
                .query_row(
                    "DELETE FROM delivery_controls WHERE id=?1 AND confirmed=0 AND json_extract(payload,'$.move_trust') IS NULL RETURNING operation",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(operation) = operation else {
                return Ok(Reply::Updated(false));
            };
            tx.execute("UPDATE operations SET phase='failed',outcome='not_attempted',revision=revision+1,updated_at=?1 WHERE id=?2",params![integer(now)?,operation])?;
            super::store::event(&tx, "delivery.key_unsent", &id, 2, now)?;
            tx.commit()?;
            Ok(Reply::Updated(true))
        }
    }
}

fn move_control(db: &Connection, id: &str) -> Result<Option<Step>> {
    let payload: Option<String> = db.query_row("SELECT payload FROM delivery_controls WHERE json_extract(payload,'$.move_trust.key.move_id')=?1 LIMIT 1", [id], |row|row.get(0)).optional()?;
    payload
        .map(|payload| serde_json::from_str(&payload).map_err(Error::from))
        .transpose()
}

fn same_root(db: &Connection, step: &Step, before_effect: bool) -> Result<bool> {
    let valid: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM units u JOIN unit_launches l ON l.id=u.launch_id AND l.root_launch=l.id JOIN operations o ON o.id=u.operation_id WHERE u.id=?1 AND u.launch_id=?2 AND u.pane=?3 AND u.session_id IS ?4 AND u.phase='live' AND u.closed IS NULL AND o.id=?5 AND (u.revision=?6 OR ?7=0))", params![step.fence.unit,step.fence.launch,step.pane,step.fence.session,step.operation,integer(step.fence.unit_revision)?,before_effect], |row| row.get(0))?;
    let root = storage::load_launch_roots(db)?
        .into_iter()
        .find(|root| root.unit_id == step.fence.unit && root.launch_id == step.fence.launch);
    Ok(valid
        && root
            .as_ref()
            .map(|root| root.managed())
            .transpose()?
            .map(|root| root.process)
            == Some(step.process.managed()?.process))
}

fn current(db: &Connection, step: &Step, before_effect: bool) -> Result<bool> {
    let Some(trust) = &step.move_trust else {
        return Ok(false);
    };
    let token: Option<String> = db
        .query_row(
            "SELECT token FROM delivery_input_tokens WHERE unit=?1",
            [&step.fence.unit],
            |row| row.get(0),
        )
        .optional()?;
    Ok(!step.confirmed
        && trust.policy_revision
            == Some(db.query_row(
                "SELECT policy_revision FROM meta WHERE singleton=1",
                [],
                |row| unsigned(row, 0),
            )?)
        && token.as_deref() == Some(&step.id)
        && same_root(db, step, before_effect)?
        && step.conversation_revision
            == Some(crate::units::conversation::revision(db, &step.fence.unit)?)
        && crate::moves::store::trust_authorized(db, trust, &step.fence)?)
}
