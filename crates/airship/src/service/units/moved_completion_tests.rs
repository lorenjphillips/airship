use super::super::{audit::Background, bridge, tests::with_frozen_time};
use super::completion_tests::{finish, launch, quieted, transition};
use super::lanes_tests::{Pair, enrollment, pair, serve};
use super::remote_completion_tests::queue;
use super::start_tests::{Fixture, TestResult, failure, service_on};
use super::*;
use airship_engine::{
    transport::inventory,
    units::{Unit, session_ops},
};
use session_cmds::completions::{self, Forwarding};
use tokio::time::{Instant, advance};

struct Hosts {
    pair: Pair,
    third: Arc<Service>,
    owner: Unit,
    forwarding: Forwarding,
}

fn reporting(service: &mut Service) -> TestResult {
    let context = service.units.as_mut().ok_or("missing context")?;
    context.framework = "default".into();
    context
        .read_adapters
        .insert("stub".into(), context.runtimes["stub"].read_adapter());
    Ok(())
}

fn owner_copy(service: &Service, owner: &Unit, moved_to: Option<&str>) -> TestResult {
    let db = rusqlite::Connection::open(service.home.join("state/control.sqlite3"))?;
    let started = i64::try_from(now())?;
    db.execute(
        "INSERT INTO units VALUES(?1,?2,?3,?4,?5,NULL,NULL,?6,?7,1,?8,?9,'move')",
        rusqlite::params![
            owner.id,
            owner.name,
            service.host,
            serde_json::to_string(&owner.spec)?,
            units::new_launch_id()?,
            if moved_to.is_some() { "closed" } else { "live" },
            moved_to.map(|host| format!("moved to {host}")),
            started,
            moved_to.map(|_| started)
        ],
    )?;
    Ok(())
}

impl Hosts {
    async fn new(root: &Path) -> TestResult<Self> {
        let mut pair = pair(root).await?;
        reporting(Arc::get_mut(&mut pair.origin).ok_or("shared origin")?)?;
        reporting(Arc::get_mut(&mut pair.peer).ok_or("shared peer")?)?;
        let owner = launch(&pair.peer, "planner", None, 73).await?;

        let home = root.join("third");
        std::fs::create_dir(&home)?;
        let mut third = quieted(service_on(&home, "third").await?, &home)?;
        reporting(&mut third)?;
        let last = enrollment(&third).await?;
        third.generation = last.endpoint.generation.clone();
        let first = enrollment(&pair.origin).await?;
        inventory::request(&third.writer, inventory::Request::Enroll(first)).await?;
        inventory::request(&pair.origin.writer, inventory::Request::Enroll(last)).await?;
        let mut config: Value =
            serde_json::from_slice(&std::fs::read(pair.origin.home.join("config.json"))?)?;
        config["hosts"]["third"] = json!({"ssh":"third","slots":20});
        for service in [&*pair.origin, &third] {
            config["self"] = json!(service.host);
            config["controller"] = json!(service.host);
            std::fs::write(
                service.home.join("config.json"),
                serde_json::to_vec(&config)?,
            )?;
        }
        std::fs::write(
            root.join("bin/ssh"),
            r#"#!/bin/sh
cd "${0%/*}/.." || exit 1
case " $* " in
*" third "*) exec /usr/bin/nc -U last ;;
*" peer "*) exec /usr/bin/nc -U link ;;
*) exit 1 ;;
esac
"#,
        )?;
        Ok(Self {
            pair,
            third: Arc::new(third),
            owner,
            forwarding: Forwarding::default(),
        })
    }

    async fn first_move(&self, name: &str) -> TestResult<Unit> {
        let lane = launch(&self.pair.origin, name, Some(&self.owner.id), 71).await?;
        owner_copy(&self.pair.origin, &self.owner, Some("peer"))?;
        Ok(lane)
    }

    async fn second_move(&self, cycle: bool) -> TestResult {
        owner_copy(&self.third, &self.owner, cycle.then_some("peer"))?;
        units::request(
            &self.pair.peer.writer,
            Request::Transition {
                unit: self.owner.id.clone(),
                operation: self.owner.operation_id.clone(),
                phase: "closed".into(),
                diagnostic: Some("moved to third".into()),
            },
        )
        .await?;
        Ok(())
    }

    async fn complete(&self, lane: &Unit) -> TestResult {
        boxed(|| {
            finish(
                &self.pair.origin,
                lane,
                json!({"status":"done","summary":lane.name}),
            )
        })
        .await?;
        transition(&self.pair.origin, lane, "closed").await
    }

    async fn reported(&self, lane: &Unit) -> TestResult<bool> {
        let state = session_cmds::state(&self.pair.origin, &lane.id)
            .await
            .map_err(failure)?;
        Ok(state.reported_launch.as_ref() == Some(&lane.launch_id))
    }

    async fn pass(&mut self) -> TestResult<(Option<Instant>, Vec<Value>)> {
        let origin = &self.pair.origin;
        let source = completions::candidates(origin).await.map_err(failure)?;
        let mut actions = Vec::new();
        let retry = completions::forward(origin, &source, &mut self.forwarding, &mut actions)
            .await
            .map_err(failure)?;
        Ok((retry, actions))
    }

    async fn stop(self) {
        for service in [self.pair.peer, self.third] {
            service.stop.send_replace(true);
            service.jobs.abort().await;
        }
    }
}

#[tokio::test]
async fn closed_lane_follows_its_owner_across_two_moves() -> TestResult {
    let fixture = Fixture::new()?;
    let mut hosts = Hosts::new(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        let old = launch(&hosts.pair.origin, "old", Some(&hosts.owner.id), 72).await?;
        hosts.complete(&old).await?;
        rusqlite::Connection::open(hosts.pair.origin.home.join("state/control.sqlite3"))?.execute(
            "UPDATE units SET closed=(SELECT since FROM completion_forwarding) WHERE id=?1",
            [&old.id],
        )?;
        let lane = hosts.first_move("build").await?;
        hosts.second_move(false).await?;
        serve(&hosts.third, UnixListener::bind(fixture.0.join("last"))?).await;
        hosts.pair.connect().await?;
        hosts.complete(&lane).await?;
        assert_eq!(hosts.pass().await?, (None, vec![]));
        assert!(hosts.reported(&lane).await?);
        assert!(!hosts.reported(&old).await?);
        assert_eq!(hosts.pass().await?, (None, vec![]));
        assert!(
            queue(&hosts.pair.peer, &hosts.owner)
                .await?
                .messages
                .is_empty()
        );
        let delivered = queue(&hosts.third, &hosts.owner).await?.messages;
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].text.lines().count(), 1);
        hosts.stop().await;
        Ok(())
    }))
    .await?
}

#[tokio::test]
async fn lost_ack_during_move_only_redirects_unseen_launches_after_restart() -> TestResult {
    let fixture = Fixture::new()?;
    let mut hosts = Hosts::new(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        hosts.pair.connect().await?;
        let next = launch(&hosts.pair.origin, "next", Some(&hosts.owner.id), 72).await?;
        let first = hosts.first_move("first").await?;
        hosts.complete(&first).await?;
        hosts.pair.origin.writer.on_submission(Box::new(|request| {
            if let storage::DbRequest::Units(Request::Session(op)) = request
                && matches!(op.as_ref(), session_ops::Request::Reported(_))
            {
                return Err(storage::Error::StoreBusy);
            }
            Ok(())
        }))?;
        assert!(hosts.pass().await.is_err());
        assert!(!hosts.reported(&first).await?);
        let prior = queue(&hosts.pair.peer, &hosts.owner).await?.messages;
        assert_eq!(prior.len(), 1);
        rusqlite::Connection::open(hosts.pair.peer.home.join("state/control.sqlite3"))?
            .execute("UPDATE delivery_queues SET payload=json_set(payload,'$.messages[0].status','delivered')", [])?;
        hosts.second_move(false).await?;
        serve(&hosts.third, UnixListener::bind(fixture.0.join("last"))?).await;
        hosts.pair = boxed(|| hosts.pair.restart()).await?;
        hosts.forwarding = Forwarding::default();
        hosts.pair.connect().await?;
        hosts.complete(&next).await?;
        assert_eq!(hosts.pass().await?, (None, vec![]));
        assert!(hosts.reported(&first).await?);
        assert!(hosts.reported(&next).await?);
        let delivered = queue(&hosts.third, &hosts.owner).await?.messages;
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].text.lines().count(), 1);
        assert!(delivered[0].text.contains(&next.name));
        hosts.stop().await;
        Ok(())
    })).await?
}

#[tokio::test]
async fn unavailable_second_host_retries_after_a_minute() -> TestResult {
    let fixture = Fixture::new()?;
    let hosts = Hosts::new(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        let lane = hosts.first_move("late").await?;
        hosts.second_move(false).await?;
        serve(&hosts.third, UnixListener::bind(fixture.0.join("last"))?).await;
        hosts.complete(&lane).await?;
        let origin = &hosts.pair.origin;
        let mut background = Background::default();
        assert!(!background.completions(origin).await.map_err(failure)?);
        advance(Duration::from_secs(60)).await;
        assert!(background.completions(origin).await.map_err(failure)?);
        origin.jobs.drain().await;
        assert!(!hosts.reported(&lane).await?);
        hosts.pair.connect().await?;
        advance(Duration::from_secs(59)).await;
        assert!(!background.completions(origin).await.map_err(failure)?);
        assert!(queue(&hosts.third, &hosts.owner).await?.messages.is_empty());
        advance(Duration::from_secs(1)).await;
        assert!(background.completions(origin).await.map_err(failure)?);
        origin.jobs.drain().await;
        assert!(hosts.reported(&lane).await?);
        assert_eq!(queue(&hosts.third, &hosts.owner).await?.messages.len(), 1);
        hosts.stop().await;
        Ok(())
    }))
    .await?
}

#[tokio::test]
async fn redirect_cycle_leaves_the_launch_pending_for_another_pass() -> TestResult {
    let fixture = Fixture::new()?;
    let mut hosts = Hosts::new(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        let lane = hosts.first_move("waiting").await?;
        hosts.second_move(true).await?;
        serve(&hosts.third, UnixListener::bind(fixture.0.join("last"))?).await;
        hosts.pair.connect().await?;
        hosts.complete(&lane).await?;
        for _ in 0..2 {
            let (retry, actions) = hosts.pass().await?;
            assert_eq!(actions.len(), 1);
            assert_eq!(actions[0]["error"]["code"], "unreachable");
            assert_eq!(retry, Some(Instant::now() + Duration::from_secs(60)));
            assert!(!hosts.reported(&lane).await?);
            advance(Duration::from_secs(60)).await;
        }
        hosts.stop().await;
        Ok(())
    }))
    .await?
}

#[tokio::test]
async fn redirect_shares_the_deadline_and_retries_directly_at_the_learned_host() -> TestResult {
    async fn answer(listener: UnixListener, service: Arc<Service>, delay: Duration) -> TestResult {
        let (stream, _) = listener.accept().await?;
        advance(delay).await;
        let peer = service.clone();
        service
            .jobs
            .spawn(async move {
                let _ = bridge::inbound(stream, peer).await;
            })
            .await;
        serve(&service, listener).await;
        Ok(())
    }

    let fixture = Fixture::new()?;
    let mut hosts = Hosts::new(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        let lane = hosts.first_move("delayed").await?;
        hosts.second_move(false).await?;
        hosts.complete(&lane).await?;
        let link = UnixListener::bind(fixture.0.join("link"))?;
        let last = UnixListener::bind(fixture.0.join("last"))?;
        let peer = hosts.pair.peer.clone();
        let third = hosts.third.clone();
        let started = now();
        let slow = async {
            answer(link, peer, Duration::from_secs(3)).await?;
            answer(last, third, Duration::from_millis(2001)).await
        };
        let (pass, answered) = tokio::join!(hosts.pass(), slow);
        answered?;
        let (retry, actions) = pass?;
        assert_eq!(actions[0]["host"], "third");
        assert_eq!(retry, Some(Instant::now() + Duration::from_secs(60)));
        assert!(!hosts.reported(&lane).await?);
        while !bridge::health::reached_since(&hosts.pair.origin.home, "third", started) {
            tokio::task::yield_now().await;
        }
        hosts.pair.peer.jobs.abort().await;
        advance(Duration::from_secs(60)).await;
        assert_eq!(hosts.pass().await?, (None, vec![]));
        assert!(hosts.reported(&lane).await?);
        assert_eq!(queue(&hosts.third, &hosts.owner).await?.messages.len(), 1);
        hosts.stop().await;
        Ok(())
    }))
    .await?
}
