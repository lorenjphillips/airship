use super::start_tests::{Fixture, TestResult, failure, invocation, request_key, run, service};
use super::*;
use airship_engine::runtimes::{
    ReadAdapter,
    accounts::{self, Account, Identity, Registry},
    roster,
};

async fn recents(service: &Service) -> TestResult<Vec<airship_engine::projects::Recent>> {
    match units::request(&service.writer, Request::Recents).await? {
        Reply::Recents(rows) => Ok(rows),
        _ => Err("recents missing".into()),
    }
}

fn operator(service: &Service) -> TestResult<VerifiedCaller> {
    let process = NativeProcessInspector.inspect(std::process::id())?;
    Ok(identity::verify_local(
        PeerCredentials {
            uid: service.uid,
            gid: process.gid,
            pid: Some(process.identity.pid),
        },
        &NativeProcessInspector,
        &scope(&service.host, service.uid, &[]),
    )?)
}

fn register(
    service: &Service,
    root: &Path,
    runtime: &str,
    names: &[&str],
    default: Option<&str>,
) -> TestResult<Vec<PathBuf>> {
    let mut registry = Registry::load(&service.home).map_err(|failure| failure.message)?;
    let mut homes = Vec::new();
    for name in names {
        let home = root.join("accounts").join(runtime).join(name);
        std::fs::create_dir_all(&home)?;
        registry
            .accounts
            .retain(|account| account.id != accounts::id(runtime, name));
        registry.accounts.push(Account {
            id: accounts::id(runtime, name),
            runtime: runtime.into(),
            name: (*name).into(),
            home: Some(home.clone()),
        });
        homes.push(home);
    }
    match default {
        Some(name) => registry
            .default
            .insert(runtime.into(), accounts::id(runtime, name)),
        None => registry.default.remove(runtime),
    };
    registry
        .save(&service.home)
        .map_err(|failure| failure.message)?;
    Ok(homes)
}

fn start(root: &Path, name: &str, request: Option<&str>) -> Invocation {
    let mut invocation = invocation(root);
    invocation.arguments.insert("name".into(), json!(name));
    if let Some(request) = request {
        invocation
            .arguments
            .insert("request_id".into(), json!(request));
    }
    invocation
}

#[test]
fn tier_options_respect_role_runtime_constraints_before_probing() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let context = service.units.as_ref().ok_or("missing unit context")?;
        let config = json!({"tiers":{"review":{"options":[{"runtime":"stub","model":"m"}]}}});
        for fixed in ["none", "other"] {
            let result = crate::service::tiers::select(
                &invocation(&fixture.0),
                &config,
                Some("review"),
                Some(fixed),
                &context.runtimes,
                &context.launcher,
            );
            assert_eq!(result.err().map(|e| e.code), Some("invalid_value".into()));
        }
        Ok(())
    })
}

#[test]
fn adoption_and_reparent_skip_tier_filters_and_login_probes() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let caller = operator(&service)?;
        let mut request = start(&fixture.0, "adopted", None);
        request
            .arguments
            .insert("resume".into(), json!("existing-session"));
        for runtime in ["other", "stub"] {
            let config = json!({
                "self":"destination","framework":"none","hosts":{"destination":{}},
                "role_tiers":{"agent":"review"},
                "tiers":{"review":{"options":[{"runtime":runtime,"model":"new-session"}]}}
            });
            std::fs::write(service.home.join("config.json"), config.to_string())?;
            let spec = adoption_spec(&service, &caller, &request)
                .await
                .map_err(failure)?;
            assert_eq!(spec.runtime, "stub");
            assert_eq!(spec.launch.resume_id.as_deref(), Some("existing-session"));
            assert_eq!(spec.model, None);
            assert!(!spec.inputs.tier_option);
        }
        Ok(())
    })
}

#[test]
fn start_records_recents_and_repeated_request_ids_return_the_first_unit() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let mut caller = operator(&service)?;
        let request = "0f8fad5b-d9cb-469f-a165-70867728950e";
        let (_, first) = dispatch(
            &service,
            &mut caller,
            &start(&fixture.0, "first", Some(request)),
            Some(request_key()?),
        )
        .await
        .map_err(failure)?;
        let first = first.ok_or("receipt missing")?;
        for name in ["first", "renamed"] {
            let (_, repeated) = dispatch(
                &service,
                &mut caller,
                &start(&fixture.0, name, Some(request)),
                Some(request_key()?),
            )
            .await
            .map_err(failure)?;
            let repeated = repeated.ok_or("repeated receipt missing")?;
            assert_eq!(repeated.operation.as_str(), first.operation.as_str());
            assert_eq!(repeated.job.as_deref(), Some(first.operation.as_str()));
        }
        assert_eq!(snapshot(&service).await.map_err(failure)?.units.len(), 1);
        let saved = recents(&service).await?;
        assert_eq!(saved.len(), 1);
        assert_eq!(
            saved[0].cwd,
            fixture.0.canonicalize()?.display().to_string()
        );
        assert_eq!(saved[0].runtime, "stub");
        assert_eq!(saved[0].account, "stub:default");
        assert_eq!(saved[0].uses, 1);

        register(&service, &fixture.0, "stub", &["work", "spare"], None)?;
        let mut second = start(&fixture.0, "second", None);
        second.arguments.insert("account".into(), json!("work"));
        dispatch(&service, &mut caller, &second, Some(request_key()?))
            .await
            .map_err(failure)?;
        let saved = recents(&service).await?;
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].uses, 2);
        assert_eq!(saved[0].account, "stub:work");

        register(
            &service,
            &fixture.0,
            "stub",
            &["work", "spare"],
            Some("spare"),
        )?;
        dispatch(
            &service,
            &mut caller,
            &start(&fixture.0, "defaulted", None),
            Some(request_key()?),
        )
        .await
        .map_err(failure)?;
        let saved = recents(&service).await?;
        assert_eq!(saved[0].uses, 3);
        assert_eq!(saved[0].account, "stub:spare");
        let mut missing = start(&fixture.0, "absent", None);
        missing.arguments.insert("account".into(), json!("nowhere"));
        let refused = dispatch(&service, &mut caller, &missing, Some(request_key()?))
            .await
            .err()
            .ok_or("unknown account accepted")?;
        assert_eq!(refused.code, "invalid_value");
        assert_eq!(recents(&service).await?[0].uses, 3);
        register(&service, &fixture.0, "stub", &["work", "spare"], None)?;

        let refused = dispatch(
            &service,
            &mut caller,
            &start(&fixture.0, "third", Some("bad id")),
            Some(request_key()?),
        )
        .await
        .err()
        .ok_or("invalid request id accepted")?;
        assert_eq!(refused.code, "invalid_value");
        let mut dry = start(&fixture.0, "fourth", Some("11111111-2222"));
        dry.options.insert("dry_run".into(), json!(true));
        dispatch(&service, &mut caller, &dry, Some(request_key()?))
            .await
            .map_err(failure)?;
        assert_eq!(snapshot(&service).await.map_err(failure)?.units.len(), 3);
        assert_eq!(recents(&service).await?[0].uses, 3);
        Ok(())
    })
}

#[test]
fn projects_serve_the_saved_index_and_merge_recents_without_rescanning() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let service = service(&fixture.0).await?;
        let home = fixture.0.join("account").canonicalize().or_else(|_| {
            std::fs::create_dir_all(fixture.0.join("account"))?;
            fixture.0.join("account").canonicalize()
        })?;
        std::fs::create_dir_all(home.join("code/alpha/.git"))?;
        std::fs::write(home.join("code/alpha/.git/HEAD"), "ref: refs/heads/main\n")?;
        std::fs::create_dir_all(home.join("notes"))?;
        let (listed, _) = super::super::launch::list(&service, &home, false)
            .await
            .map_err(failure)?;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "alpha");
        assert_eq!(listed[0].branch.as_deref(), Some("main"));
        assert_eq!((listed[0].uses, listed[0].last_used), (0, None));

        std::fs::create_dir_all(home.join("code/beta/.git"))?;
        let mut caller = operator(&service)?;
        dispatch(
            &service,
            &mut caller,
            &start(&home.join("notes"), "noted", None),
            Some(request_key()?),
        )
        .await
        .map_err(failure)?;
        let (listed, _) = super::super::launch::list(&service, &home, false)
            .await
            .map_err(failure)?;
        assert_eq!(
            listed
                .iter()
                .map(|project| (project.name.as_str(), project.repository, project.uses))
                .collect::<Vec<_>>(),
            [("notes", false, 1), ("alpha", true, 0)]
        );
        assert!(listed[0].last_used.is_some());
        let (refreshed, recents) = super::super::launch::list(&service, &home, true)
            .await
            .map_err(failure)?;
        assert_eq!(recents.len(), 1);
        assert_eq!(
            refreshed
                .iter()
                .map(|project| project.name.as_str())
                .collect::<Vec<_>>(),
            ["notes", "alpha", "beta"]
        );
        Ok(())
    })
}

#[test]
fn launch_options_come_from_saved_rosters_and_host_state() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut service = service(&fixture.0).await?;
        if let Some(context) = &mut service.units {
            context
                .read_adapters
                .insert("codex".into(), ReadAdapter::Codex);
        }
        let (data, _) = super::super::launch::options(&service)
            .await
            .map_err(failure)?;
        let host = &data["hosts"][0];
        assert_eq!(host["host"], "destination");
        assert_eq!(host["reachable"], true);
        assert_eq!(host["capacity"], json!({"slots": 20, "used": 0}));
        assert_eq!(host["last"], Value::Null);
        assert_eq!(host["roster_at"], Value::Null);
        assert_eq!(host["agents"][0]["account"], "codex:default");
        assert_eq!(host["agents"][0]["installed"], Value::Null);
        assert_eq!(host["agents"][0]["models"], json!([]));

        let model = roster::Model {
            provider: None,
            provider_name: None,
            id: "sample-model".into(),
            label: "Sample".into(),
            window: None,
            max_window: None,
            window_source: None,
            compact_pct: None,
            efforts: vec!["low".into(), "high".into()],
            default_effort: Some("high".into()),
            hidden: false,
            priority: 0,
            sources: vec!["native".into()],
        };
        let mut saved = serde_json::to_value(roster::Roster {
            models: vec![model],
            default_model: Some("sample-model".into()),
        })?;
        saved["_roster_at"] = json!(1_700_000_000u64);
        for (key, data) in [
            (
                "tools:codex",
                roster::tool_row(ReadAdapter::Codex, "codex", true, Some("1.2.3"), Some(true)),
            ),
            ("models:codex", saved),
        ] {
            service
                .writer
                .submit(DbRequest::RuntimeCache(roster::CacheRequest::Put {
                    key: key.into(),
                    version: "1.2.3".into(),
                    data,
                }))
                .await?;
        }
        let mut caller = operator(&service)?;
        dispatch(
            &service,
            &mut caller,
            &start(&fixture.0, "worker", None),
            Some(request_key()?),
        )
        .await
        .map_err(failure)?;
        let (data, _) = super::super::launch::options(&service)
            .await
            .map_err(failure)?;
        let host = &data["hosts"][0];
        assert_eq!(host["capacity"]["used"], 1);
        assert_eq!(host["roster_at"], 1_700_000_000u64);
        assert_eq!(host["last"]["cwd"], json!(fixture.0.canonicalize()?));
        assert_eq!(host["last"]["runtime"], "stub");
        assert_eq!(host["last"]["account"], "stub:default");
        let agent = &host["agents"][0];
        assert_eq!(agent["account"], "codex:default");
        assert_eq!(agent["default"], true);
        assert_eq!(agent["label"], "Codex");
        assert_eq!(agent["installed"], true);
        assert_eq!(agent["signed_in"], true);
        assert_eq!(agent["version"], "1.2.3");
        assert_eq!(agent["default_model"], "sample-model");
        assert_eq!(
            agent["models"],
            json!([{"id": "sample-model", "label": "Sample", "efforts": ["low", "high"],
                "default_effort": "high", "hidden": false}])
        );

        let homes = register(
            &service,
            &fixture.0,
            "codex",
            &["work", "spare", "probed"],
            Some("work"),
        )?;
        std::fs::write(
            homes[0].join("auth.json"),
            json!({"OPENAI_API_KEY": "synthetic", "tokens": null}).to_string(),
        )?;
        std::fs::write(homes[2].join("auth.json"), "not json")?;
        service
            .writer
            .submit(DbRequest::RuntimeCache(roster::CacheRequest::Put {
                key: "account:codex:probed".into(),
                version: String::new(),
                data: serde_json::to_value(Identity {
                    signed_in: Some(true),
                    email: None,
                    plan: None,
                })?,
            }))
            .await?;
        let (data, _) = super::super::launch::options(&service)
            .await
            .map_err(failure)?;
        let agents: Vec<_> = data["hosts"][0]["agents"]
            .as_array()
            .ok_or("agents missing")?
            .iter()
            .filter(|agent| agent["runtime"] == "codex")
            .map(|agent| {
                (
                    agent["account"].as_str().unwrap_or_default(),
                    agent["default"].as_bool(),
                    agent["signed_in"].as_bool(),
                    agent["default_model"].as_str(),
                )
            })
            .collect();
        assert_eq!(
            agents,
            [
                (
                    "codex:default",
                    Some(false),
                    Some(true),
                    Some("sample-model")
                ),
                (
                    "codex:probed",
                    Some(false),
                    Some(true),
                    Some("sample-model")
                ),
                (
                    "codex:spare",
                    Some(false),
                    Some(false),
                    Some("sample-model")
                ),
                ("codex:work", Some(true), Some(true), Some("sample-model")),
            ]
        );
        Ok(())
    })
}

#[test]
fn provider_models_flow_from_manual_and_endpoint_cache_to_launch_options() -> TestResult {
    assert_provider_models_in_runtime_rosters("synthetic", ReadAdapter::Codex, "responses")
}

#[test]
fn anthropic_provider_models_appear_in_claude_runtime_rosters() -> TestResult {
    assert_provider_models_in_runtime_rosters("claude", ReadAdapter::Claude, "anthropic")
}

fn assert_provider_models_in_runtime_rosters(
    runtime: &str,
    adapter: ReadAdapter,
    wire_api: &str,
) -> TestResult {
    run(async {
        use airship_engine::runtimes::providers;
        let fixture = Fixture::new()?;
        let mut service = service(&fixture.0).await?;
        let context = service.units.as_mut().ok_or("runtime context missing")?;
        context.read_adapters.insert(runtime.into(), adapter);
        let path = service.home.join("config.json");
        let mut config: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        config["providers"] = json!({"endpoint":{"id":"endpoint","name":"Example endpoint",
            "base_url":"https://example.invalid/v1","wire_api":wire_api,"models":["manual-model"]}});
        std::fs::write(&path, serde_json::to_vec(&config)?)?;
        let (manual, _) = super::super::launch::options(&service)
            .await
            .map_err(failure)?;
        let models = &manual["hosts"][0]["agents"][0]["models"];
        assert_eq!(models[0]["id"], "manual-model");
        assert_eq!(models[0]["provider"], "endpoint");
        assert_eq!(models[0]["provider_name"], "Example endpoint");
        assert_eq!(manual["hosts"][0]["agents"][0]["runtime"], runtime);
        config["models"][runtime]["default"] =
            json!({"model":"manual-model","provider":"endpoint"});
        std::fs::write(&path, serde_json::to_vec(&config)?)?;
        let (defaults, _) = super::super::launch::options(&service)
            .await
            .map_err(failure)?;
        assert_eq!(
            defaults["hosts"][0]["agents"][0]["default_model"],
            "manual-model"
        );
        assert_eq!(
            defaults["hosts"][0]["agents"][0]["default_provider"],
            "endpoint"
        );
        let (defaults, _) = super::super::runtime_cmds::dispatch(&service)
            .await
            .map_err(failure)?;
        let defaults = &defaults["runtimes"][runtime]["agent"];
        assert_eq!(defaults["provider"], "endpoint");
        assert_eq!(defaults["model"], "manual-model");
        assert_eq!(defaults["ctx_window"], Value::Null);
        assert_eq!(defaults["ctx_limit"], Value::Null);
        service
            .writer
            .submit(DbRequest::Providers(providers::Request::Save {
                id: "endpoint".into(),
                endpoint: "https://example.invalid/v1".into(),
                models: vec!["fetched-model".into(), "manual-model".into()],
            }))
            .await?;
        let (cached, _) = super::super::launch::options(&service)
            .await
            .map_err(failure)?;
        assert_eq!(
            cached["hosts"][0]["agents"][0]["models"]
                .as_array()
                .map(Vec::len),
            Some(2)
        );
        assert_eq!(
            cached["hosts"][0]["agents"][0]["models"][0]["id"],
            "fetched-model"
        );
        for (key, data) in [
            (
                format!("tools:{runtime}"),
                json!({"installed":false,"version":"fixture"}),
            ),
            (
                format!("models:{runtime}"),
                json!({"models":[],"default_model":null}),
            ),
        ] {
            service
                .writer
                .submit(DbRequest::RuntimeCache(roster::CacheRequest::Put {
                    key,
                    version: "fixture".into(),
                    data,
                }))
                .await?;
        }
        let query = Invocation {
            command: CommandId::ModelsLs,
            arguments: [("runtime".into(), json!(runtime))].into_iter().collect(),
            options: Default::default(),
        };
        let (listed, _) = super::super::runtime_cmds::runtime_reads(&service, &query)
            .await
            .map_err(failure)?;
        let listed = &listed["hosts"][0]["runtimes"][runtime]["models"];
        assert_eq!(listed.as_array().map(Vec::len), Some(2));
        assert_eq!(listed[0]["provider_name"], "Example endpoint");
        assert_eq!(
            listed[1]["sources"],
            json!(["fetched", "manual", "provider"])
        );
        config["providers"]["endpoint"]["base_url"] = json!("https://other.invalid/v1");
        std::fs::write(&path, serde_json::to_vec(&config)?)?;
        let (changed, _) = super::super::launch::options(&service)
            .await
            .map_err(failure)?;
        assert_eq!(changed["hosts"][0]["agents"][0]["models"], *models);
        config["providers"] = json!({});
        std::fs::write(&path, serde_json::to_vec(&config)?)?;
        let (removed, _) = super::super::launch::options(&service)
            .await
            .map_err(failure)?;
        assert_eq!(removed["hosts"][0]["agents"][0]["models"], json!([]));
        Ok(())
    })
}

#[test]
fn an_old_signed_out_reading_is_shown_as_unknown() -> TestResult {
    run(async {
        let fixture = Fixture::new()?;
        let mut service = service(&fixture.0).await?;
        if let Some(context) = &mut service.units {
            context
                .read_adapters
                .insert("claude".into(), ReadAdapter::Claude);
        }
        register(&service, &fixture.0, "claude", &["work"], None)?;
        let tools = |signed_in| {
            roster::tool_row(
                ReadAdapter::Claude,
                "claude",
                true,
                Some("1.2.3"),
                Some(signed_in),
            )
        };
        for (signed_in, age, login_age, expected) in [
            (false, 60, None, json!(false)),
            (false, 3600, None, Value::Null),
            (true, 3600, None, json!(true)),
            (false, 3600, Some(60), json!(false)),
            (false, 60, Some(3600), Value::Null),
        ] {
            for (key, mut data) in [
                ("tools:claude", tools(signed_in)),
                (
                    "account:claude:work",
                    json!({"signed_in":signed_in,"email":null,"plan":null}),
                ),
            ] {
                if let Some(login_age) = login_age {
                    data["login_at"] = json!(now() - login_age);
                }
                service
                    .writer
                    .submit(DbRequest::RuntimeCache(roster::CacheRequest::Put {
                        key: key.into(),
                        version: "1.2.3".into(),
                        data,
                    }))
                    .await?;
            }
            rusqlite::Connection::open(service.home.join("state/control.sqlite3"))?.execute(
                "UPDATE runtime_command_cache SET updated_at=updated_at-?1",
                [age],
            )?;
            let (data, _) = super::super::launch::options(&service)
                .await
                .map_err(failure)?;
            let agents: Vec<_> = data["hosts"][0]["agents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|agent| agent["runtime"] == "claude")
                .collect();
            assert_eq!(agents.len(), 2);
            for agent in agents {
                assert_eq!(agent["signed_in"], expected, "{agent}");
                assert_eq!(agent["installed"], true);
            }
        }
        Ok(())
    })
}
