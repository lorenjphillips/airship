use super::*;
use crate::service::{
    bridge, config, delivery, runtime_cmds, settings,
    units::{
        dispatch,
        start_tests::{
            Fixture, TestResult, delegated, failure, invocation, request_key, run, service,
            service_on,
        },
    },
};
use airship_engine::{
    config::control,
    runtimes::ReadAdapter,
    transport::inventory::{self, Reply, Request as Trust},
};
use std::{fs, os::unix::fs::PermissionsExt};

fn request(command: CommandId, arguments: Value) -> TestResult<Invocation> {
    Ok(Invocation {
        command,
        arguments: serde_json::from_value(arguments)?,
        options: Default::default(),
    })
}

#[test]
fn invalid_tier_sets_never_remove_the_existing_definition() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let path = service.home.join("config.json");
        let mut original: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        original["self"] = json!("destination");
        original["tiers"]["review"] = json!({"use":"keep"});
        std::fs::write(&path, original.to_string())?;
        for definition in [
            None,
            Some(Value::Null),
            Some(json!({"use":"replace"})),
            Some(json!([])),
            Some(json!(1)),
            Some(json!(false)),
            Some(json!("null")),
            Some(json!("[]")),
            Some(json!("{")),
            Some(json!(r#"{"effort":{"stub":false}}"#)),
            Some(json!(r#"{"options":null}"#)),
            Some(json!(r#"{"options":[{}]}"#)),
            Some(json!(r#"{"options":[["stub","model",null,null]]}"#)),
        ] {
            let mut operator = settings::service_caller(&service).await.map_err(failure)?;
            let mut edit = request(CommandId::TiersSet, json!({"name":"review"}))?;
            if let Some(value) = definition {
                edit.arguments.insert("definition".into(), value);
            }
            let result =
                config::dispatch(&service, &mut operator, &edit, Some(request_key()?)).await;
            assert_eq!(result.err().map(|e| e.code), Some("invalid_value".into()));
            let reply = crate::service::dispatch(
                &service,
                &mut operator,
                &edit,
                Some(request_key()?),
                None,
            )
            .await;
            assert_eq!(reply.err().map(|e| e.code), Some("invalid_value".into()));
            assert_eq!(std::fs::read_to_string(&path)?, original.to_string());
        }
        Ok(())
    })
}

#[test]
fn tier_batches_validate_later_edits_and_report_the_offending_option() -> TestResult {
    use airship_engine::config::{
        document::Document,
        write::{Action, Edit},
    };
    let fixture = Fixture::new()?;
    let edit = |key: &str, value| Edit {
        key: key.into(),
        value: Some(value),
        host: None,
    };
    let validate = |edits| {
        let document = Document::load(&fixture.0)?;
        crate::service::tiers::validate(document, &Action::Batch(edits))
    };
    let base = edit("models.synthetic.default.model", json!("base"));
    let tier = edit("tiers.review.synthetic.model", json!("tier"));
    let invalid = edit(
        "hosts.local.tiers.review",
        json!({"options":[{"runtime":"synthetic","model":"ok"},{}]}),
    );
    let invalid_option = validate(vec![base.clone(), invalid])
        .err()
        .ok_or("invalid option accepted")?;
    assert_eq!(
        invalid_option.details["key"],
        "hosts.local.tiers.review.options[1]"
    );
    let mapping = edit("role_tiers.agent", json!("review"));
    validate(vec![mapping, tier]).map_err(failure)?;
    let stale = edit("role_tiers.removed", json!("review"));
    let refusal = validate(vec![base, stale])
        .err()
        .ok_or("unknown role accepted")?;
    assert_eq!(refusal.details["key"], "role_tiers.removed");
    assert!(
        refusal
            .hint
            .is_some_and(|hint| hint.contains("airship tiers role removed"))
    );
    let mut document = Document::load(&fixture.0).map_err(failure)?;
    document.raw["role_tiers"] = json!({"removed":"review","other":"review"});
    let reset = Edit {
        key: "role_tiers.removed".into(),
        value: None,
        host: None,
    };
    crate::service::tiers::validate(document, &Action::Edit(reset)).map_err(failure)?;
    Ok(())
}

#[test]
fn tier_limit_checks_host_writes_but_permits_listing_launch_and_repair() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let mut operator = settings::service_caller(&service).await.map_err(failure)?;
        let path = service.home.join("config.json");
        let tiers: serde_json::Map<_, _> =
            (0..28).map(|i| (format!("extra-{i}"), json!({}))).collect();
        let mut config = json!({"self":"destination","framework":"default","hosts":{"destination":{}},"tiers":tiers});
        std::fs::write(&path, config.to_string())?;
        for (command, args) in [
            (
                CommandId::ConfigSet,
                json!({"key":"hosts.destination.tiers.extra","value":"{}"}),
            ),
            (CommandId::TiersRole, json!({"role":"gate","tier":"fast"})),
        ] {
            let result = config::dispatch(
                &service,
                &mut operator,
                &request(command, args)?,
                Some(request_key()?),
            )
            .await;
            assert_eq!(result.err().map(|e| e.code), Some("invalid_value".into()));
        }
        config["tiers"]["extra"] = json!({});
        std::fs::write(&path, config.to_string())?;
        for (name, refused) in [("extra-0", false), ("another", true)] {
            let edit = request(
                CommandId::TiersSet,
                json!({"name":name,"definition":r#"{"use":"changed"}"#}),
            )?;
            let result =
                config::dispatch(&service, &mut operator, &edit, Some(request_key()?)).await;
            assert_eq!(
                result.err().map(|e| e.code),
                refused.then(|| "invalid_value".to_owned())
            );
        }
        let edit = request(
            CommandId::ConfigSet,
            json!({"key":"hosts.destination.tiers.extra-0","value":r#"{"use":"host"}"#}),
        )?;
        config::dispatch(&service, &mut operator, &edit, Some(request_key()?))
            .await
            .map_err(failure)?;
        let list = request(CommandId::TiersLs, json!({}))?;
        let (listing, _) =
            crate::service::framework_cmds::dispatch(&service, &mut operator, &list, None)
                .await
                .map_err(failure)?;
        assert_eq!(listing["tiers"].as_array().map(Vec::len), Some(33));
        assert_eq!(listing["warnings"][0]["code"], "tier_limit_exceeded");
        let mut start = invocation(&fixture.0);
        start.options.insert("dry_run".into(), json!(true));
        dispatch(&service, &mut operator, &start, Some(request_key()?))
            .await
            .map_err(failure)?;
        let remove = request(CommandId::TiersRm, json!({"name":"extra"}))?;
        config::dispatch(&service, &mut operator, &remove, Some(request_key()?))
            .await
            .map_err(failure)?;
        let (listing, _) =
            crate::service::framework_cmds::dispatch(&service, &mut operator, &list, None)
                .await
                .map_err(failure)?;
        assert_eq!(listing["tiers"].as_array().map(Vec::len), Some(32));
        assert!(listing["warnings"].is_null());
        Ok(())
    })
}

#[test]
fn remote_units_propose_and_only_an_operator_answer_applies() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let path = service.home.join("config.json");
        let config =
            json!({"self":"destination","framework":"none","hosts":{"destination":{"slots":20}}});
        std::fs::write(&path, config.to_string())?;
        let slots = || -> TestResult<Value> {
            let saved: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            Ok(saved["hosts"]["destination"]["slots"].clone())
        };
        let set = |slots: u64| {
            request(
                CommandId::HostSet,
                json!({"id":"destination","slots":slots}),
            )
        };
        let answer = |id: &Value, choice: (&str, Value)| {
            request(
                CommandId::Answer,
                json!({"id":id,choice.0:choice.1,"operator":true}),
            )
        };
        let (mut unit, _origin, _destination) =
            delegated(&fixture.0, false, Default::default()).await?;
        let mut operator = settings::service_caller(&service).await.map_err(failure)?;
        let mut dry = set(3)?;
        dry.options.insert("dry_run".into(), json!(true));
        let (preview, _) = config::dispatch(&service, &mut unit, &dry, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert_eq!(preview["would_propose"], true);
        let (proposed, _) = config::dispatch(&service, &mut unit, &set(3)?, Some(request_key()?))
            .await
            .map_err(failure)?;
        let change = "airship host set destination --slots 3";
        assert_eq!(proposed["proposed"], true);
        assert_eq!(proposed["change"], change);
        assert_eq!(proposed["decision"]["action"]["summary"], change);
        let asker = &proposed["decision"]["asker"];
        assert_eq!(
            (&asker["caller_host"], &asker["via_unit"]),
            (&json!("origin"), &json!("parent-unit"))
        );
        assert!(
            asker["label"]
                .as_str()
                .is_some_and(|label| label.starts_with("settings-"))
        );
        assert_eq!(slots()?, 20);
        let id = &proposed["decision"]["id"];
        let accept = answer(id, ("accept", json!(true)))?;
        let refused = delivery::dispatch(&service, &mut unit, &accept, Some(request_key()?)).await;
        assert_eq!(refused.err().map(|e| e.code), Some("operator_only".into()));
        for choice in [("choose", json!(1)), ("text", json!("Apply change"))] {
            let copied = answer(id, choice)?;
            let copied = delivery::dispatch(&service, &mut operator, &copied, Some(request_key()?));
            assert_eq!(
                copied.await.err().map(|e| e.code),
                Some("operator_only".into())
            );
        }
        let mut reader = settings::service_caller(&service).await.map_err(failure)?;
        reader.narrow(&identity::CallerHints {
            restrictions: identity::Restrictions {
                read_only: true,
                ..Default::default()
            },
            ..Default::default()
        });
        let refused =
            delivery::dispatch(&service, &mut reader, &accept, Some(request_key()?)).await;
        assert_eq!(refused.err().map(|e| e.code), Some("operator_only".into()));
        assert_eq!(slots()?, 20);
        let once = request_key()?;
        let (approved, _) =
            delivery::dispatch(&service, &mut operator, &accept, Some(once.clone()))
                .await
                .map_err(failure)?;
        assert_eq!(approved["decision"]["answer"], format!("Applied: {change}"));
        assert_eq!(slots()?, 3);
        let (replayed, _) = delivery::dispatch(&service, &mut operator, &accept, Some(once))
            .await
            .map_err(failure)?;
        assert_eq!(replayed["decision"], approved["decision"]);
        let (second, _) = config::dispatch(&service, &mut unit, &set(9)?, Some(request_key()?))
            .await
            .map_err(failure)?;
        let reject = answer(&second["decision"]["id"], ("text", json!("Not now")))?;
        let (rejected, _) =
            delivery::dispatch(&service, &mut operator, &reject, Some(request_key()?))
                .await
                .map_err(failure)?;
        assert_eq!(rejected["decision"]["status"], "answered");
        assert_eq!(slots()?, 3);
        let secret = request(
            CommandId::ConfigSet,
            json!({"key":"providers.relay","value":"{}"}),
        )?;
        let denied = config::dispatch(&service, &mut unit, &secret, Some(request_key()?)).await;
        assert_eq!(denied.err().map(|e| e.code), Some("operator_only".into()));
        let tier = request(
            CommandId::TiersSet,
            json!({"name":"review","definition":r#"{"options":[{"runtime":"stub","model":"m-1"}]}"#}),
        )?;
        let (pending, _) = config::dispatch(&service, &mut unit, &tier, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert_eq!(pending["proposed"], true);
        let read = || -> TestResult<Value> { Ok(serde_json::from_slice(&std::fs::read(&path)?)?) };
        assert!(read()?["tiers"].is_null());
        let accept = answer(&pending["decision"]["id"], ("accept", json!(true)))?;
        delivery::dispatch(&service, &mut operator, &accept, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert_eq!(read()?["tiers"]["review"]["options"][0]["model"], "m-1");
        let option = json!({"runtime":"stub","model":"'".repeat(1024)});
        let definition = json!({"options":vec![option; 16]});
        let large = request(
            CommandId::TiersSet,
            json!({"name":"large","definition":definition.to_string()}),
        )?;
        let (pending, _) = config::dispatch(&service, &mut unit, &large, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert!(
            pending["change"]
                .as_str()
                .is_some_and(|summary| summary.len() > 32768)
        );
        let accept = answer(&pending["decision"]["id"], ("accept", json!(true)))?;
        delivery::dispatch(&service, &mut operator, &accept, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert_eq!(read()?["tiers"]["large"], definition);
        let odd = json!({"key":"notify.k","value":"a&&b \u{1b}[2K\u{202e}'"});
        let odd = settings::summary(&request(CommandId::ConfigSet, odd)?);
        assert_eq!(
            odd,
            "airship config set notify.k $'a&&b \\u001b[2K\\u202e\\''"
        );
        let (direct, _) = config::dispatch(&service, &mut operator, &set(4)?, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert!(direct["proposed"].is_null());
        assert_eq!(slots()?, 4);
        Ok(())
    })
}

#[test]
fn unit_model_changes_become_proposals() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut service = service(&fixture.0).await?;
        if let Some(context) = &mut service.units {
            let codex = airship_engine::runtimes::ReadAdapter::Codex;
            context.read_adapters.insert("codex".into(), codex);
        }
        let config = json!({"self":"destination","framework":"none","hosts":{"destination":{}}});
        std::fs::write(service.home.join("config.json"), config.to_string())?;
        let before = std::fs::read(service.home.join("config.json"))?;
        let (mut unit, _origin, _destination) =
            delegated(&fixture.0, false, Default::default()).await?;
        for (command, arguments) in [
            (
                CommandId::ModelsUse,
                json!({"runtime":"codex","model":"m-1","role":"default"}),
            ),
            (
                CommandId::ModelsCtx,
                json!({"runtime":"codex","limit":"350k"}),
            ),
        ] {
            let invocation = request(command, arguments)?;
            let key = Some(request_key()?);
            let (proposed, _) =
                crate::service::runtime_cmds::model_write(&service, &mut unit, &invocation, key)
                    .await
                    .map_err(failure)?;
            assert_eq!(proposed["proposed"], true, "{proposed}");
        }
        assert_eq!(std::fs::read(service.home.join("config.json"))?, before);
        Ok(())
    })
}

#[test]
fn tier_options_must_suit_roles_that_inherit_the_tier() -> TestResult {
    use airship_engine::config::write::Edit;
    let fixture = Fixture::new()?;
    let home = &fixture.0;
    let bin = home.join("frameworks/sample/bin");
    fs::create_dir_all(&bin)?;
    fs::write(bin.join("work"), "#!/bin/sh\n")?;
    fs::set_permissions(bin.join("work"), fs::Permissions::from_mode(0o755))?;
    let framework = json!({
        "api":1,"name":"sample","summary":"Synthetic framework","version":"1.0.0",
        "requires_core":">=1.0,<2",
        "roles":{
            "work":{"kind":"lane","runtime":"fixture","tier":"normal"},
            "script":{"kind":"lane","runtime":"none","run":"bin/work","tier":"quiet"},
            "open":{"kind":"lane","tier":"free"}
        },
        "tiers":{"default":"normal","order":["normal","quiet","free"],
            "levels":{"normal":{},"quiet":{},"free":{}}}
    });
    fs::write(
        home.join("frameworks/sample/framework.json"),
        framework.to_string(),
    )?;
    let options = |runtime: &str| json!({"options":[{"runtime":runtime,"model":"m-1"}]});
    let check = |config: &Value, key: &str, value: Option<Value>| -> TestResult<Option<Value>> {
        fs::write(home.join("config.json"), config.to_string())?;
        let edit = Edit {
            key: key.into(),
            value,
            host: None,
        };
        let document = Document::load(home).map_err(failure)?;
        let refusal = crate::service::tiers::validate(document, &Action::Edit(edit)).err();
        Ok(refusal.map(|e| {
            assert_eq!(e.code, "invalid_value");
            e.details["key"].clone()
        }))
    };
    let mut config = json!({"self":"box","hosts":{"box":{}},"framework":"sample"});
    for (key, runtime, refused) in [
        ("tiers.normal", "fixture", None),
        ("tiers.normal", "other", Some("tiers.normal.options")),
        ("tiers.quiet", "fixture", Some("tiers.quiet.options")),
        ("tiers.free", "other", None),
        (
            "hosts.box.tiers.normal",
            "other",
            Some("hosts.box.tiers.normal.options"),
        ),
    ] {
        assert_eq!(
            check(&config, key, Some(options(runtime)))?,
            refused.map(|key| json!(key)),
            "{key} {runtime}"
        );
    }
    config["role_tiers"] = json!({"work":"free"});
    config["tiers"] = json!({"normal":options("other")});
    assert_eq!(
        check(&config, "role_tiers.work", None)?,
        Some(json!("tiers.normal.options"))
    );
    config["role_tiers"] = json!({});
    assert_eq!(
        check(&config, "tiers.free", Some(json!({"use":"later"})))?,
        None
    );
    assert_eq!(check(&config, "tiers.normal", None)?, None);
    assert_eq!(
        check(&config, "tiers.normal", Some(options("another")))?,
        Some(json!("tiers.normal.options"))
    );
    Ok(())
}

#[test]
fn percent_context_limits_save_and_resolve() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut service = service(&fixture.0).await?;
        let context = service.units.as_mut().ok_or("missing unit context")?;
        context
            .read_adapters
            .insert("claude".into(), ReadAdapter::Claude);
        let path = service.home.join("config.json");
        let config = json!({"self":"destination","framework":"none","hosts":{"destination":{}}});
        fs::write(&path, config.to_string())?;
        let mut operator = settings::service_caller(&service).await.map_err(failure)?;
        for (limit, saved) in [
            ("70%", json!(70)),
            ("62.5%", json!(62.5)),
            ("0.57", json!(57)),
            ("0.575", json!(57.5)),
        ] {
            let edit = request(
                CommandId::ModelsCtx,
                json!({"runtime":"claude","limit":limit}),
            )?;
            let key = Some(request_key()?);
            runtime_cmds::model_write(&service, &mut operator, &edit, key)
                .await
                .map_err(failure)?;
            let stored: Value = serde_json::from_slice(&fs::read(&path)?)?;
            assert_eq!(stored["context"]["claude"]["limit_pct"], saved);
        }
        Ok(())
    })
}

struct Host {
    service: Arc<Service>,
    bin: PathBuf,
}

impl Host {
    async fn new(root: &Path, host: &str, ssh: &str) -> TestResult<Self> {
        let root = root.join(host);
        let bin = root.join("bin");
        fs::create_dir_all(&bin)?;
        fs::write(bin.join("ssh"), format!("#!/bin/sh\n{ssh}\n"))?;
        fs::set_permissions(bin.join("ssh"), fs::Permissions::from_mode(0o700))?;
        let service = Arc::new(service_on(&root, host).await?);
        bridge::SEARCH_PATHS
            .lock()
            .map_err(|_| "search path registry poisoned")?
            .insert(service.home.clone(), bin.clone());
        Ok(Self { service, bin })
    }

    async fn trust(&self, peer: &Self) -> TestResult {
        let Reply::Identity(enrollment) =
            inventory::request(&peer.service.writer, Trust::InitializeIdentity).await?
        else {
            return Err("identity missing".into());
        };
        inventory::request(&self.service.writer, Trust::InitializeIdentity).await?;
        inventory::request(&self.service.writer, Trust::Enroll(enrollment)).await?;
        Ok(())
    }

    fn listen(&self, socket: &Path) -> TestResult {
        let listener = UnixListener::bind(socket)?;
        let service = self.service.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(bridge::inbound(stream, service.clone()));
            }
        });
        Ok(())
    }

    fn read(&self, name: &str) -> TestResult<Value> {
        Ok(serde_json::from_slice(&fs::read(
            self.service.home.join(name),
        )?)?)
    }

    async fn publish(&self) -> TestResult {
        let service = &self.service;
        let own = settings::service_caller(service).await.map_err(failure)?;
        let reply = service.writer.submit(DbRequest::ConfigWrite(Request {
            authorization: Authorization::for_caller(&own, false, None)?,
            generation: service.generation.clone(),
            key: RequestKey::generate(SystemClock.now())?,
            action: Action::Push { host: None },
            dry_run: false,
        }));
        let DbReply::ConfigWritten(_) = reply.await? else {
            return Err("publication missing".into());
        };
        Ok(())
    }

    async fn pending(&self, request: control::Request) -> TestResult<Vec<String>> {
        let reply = self
            .service
            .writer
            .submit(DbRequest::ConfigControl(request));
        let DbReply::ConfigControlled(rows) = reply.await? else {
            return Err("pending pushes missing".into());
        };
        let rows = rows.as_array().ok_or("pending rows")?;
        Ok(rows
            .iter()
            .filter_map(|row| row["host"].as_str().map(String::from))
            .collect())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Ok(mut paths) = bridge::SEARCH_PATHS.lock() {
            paths.retain(|_, bin| *bin != self.bin);
        }
    }
}

fn peer_hosts(home: &Path, peers: &[&str]) -> TestResult {
    let mut hosts = json!({"box-a":{"ssh":"box-a"}});
    for peer in peers {
        hosts[*peer] = json!({"ssh":peer});
    }
    let config = json!({"self":"box-a","framework":"none","hosts":hosts});
    Ok(fs::write(home.join("config.json"), config.to_string())?)
}

#[test]
fn a_worker_forwards_proposals_and_approval_pushes_back_to_it() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let root = &fixture.0;
        let connect = |socket: &str| format!("exec nc -U '{}'", root.join(socket).display());
        let controller = Host::new(root, "box-a", &connect("b")).await?;
        let worker = Host::new(root, "box-b", &connect("a")).await?;
        controller.trust(&worker).await?;
        worker.trust(&controller).await?;
        controller.listen(&root.join("a"))?;
        worker.listen(&root.join("b"))?;
        peer_hosts(&controller.service.home, &["box-b"])?;
        let published = Document::load(&controller.service.home)
            .and_then(|document| document.host_document("box-b", 1, "", &controller.service.home))
            .map_err(failure)?;
        fs::remove_file(worker.service.home.join("config.json"))?;
        let enrolled = worker.service.home.join("host.json");
        fs::write(&enrolled, published.to_string())?;

        let set = request(CommandId::HostSet, json!({"id":"box-b","slots":"3"}))?;
        let mut operator = settings::service_caller(&worker.service)
            .await
            .map_err(failure)?;
        let (mut remote, _origin, _destination) =
            delegated(root, false, Default::default()).await?;
        let refused =
            config::dispatch(&worker.service, &mut remote, &set, Some(request_key()?)).await;
        assert_eq!(refused.err().map(|e| e.code), Some("not_controller".into()));
        let mut orphan = published.clone();
        orphan["controller"] = json!("");
        fs::write(&enrolled, orphan.to_string())?;
        let refused =
            config::dispatch(&worker.service, &mut operator, &set, Some(request_key()?)).await;
        assert_eq!(refused.err().map(|e| e.code), Some("not_controller".into()));
        fs::write(&enrolled, published.to_string())?;

        let (proposed, _) =
            config::dispatch(&worker.service, &mut operator, &set, Some(request_key()?))
                .await
                .map_err(failure)?;
        assert_eq!(proposed["proposed"], true, "{proposed}");
        assert_eq!(proposed["decision"]["asker"]["caller_host"], "box-b");
        let slots = |document: &Value| document["hosts"]["box-b"]["slots"].clone();
        assert!(slots(&controller.read("config.json")?).is_null());

        let accept = request(
            CommandId::Answer,
            json!({"id":proposed["decision"]["id"],"accept":true,"operator":true}),
        )?;
        let approved = config::remote(&worker.service, &mut operator, accept, "box-a", None)
            .await
            .map_err(failure)?;
        assert_eq!(approved["pushed"], json!(["box-b"]), "{approved}");
        assert_eq!(slots(&controller.read("config.json")?), 3);
        assert_eq!(worker.read("host.json")?["host"]["slots"], 3);

        let push = request(CommandId::ConfigPush, json!({}))?;
        let partial = config::remote(&worker.service, &mut operator, push, "box-a", None)
            .await
            .err()
            .ok_or("delegated push reached another host")?;
        assert_eq!(partial.code, "partial");
        assert_eq!(
            partial.details["hosts"]["box-b"]["code"],
            "delegation_invalid"
        );
        assert_eq!(
            controller.pending(control::Request::RetryPush).await?,
            ["box-b"]
        );
        let mut own = settings::service_caller(&controller.service)
            .await
            .map_err(failure)?;
        let (pushed, stale) = config::push_pending(&controller.service, &mut own, true)
            .await
            .map_err(failure)?;
        assert_eq!((pushed, stale), (vec!["box-b".into()], vec![]));
        Ok(())
    })
}

#[test]
fn an_approval_push_stops_at_its_limit_without_delaying_untried_hosts() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let root = &fixture.0;
        let controller = Host::new(root, "box-a", "exec sleep 30").await?;
        for peer in ["box-b", "box-c"] {
            let peer = Host::new(root, peer, "exit 255").await?;
            controller.trust(&peer).await?;
        }
        let service = &controller.service;
        peer_hosts(&service.home, &["box-b", "box-c"])?;
        let (mut remote, _origin, _destination) =
            delegated(root, false, Default::default()).await?;
        controller.publish().await?;
        tokio::time::pause();
        let started = tokio::time::Instant::now();
        let pushed = config::push_approved(service, &mut remote, Duration::from_millis(300))
            .await
            .map_err(failure)?;
        assert!(pushed.is_empty());
        assert!((Duration::from_millis(300)..Duration::from_secs(1)).contains(&started.elapsed()));
        tokio::time::resume();
        assert_eq!(
            controller
                .pending(control::Request::PendingPush)
                .await?
                .len(),
            2
        );
        assert_eq!(
            controller.pending(control::Request::RetryPush).await?,
            ["box-c"]
        );
        Ok(())
    })
}

#[test]
fn an_approval_push_keeps_confirmed_hosts_when_a_later_write_fails() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let root = &fixture.0;
        let lock = root.join("box-a/service/run/owner.lock");
        let ssh = format!(
            "case \"$*\" in *box-b*) exec nc -U '{}';; esac\nmv '{}' '{}'\nexit 255",
            root.join("b").display(),
            lock.display(),
            root.join("moved.lock").display()
        );
        let controller = Host::new(root, "box-a", &ssh).await?;
        peer_hosts(&controller.service.home, &["box-b", "box-c", "box-d"])?;
        let published = Document::load(&controller.service.home)
            .and_then(|document| document.host_document("box-b", 1, "", &controller.service.home))
            .map_err(failure)?;
        for name in ["box-b", "box-c", "box-d"] {
            let peer = Host::new(root, name, "exit 255").await?;
            controller.trust(&peer).await?;
            peer.trust(&controller).await?;
            if name == "box-b" {
                peer.listen(&root.join("b"))?;
                fs::remove_file(peer.service.home.join("config.json"))?;
                fs::write(peer.service.home.join("host.json"), published.to_string())?;
            }
        }
        let service = &controller.service;
        assert!(lock.exists());
        controller.publish().await?;
        let mut own = settings::service_caller(service).await.map_err(failure)?;
        let pushed = config::push_approved(service, &mut own, Duration::from_secs(5))
            .await
            .map_err(failure)?;
        assert_eq!(pushed, ["box-b"]);
        assert!(!lock.exists());
        assert!(
            controller
                .pending(control::Request::PendingPush)
                .await
                .is_err()
        );
        Ok(())
    })
}
