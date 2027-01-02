use super::super::{audit::Background, bridge, tests::with_frozen_time};
use super::completion_tests::{finish, launch, quieted, transition};
use super::lanes_tests::{Pair, enrollment, pair, serve};
use super::remote_completion_tests::queue;
use super::start_tests::{Fixture, TestResult, failure, service_on};
use super::*;
use airship_engine::{
    transport::{AuthenticatedChannel, inventory},
    units::{Unit, session_ops},
};
use session_cmds::completions::{self, Forwarding};
use tokio::time::{Instant, advance};

mod returns;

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

async fn enroll_host(root: &Path, origin: &Service, host: &str) -> TestResult<Arc<Service>> {
    let home = root.join(host);
    std::fs::create_dir(&home)?;
    let mut peer = quieted(service_on(&home, host).await?, &home)?;
    reporting(&mut peer)?;
    let last = enrollment(&peer).await?;
    peer.generation = last.endpoint.generation.clone();
    let first = enrollment(origin).await?;
    inventory::request(&peer.writer, inventory::Request::Enroll(first)).await?;
    inventory::request(&origin.writer, inventory::Request::Enroll(last)).await?;
    let mut config: Value =
        serde_json::from_slice(&std::fs::read(origin.home.join("config.json"))?)?;
    config["hosts"][host] = json!({"ssh":host,"slots":20});
    for service in [origin, &peer] {
        config["self"] = json!(service.host);
        config["controller"] = json!(service.host);
        std::fs::write(
            service.home.join("config.json"),
            serde_json::to_vec(&config)?,
        )?;
    }
    Ok(Arc::new(peer))
}

impl Hosts {
    async fn new(root: &Path) -> TestResult<Self> {
        Self::start(root, false).await
    }

    async fn start(root: &Path, owner_at_origin: bool) -> TestResult<Self> {
        let mut pair = pair(root).await?;
        reporting(Arc::get_mut(&mut pair.origin).ok_or("shared origin")?)?;
        reporting(Arc::get_mut(&mut pair.peer).ok_or("shared peer")?)?;
        let home = if owner_at_origin {
            &pair.origin
        } else {
            &pair.peer
        };
        let owner = launch(home, "planner", None, 73).await?;

        let third = enroll_host(root, &pair.origin, "third").await?;
        std::fs::write(
            root.join("bin/ssh"),
            r#"#!/bin/sh
cd "${0%/*}/.." || exit 1
case " $* " in
*" third "*) exec /usr/bin/nc -U last ;;
*" fourth "*) exec /usr/bin/nc -U end ;;
*" peer "*) exec /usr/bin/nc -U link ;;
*) exit 1 ;;
esac
"#,
        )?;
        Ok(Self {
            pair,
            third,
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
        self.redirect_peer("third").await
    }

    async fn redirect_peer(&self, destination: &str) -> TestResult {
        units::request(
            &self.pair.peer.writer,
            Request::Transition {
                unit: self.owner.id.clone(),
                operation: self.owner.operation_id.clone(),
                phase: "closed".into(),
                diagnostic: Some(format!("moved to {destination}")),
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

    async fn observed_pass(
        &mut self,
        listener: UnixListener,
        service: Arc<Service>,
        replies: &[Option<Value>],
    ) -> TestResult<(Option<Instant>, Vec<Value>)> {
        let owner = self.owner.id.clone();
        let inspect = async {
            let inventory::Reply::Context(Some(context)) =
                inventory::request(&service.writer, inventory::Request::Open).await?
            else {
                return Err("missing host identity".into());
            };
            let mut channel = AuthenticatedChannel::accept_enrolled(
                listener.accept().await?.0,
                &context.identity,
                &context.trust,
                &context.pool,
            )
            .await?;
            let mut bodies = Vec::new();
            for reply in replies {
                let request = channel.receive_request().await?;
                let delegated = request.request();
                assert_eq!(delegated.invocation.command, CommandId::InternalLaneDone);
                assert_eq!(delegated.invocation.arguments["target"], owner);
                let body = delegated.body.as_deref().ok_or("missing input")?;
                bodies.push(serde_json::from_str::<Value>(body)?);
                let caller =
                    identity::verify_delegate(&request, &identity::Restrictions::default())?;
                let data = match reply {
                    Some(data) => data.clone(),
                    None => {
                        completions::receive(&service, &caller, &delegated.invocation, Some(body))
                            .await
                            .map_err(failure)?
                            .0
                    }
                };
                channel
                    .respond(
                        &request,
                        Message::Reply {
                            id: delegated.request_key.random.clone(),
                            exit: 0,
                            envelope: Envelope::success(
                                delegated.invocation.command.wire(),
                                &service.host,
                                data,
                            ),
                            operation_id: None,
                        },
                    )
                    .await?;
            }
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>((channel, bodies))
        };
        let mut pass = std::pin::pin!(self.pass());
        let Right(result) = race(&mut pass, inspect).await else {
            return Err("forwarding ended before the expected requests arrived".into());
        };
        let (mut channel, bodies) = result?;
        let Left(outcome) = race(pass, channel.receive_request()).await else {
            return Err("unexpected completion request".into());
        };
        let (retry, actions) = outcome?;
        assert!(actions.is_empty(), "{actions:?}");
        Ok((retry, bodies))
    }

    async fn lose_ack(&mut self, lane: &Unit) -> TestResult {
        self.pair.origin.writer.on_submission(Box::new(|request| {
            if let storage::DbRequest::Units(Request::Session(op)) = request
                && matches!(op.as_ref(), session_ops::Request::Reported(_))
            {
                return Err(storage::Error::StoreBusy);
            }
            Ok(())
        }))?;
        assert!(self.pass().await.is_err());
        assert!(!self.reported(lane).await?);
        Ok(())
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
    recover_lost_ack(false).await
}

#[tokio::test]
async fn redirected_former_owner_checks_receipts_before_forwarding_again() -> TestResult {
    recover_lost_ack(true).await
}

async fn recover_lost_ack(via_redirect: bool) -> TestResult {
    let fixture = Fixture::new()?;
    let mut hosts = Hosts::new(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        hosts.pair.connect().await?;
        let next = launch(&hosts.pair.origin, "next", Some(&hosts.owner.id), 72).await?;
        let first = if via_redirect {
            let first = launch(&hosts.pair.origin, "first", Some(&hosts.owner.id), 71).await?;
            owner_copy(&hosts.pair.origin, &hosts.owner, Some("third"))?;
            owner_copy(&hosts.third, &hosts.owner, Some("peer"))?;
            serve(&hosts.third, UnixListener::bind(fixture.0.join("last"))?).await;
            first
        } else {
            hosts.first_move("first").await?
        };
        hosts.complete(&first).await?;
        hosts.lose_ack(&first).await?;
        let prior = queue(&hosts.pair.peer, &hosts.owner).await?.messages;
        assert_eq!(prior.len(), 1);
        rusqlite::Connection::open(hosts.pair.peer.home.join("state/control.sqlite3"))?
            .execute("UPDATE delivery_queues SET payload=json_set(payload,'$.messages[0].status','delivered')", [])?;
        let destination = if via_redirect {
            let fourth = enroll_host(&fixture.0, &hosts.pair.origin, "fourth").await?;
            hosts.redirect_peer("fourth").await?;
            owner_copy(&fourth, &hosts.owner, None)?;
            serve(&fourth, UnixListener::bind(fixture.0.join("end"))?).await;
            fourth
        } else {
            hosts.second_move(false).await?;
            serve(&hosts.third, UnixListener::bind(fixture.0.join("last"))?).await;
            hosts.third.clone()
        };
        hosts.pair = boxed(|| hosts.pair.restart()).await?;
        hosts.forwarding = Forwarding::default();
        hosts.complete(&next).await?;
        if via_redirect {
            let (retry, bodies) = hosts.observed_pass(
                UnixListener::bind(fixture.0.join("link"))?, hosts.pair.peer.clone(), &[None, None],
            ).await?;
            assert_eq!(retry, None);
            assert_eq!(bodies[0], json!([]));
            let identities = bodies[1].as_array().ok_or("missing receipt lookup")?;
            assert_eq!(identities.len(), 2);
            for lane in [&first, &next] {
                assert!(identities.contains(&json!({
                    "unit_id":lane.id, "launch_id":lane.launch_id, "parent":hosts.owner.id
                })));
            }
        } else {
            hosts.pair.connect().await?;
            assert_eq!(hosts.pass().await?, (None, vec![]));
        }
        assert!(hosts.reported(&first).await?);
        assert!(hosts.reported(&next).await?);
        let delivered = queue(&destination, &hosts.owner).await?.messages;
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].text.lines().count(), 1);
        assert!(delivered[0].text.contains(&next.name));
        destination.jobs.abort().await;
        hosts.stop().await;
        Ok(())
    })).await?
}

#[tokio::test]
async fn malformed_receipts_keep_the_retry_deadline_and_cannot_redirect() -> TestResult {
    for missing in [false, true] {
        let fixture = Fixture::new()?;
        let mut hosts = Hosts::new(&fixture.0).await?;
        with_frozen_time(boxed(|| async {
            let lane = hosts.first_move("waiting").await?;
            hosts.complete(&lane).await?;
            let mut reply = json!({"retry_after_s":37, "moved_to":"third"});
            if !missing {
                reply["completions"] = json!([[lane.id, lane.launch_id], null]);
            }
            let (retry, _) = hosts
                .observed_pass(
                    UnixListener::bind(fixture.0.join("link"))?,
                    hosts.pair.peer.clone(),
                    &[Some(reply)],
                )
                .await?;
            assert_eq!(retry, Some(Instant::now() + Duration::from_secs(37)));
            assert!(!hosts.reported(&lane).await?);
            hosts.stop().await;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        }))
        .await??;
    }
    Ok(())
}

#[tokio::test]
async fn redirected_owner_can_confirm_with_additional_fields() -> TestResult {
    let fixture = Fixture::new()?;
    let mut hosts = Hosts::new(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        let lane = hosts.first_move("ready").await?;
        hosts.second_move(false).await?;
        hosts.pair.connect().await?;
        hosts.complete(&lane).await?;
        let (retry, bodies) = hosts
            .observed_pass(
                UnixListener::bind(fixture.0.join("last"))?,
                hosts.third.clone(),
                &[Some(json!({"completions":[], "version":2})), None],
            )
            .await?;
        assert_eq!(retry, None);
        assert_eq!(bodies[0], json!([]));
        assert!(hosts.reported(&lane).await?);
        assert_eq!(queue(&hosts.third, &hosts.owner).await?.messages.len(), 1);
        hosts.stop().await;
        Ok(())
    }))
    .await?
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
async fn redirect_outside_the_senders_host_set_is_refused_before_contact() -> TestResult {
    let fixture = Fixture::new()?;
    let mut hosts = Hosts::new(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        let lane = hosts.first_move("outside").await?;
        hosts.second_move(false).await?;
        let path = hosts.pair.origin.home.join("config.json");
        let mut config: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        config["hosts"]
            .as_object_mut()
            .ok_or("missing hosts")?
            .remove("third");
        std::fs::write(path, serde_json::to_vec(&config)?)?;
        hosts.pair.connect().await?;
        hosts.complete(&lane).await?;
        let last = UnixListener::bind(fixture.0.join("last"))?;
        let Left(pass) = race(hosts.pass(), last.accept()).await else {
            return Err("contacted a host outside the inventory".into());
        };
        let (retry, actions) = pass?;
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0]["host"], "peer");
        assert_eq!(actions[0]["error"]["code"], "unreachable");
        assert_eq!(retry, Some(Instant::now() + Duration::from_secs(60)));
        assert!(!hosts.reported(&lane).await?);
        hosts.stop().await;
        Ok(())
    }))
    .await?
}

#[tokio::test]
async fn redirected_host_without_the_owner_receives_only_an_empty_probe() -> TestResult {
    let fixture = Fixture::new()?;
    let mut hosts = Hosts::new(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        let lane = hosts.first_move("private").await?;
        hosts.redirect_peer("third").await?;
        hosts.pair.connect().await?;
        hosts.complete(&lane).await?;
        let last = UnixListener::bind(fixture.0.join("last"))?;
        let third = hosts.third.clone();
        let owner = hosts.owner.id.clone();
        let inspect = async {
            let inventory::Reply::Context(Some(context)) =
                inventory::request(&third.writer, inventory::Request::Open).await?
            else {
                return Err("missing third host identity".into());
            };
            let mut channel = AuthenticatedChannel::accept_enrolled(
                last.accept().await?.0,
                &context.identity,
                &context.trust,
                &context.pool,
            )
            .await?;
            let request = channel.receive_request().await?;
            let delegated = request.request();
            assert_eq!(delegated.invocation.command, CommandId::InternalLaneDone);
            assert_eq!(delegated.invocation.arguments["target"], owner);
            assert_eq!(delegated.body.as_deref(), Some("[]"));
            let caller = identity::verify_delegate(&request, &identity::Restrictions::default())?;
            let Err(missing) = completions::receive(
                &third,
                &caller,
                &delegated.invocation,
                delegated.body.as_deref(),
            )
            .await
            else {
                return Err("unknown owner accepted".into());
            };
            assert_eq!(missing.code, "unit_not_found");
            channel
                .respond(
                    &request,
                    Message::Reply {
                        id: delegated.request_key.random.clone(),
                        exit: missing.kind.code(),
                        envelope: Envelope::failure(
                            delegated.invocation.command.wire(),
                            &third.host,
                            missing,
                        ),
                        operation_id: None,
                    },
                )
                .await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(channel)
        };
        let (retry, actions) = {
            let mut pass = std::pin::pin!(hosts.pass());
            let Right(channel) = race(&mut pass, inspect).await else {
                return Err("missing probe".into());
            };
            let mut channel = channel?;
            let Left(result) = race(pass, channel.receive_request()).await else {
                return Err("sent another request after owner refusal".into());
            };
            result?
        };
        assert_eq!(retry, None);
        assert_eq!(actions[0]["error"]["code"], "unit_not_found");
        assert!(!hosts.reported(&lane).await?);
        hosts.stop().await;
        Ok(())
    }))
    .await?
}

#[tokio::test]
async fn failed_redirect_retries_at_the_recorded_host_after_the_owner_returns() -> TestResult {
    let fixture = Fixture::new()?;
    let mut hosts = Hosts::new(&fixture.0).await?;
    with_frozen_time(boxed(|| async {
        let lane = hosts.first_move("returned").await?;
        hosts.redirect_peer("third").await?;
        hosts.pair.connect().await?;
        hosts.complete(&lane).await?;
        let (retry, actions) = hosts.pass().await?;
        assert_eq!(actions[0]["host"], "third");
        assert_eq!(retry, Some(Instant::now() + Duration::from_secs(60)));
        assert!(!hosts.reported(&lane).await?);
        rusqlite::Connection::open(hosts.pair.peer.home.join("state/control.sqlite3"))?.execute(
            "UPDATE units SET phase='live',closed=NULL,launch_id=?1 WHERE id=?2",
            rusqlite::params![units::new_launch_id()?, hosts.owner.id],
        )?;
        transition(&hosts.pair.peer, &hosts.owner, "live").await?;
        advance(Duration::from_secs(60)).await;
        assert_eq!(hosts.pass().await?, (None, vec![]));
        assert!(hosts.reported(&lane).await?);
        assert_eq!(hosts.pass().await?, (None, vec![]));
        assert_eq!(
            queue(&hosts.pair.peer, &hosts.owner).await?.messages.len(),
            1
        );
        hosts.stop().await;
        Ok(())
    }))
    .await?
}

#[tokio::test]
async fn redirect_and_probe_share_the_original_deadline() -> TestResult {
    async fn answer(
        stream: UnixStream,
        listener: UnixListener,
        service: Arc<Service>,
        delay: Duration,
    ) {
        advance(delay).await;
        let peer = service.clone();
        service
            .jobs
            .spawn(async move {
                let _ = bridge::inbound(stream, peer).await;
            })
            .await;
        serve(&service, listener).await;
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
        let (retry, actions) = {
            let mut pass = std::pin::pin!(hosts.pass());
            let slow = async {
                answer(link.accept().await?.0, link, peer, Duration::from_secs(3)).await;
                last.accept().await
            };
            let Right(connection) = race(&mut pass, slow).await else {
                return Err("forwarding ended before contacting the third host".into());
            };
            answer(connection?.0, last, third, Duration::from_millis(2001)).await;
            pass.await?
        };
        assert_eq!(actions[0]["host"], "third");
        assert_eq!(retry, Some(Instant::now() + Duration::from_secs(60)));
        assert!(!hosts.reported(&lane).await?);
        while !bridge::health::reached_since(&hosts.pair.origin.home, "third", started) {
            tokio::task::yield_now().await;
        }
        advance(Duration::from_secs(60)).await;
        assert_eq!(hosts.pass().await?, (None, vec![]));
        assert!(hosts.reported(&lane).await?);
        assert_eq!(queue(&hosts.third, &hosts.owner).await?.messages.len(), 1);
        hosts.stop().await;
        Ok(())
    }))
    .await?
}
