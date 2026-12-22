use super::*;
use crate::{
    observations::{Fence, Projection, Request as Observe, store as observations},
    operations::{Authorization, InspectionScope, RequestKey},
    units::{self, Begin, Unit, session_ops, store},
};

struct Fixture(Connection);

impl Fixture {
    fn new() -> Result<Self> {
        let db = Connection::open_in_memory()?;
        storage::initialize_schema(&db)?;
        db.execute(
            "INSERT INTO meta VALUES(1,2,'local','generation',0,0,0,1000,0)",
            [],
        )?;
        Ok(Self(db))
    }

    fn begin(&mut self, command: &str, name: &str, spec: Option<Value>, now: u64) -> Result<Unit> {
        let request = Begin {
            authorization: Authorization {
                principal_key: "external:fixture".into(),
                asker_key: "label:fixture".into(),
                policy_revision: 0,
                inspect: InspectionScope::External,
            },
            generation: "generation".into(),
            key: RequestKey::generate(now)?,
            command: command.into(),
            payload: json!({"name":name}),
            name: name.into(),
            spec: spec.map(serde_json::from_value).transpose()?,
            launch_id: units::new_launch_id()?,
            slots: 20,
            heavy_slots: 20,
            settled: None,
            dry_run: false,
        };
        store::apply(&mut self.0, units::Request::Begin(Box::new(request)), now)?;
        self.unit(name)
    }

    fn unit(&self, name: &str) -> Result<Unit> {
        let saved = store::snapshot(&self.0)?.units;
        let unit = saved.into_iter().find(|unit| unit.name == name);
        unit.ok_or(Error::NotFound)
    }

    fn start(&mut self, name: &str, role: &str, parent: Option<&Unit>) -> Result<Unit> {
        let spec = json!({"role":role,"runtime":"fixture","cwd":"/fixture","tier":null,"weight":null,"model":null,"effort":null,"permissions":"ask","framework":"none","parent":parent.map(|unit| &unit.id),"tags":{},"capabilities":[],"oneshot":false,"launch":{"unit":name,"cwd":"/fixture","unit_dir":"/fixture/unit","mode":"tui","model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,"session_id":"session","resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}});
        let unit = self.begin("start", name, Some(spec), 1000)?;
        self.0
            .execute("UPDATE units SET phase='live' WHERE id=?1", [&unit.id])?;
        self.0.execute(
            "UPDATE unit_jobs SET phase='finished' WHERE operation=?1",
            [&unit.operation_id],
        )?;
        self.unit(name)
    }

    fn transition(&mut self, name: &str, phase: &str) -> Result<()> {
        let unit = self.unit(name)?;
        let request = units::Request::Transition {
            unit: unit.id,
            operation: unit.operation_id,
            phase: phase.into(),
            diagnostic: None,
        };
        store::apply(&mut self.0, request, 1010).map(|_| ())
    }

    fn health(&mut self, name: &str, giveup: bool) -> Result<()> {
        let unit = self.unit(name)?;
        let state = session_ops::State {
            exited_seen: Some(1011),
            restart_giveup: giveup,
            ..Default::default()
        };
        let request = session_ops::Request::Health {
            unit: unit.id,
            launch: unit.launch_id,
            revision: unit.revision,
            state: Box::new(state),
        };
        let request = units::Request::Session(Box::new(request));
        store::apply(&mut self.0, request, 1011).map(|_| ())
    }

    fn observe(&mut self, name: &str, blocked: Value, now: u64) -> Result<()> {
        let unit = self.unit(name)?;
        let revision =
            observations::read(&self.0, &unit.id)?.map_or(0, |saved| saved.fence.revision);
        let projection = Projection {
            fence: Fence {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                session: unit.session_id.clone(),
                unit_revision: unit.revision,
                revision,
            },
            runtime: "fixture".into(),
            data: json!({"complete":true,"observation":{"blocked":blocked}}),
        };
        let request = Observe::Commit {
            projection: Box::new(projection),
            events: vec![],
            retain: None,
            reset: false,
        };
        observations::apply(&mut self.0, request, now).map(|_| ())
    }

    fn events(&mut self) -> Result<Vec<(String, String, String)>> {
        let Reply::Events(events) = apply(&mut self.0, Request::Read { after: 0 }, 2000)? else {
            return Err(Error::Closed);
        };
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        Ok(events
            .iter()
            .map(|event| {
                (
                    text(&event["attention"]),
                    text(&event["level"]),
                    text(&event["title"]),
                )
            })
            .collect())
    }

    fn offered(&mut self, now: u64) -> Result<Vec<Value>> {
        apply(&mut self.0, Request::Escalate, now)?;
        let mut offered = Vec::new();
        while let Reply::Claimed(Some((event, _))) = apply(&mut self.0, Request::Claim, now)? {
            offered.push(event);
        }
        Ok(offered)
    }
}

fn row(attention: &str, level: &str, title: &str) -> (String, String, String) {
    (attention.into(), level.into(), title.into())
}

#[test]
fn owned_lanes_end_quietly_and_operator_lanes_finish_once() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let owner = fixture.start("planner", "orchestrator", None)?;
    for name in ["lane-5a92b1e5", "lane-6b03c2f6"] {
        fixture.start(name, "lane", Some(&owner))?;
        fixture.transition(name, "stopped")?;
    }
    fixture.health("lane-5a92b1e5", true)?;
    fixture.begin("close", "lane-6b03c2f6", None, 1012)?;
    fixture.transition("lane-6b03c2f6", "closed")?;
    let events = fixture.events()?;
    assert_eq!(events.len(), 3);
    for (attention, level, title) in events {
        assert_eq!((&*attention, &*level), ("activity", "quiet"));
        assert!(title.starts_with("A lane of planner "), "{title}");
    }
    assert!(fixture.offered(1013)?.is_empty());

    fixture.start("lane-7c14d3a7", "lane", None)?;
    fixture.transition("lane-7c14d3a7", "stopped")?;
    fixture.health("lane-7c14d3a7", false)?;
    fixture.begin("close", "lane-7c14d3a7", None, 1012)?;
    fixture.transition("lane-7c14d3a7", "closed")?;
    let events = fixture.events()?;
    assert_eq!(events[3..], [row("finished", "normal", "A lane exited")]);
    assert_eq!(fixture.offered(1014)?.len(), 1);
    Ok(())
}

#[test]
fn an_orchestrator_that_dies_needs_you_unless_it_was_stopped() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.start("asked", "orchestrator", None)?;
    fixture.begin("stop", "asked", None, 1001)?;
    fixture.transition("asked", "stopped")?;
    fixture.health("asked", false)?;
    fixture.start("died", "orchestrator", None)?;
    fixture.transition("died", "stopped")?;
    fixture.health("died", true)?;
    let expected = [
        row("activity", "quiet", "asked exited"),
        row("needs_you", "urgent", "died exited"),
        row("needs_you", "urgent", "died reached its restart limit"),
    ];
    assert_eq!(fixture.events()?, expected);
    Ok(())
}

#[test]
fn an_owned_prompt_is_raised_once_after_ten_minutes_unless_answered() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let owner = fixture.start("planner", "orchestrator", None)?;
    let open = fixture.start("lane-5a92b1e5", "lane", Some(&owner))?;
    fixture.start("answered", "lane", Some(&owner))?;
    crate::titles::input(&fixture.0, &open.id, "Private topic")?;
    let prompt = json!({"fingerprint":"menu","text":"Continue?","kind":"permission"});
    fixture.observe("lane-5a92b1e5", prompt.clone(), 1100)?;
    fixture.observe("answered", prompt.clone(), 1100)?;
    fixture.observe("answered", Value::Null, 1600)?;
    assert!(fixture.offered(1699)?.is_empty());
    let raised = fixture.offered(1700)?;
    assert_eq!(raised.len(), 1);
    assert_eq!(raised[0]["attention"], "needs_you");
    assert_eq!(raised[0]["type"], "blocked");
    assert_eq!(raised[0]["title"], "A lane of planner needs you");
    let body = raised[0]["body"].as_str().unwrap_or_default();
    assert!(body.contains("planner") && body.contains("Continue?"));
    fixture.observe("lane-5a92b1e5", prompt.clone(), 1800)?;
    assert!(fixture.offered(9000)?.is_empty());
    assert!(!format!("{:?}", fixture.events()?).contains("Private"));

    fixture.observe("lane-5a92b1e5", Value::Null, 9001)?;
    crate::titles::manual(&fixture.0, &open.id, Some("Fix search".into()))?;
    fixture.observe("lane-5a92b1e5", prompt.clone(), 9002)?;
    let raised = fixture.offered(9602)?;
    assert_eq!(raised.len(), 1);
    assert_eq!(raised[0]["title"], "Fix search needs you");

    fixture.start("helper", "agent", None)?;
    fixture.observe("helper", prompt, 9700)?;
    assert_eq!(fixture.offered(9700)?.len(), 1);
    Ok(())
}
