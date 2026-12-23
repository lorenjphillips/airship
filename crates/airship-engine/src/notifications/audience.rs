use super::{Event, Kind};
use crate::{
    storage::Result,
    titles::{self, placeholder},
    units::lineage::unit_id,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attention {
    NeedsYou,
    Finished,
    Machine,
    Activity,
}

impl Attention {
    pub fn level(self) -> &'static str {
        match self {
            Self::NeedsYou => "urgent",
            Self::Finished | Self::Machine => "normal",
            Self::Activity => "quiet",
        }
    }
}

struct Owner {
    label: String,
    gone: bool,
}

pub(super) struct Subject {
    id: String,
    name: String,
    role: String,
    oneshot: bool,
    owner: Option<Owner>,
    requested: bool,
}

fn label(db: &Connection, id: &str, name: &str) -> Result<Option<String>> {
    let title = titles::read(db, id, &titles::key(db, id)?)?;
    if title["title_source"] == "manual"
        && let Some(title) = title["title"].as_str()
    {
        return Ok(Some(title.into()));
    }
    Ok((!placeholder(name)).then(|| name.into()))
}

fn owner(db: &Connection, parent: &str) -> Result<Owner> {
    let id = unit_id(parent);
    let saved = db
        .query_row(
            "SELECT name,closed IS NOT NULL AND coalesce(diagnostic,'') NOT LIKE 'moved to %' FROM units WHERE id=?1",
            [id],
            |row| Ok((row.get::<_, String>(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((name, gone)) = saved else {
        let label = match parent.split_once(':') {
            Some((host, _)) => format!("an orchestrator on {host}"),
            None => "its orchestrator".into(),
        };
        return Ok(Owner { label, gone: false });
    };
    let label = label(db, id, &name)?.unwrap_or_else(|| "its orchestrator".into());
    Ok(Owner { label, gone })
}

impl Subject {
    pub(super) fn find(db: &Connection, name: &str) -> Result<Option<Self>> {
        let saved = db
            .query_row(
                "SELECT u.id,u.spec,EXISTS(SELECT 1 FROM unit_jobs j WHERE j.operation=u.operation_id AND (j.command IN ('stop','close') OR j.command='restart' AND j.phase<>'finished')) FROM units u WHERE u.name=?1 ORDER BY u.closed IS NOT NULL,u.closed DESC LIMIT 1",
                [name],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((id, spec, requested)) = saved else {
            return Ok(None);
        };
        let spec: Value = serde_json::from_str(&spec)?;
        Ok(Some(Self {
            id,
            name: name.into(),
            role: spec["role"].as_str().unwrap_or("unit").into(),
            oneshot: spec["oneshot"] == true || spec["runner"].is_object(),
            owner: spec["parent"]
                .as_str()
                .map(|parent| owner(db, parent))
                .transpose()?,
            requested,
        }))
    }

    fn lane(&self) -> bool {
        self.role == "lane"
    }

    fn owned(&self) -> bool {
        self.lane() && self.owner.is_some()
    }

    fn attended(&self) -> bool {
        self.lane() && self.owner.as_ref().is_some_and(|owner| !owner.gone)
    }

    pub(super) fn title(&self, db: &Connection) -> Result<String> {
        if let Some(label) = label(db, &self.id, &self.name)? {
            return Ok(label);
        }
        let article = if self.role.starts_with(['a', 'e', 'i', 'o', 'u']) {
            "An"
        } else {
            "A"
        };
        Ok(match self.owner.as_ref().filter(|_| self.lane()) {
            Some(owner) => format!("A lane of {}", owner.label),
            None => format!("{article} {}", self.role),
        })
    }
}

pub(super) fn classify(event: &Event, subject: Option<&Subject>) -> Attention {
    use Attention::*;
    let owned = subject.is_some_and(Subject::owned);
    match event.kind {
        Kind::Decision | Kind::PermissionChanged => NeedsYou,
        Kind::Blocked | Kind::RestartGiveup if subject.is_some_and(Subject::attended) => Activity,
        Kind::Blocked | Kind::RestartGiveup => NeedsYou,
        Kind::RefreshGiveup
            if event.data["cleared"] == true && !subject.is_some_and(Subject::attended) =>
        {
            NeedsYou
        }
        Kind::Exited => match subject {
            Some(unit) if owned || unit.requested => Activity,
            Some(unit) if !unit.lane() && !unit.oneshot => NeedsYou,
            _ => Finished,
        },
        Kind::Move if !owned && event.data["failed"] == true => Machine,
        Kind::Framework if !owned => Machine,
        Kind::Framework
        | Kind::FrameworkError
        | Kind::Move
        | Kind::RefreshGiveup
        | Kind::Refreshed
        | Kind::Restarted
        | Kind::StopFailure => Activity,
    }
}

pub(super) fn requested(db: &Connection, name: &str) -> Result<bool> {
    Ok(Subject::find(db, name)?.is_some_and(|unit| unit.requested))
}

pub(super) fn overdue(db: &Connection, cutoff: i64) -> Result<Vec<(String, Event)>> {
    let mut statement = db.prepare_cached("SELECT key FROM notification_dedupe d WHERE key>='blocked:' AND key<'blocked;' AND created_at<=?1 AND NOT EXISTS(SELECT 1 FROM notification_dedupe w WHERE w.key='waiting:'||d.key)")?;
    let keys = statement
        .query_map([cutoff], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut events = Vec::new();
    for key in keys {
        let Some((name, fingerprint)) = key
            .strip_prefix("blocked:")
            .and_then(|key| key.split_once(':'))
        else {
            continue;
        };
        let blocked: Option<String> = db
            .query_row(
                "SELECT json_extract(o.data,'$.observation.blocked') FROM units u JOIN runtime_observations o ON o.unit=u.id AND o.launch=u.launch_id WHERE u.name=?1 AND u.closed IS NULL AND u.phase='live' AND json_extract(o.data,'$.observation.blocked.fingerprint')=?2",
                params![name, fingerprint],
                |row| row.get(0),
            )
            .optional()?;
        let Some(blocked) = blocked else { continue };
        let blocked: Value = serde_json::from_str(&blocked)?;
        let Some(subject) = Subject::find(db, name)?.filter(Subject::owned) else {
            continue;
        };
        let owner = subject.owner.as_ref().map_or("", |owner| &owner.label);
        let text = blocked["text"].as_str().unwrap_or_default();
        events.push((
            subject.title(db)?,
            Event {
                kind: Kind::Blocked,
                unit: Some(name.into()),
                title: "{unit} needs you".into(),
                body: format!("Waiting over 10 minutes for {owner}. {text}"),
                key: format!("waiting:{key}"),
                data: blocked,
            },
        ));
    }
    Ok(events)
}
