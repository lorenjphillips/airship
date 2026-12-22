use super::*;
use crate::mobile::{Context, http, snapshot_bytes};
use airship_protocol::public::Warning;
use std::{fs, future::ready};
use tokio::sync::Semaphore;

type TestResult = Result<(), Box<dyn std::error::Error>>;
const TOKEN: &str = "fixture-bearer";

fn enabled() -> Result<http::Routes, String> {
    http::Routes::from_plan(
        &json!({"requested_groups":["launch-read","dialog-read","launch-read"]}),
    )
    .map_err(|e| e.message)
}

async fn get(routes: &http::Routes, path: &str, token: &str) -> Result<Invocation, u16> {
    let raw = format!(
        "GET {path} HTTP/1.1\r\nHost: control.example\r\nAuthorization: Bearer {token}\r\n\r\n"
    );
    let route = http::receive(
        &mut raw.as_bytes(),
        "https://control.example",
        8765,
        TOKEN,
        routes,
    )
    .await
    .map_err(|e| e.status)?;
    assert!(!route.stream);
    Ok(route.invocation)
}

async fn request(path: &str) -> Result<Invocation, String> {
    get(&enabled()?, path, TOKEN)
        .await
        .map_err(|status| format!("{path} refused: {status}"))
}

#[tokio::test]
async fn authorization_precedes_feature_dispatch() -> TestResult {
    let enabled = enabled()?;
    let disabled = http::Routes::from_plan(&json!({})).map_err(|e| e.message)?;
    for (path, command, host) in [
        ("/v1/launch-options", CommandId::LaunchOptions, "all"),
        ("/v1/projects", CommandId::Projects, "all"),
        ("/v1/accounts?host=box%2Da", CommandId::AccountsLs, "box-a"),
    ] {
        for routes in [&enabled, &disabled] {
            assert_eq!(get(routes, path, "wrong").await, Err(401));
        }
        assert_eq!(get(&disabled, path, TOKEN).await, Err(404));
        let read = request(path).await?;
        assert!(supports(read.command));
        assert_eq!(read.command, command);
        assert_eq!(json!(read.options), json!({"host":host,"client":"app"}));
        assert!(read.arguments.is_empty());
        crate::cli::validate_invocation(&read).map_err(|e| e.message)?;
    }
    for path in [
        "/v1/launch-options?host=box-a",
        "/v1/projects?refresh=true",
        "/v1/accounts",
        "/v1/accounts?host=",
        "/v1/accounts?host=auto",
        "/v1/accounts?host=%61ll",
        "/v1/accounts?host=box-a&host=box-b",
        "/v1/accounts?host=box-a%26refresh=true",
        "/v1/accounts?host=box-a:unit",
        "/v1/accounts?host=%zz",
    ] {
        assert_eq!(get(&enabled, path, TOKEN).await, Err(400), "{path}");
    }
    assert!(!supports(request("/v1/status").await?.command));
    let mut status = Envelope::failure("status", "box-a", super::super::unknown());
    status.data = json!({"hosts":[{"id":"box-a"}]});
    let encoded: Value = serde_json::from_slice(&enabled.encode(&status)?)?;
    assert_eq!(
        encoded["mobile_capabilities"],
        json!(["dialog-read", "launch-read"])
    );
    assert!(!supports(CommandId::Dialog));
    assert_eq!(serde_json::from_value::<Envelope>(encoded)?, status);
    Ok(())
}

fn partial(command: &str, data: Value) -> Envelope {
    let mut failure = error("partial", "private");
    failure.hint = Some("private".into());
    failure.details = json!({"hosts":{"box-b":{"code":"unreachable","message":"private",
        "details":{"inspect":"private"}}},"raw":"private"});
    let mut reply = Envelope::failure(command, "control", failure);
    reply.warnings.push(Warning {
        code: "private".into(),
        message: "private".into(),
        hint: None,
    });
    reply.data = data;
    reply
}

fn decoded(bytes: &[u8]) -> Result<Value, Box<dyn std::error::Error>> {
    assert!(bytes.len() <= MAX_RESPONSE);
    assert!(!std::str::from_utf8(bytes)?.contains("private"));
    Ok(serde_json::from_slice(bytes)?)
}

#[tokio::test]
async fn partial_launch_keeps_rosters_and_sanitizes_diagnostics() -> TestResult {
    let request = request("/v1/launch-options").await?;
    let reply = partial(
        "launch-options",
        json!({"config":"private","hosts":[
            {"host":"box-a","reachable":true,"accepts":["agent"],"roster_at":23,
             "capacity":{"slots":3,"used":2,"extra":"private"},
             "last":{"runtime":"demo","account":"demo:work","cwd":"/demo","argv":"private"},
             "agents":[{"runtime":"demo","account":"demo:work","installed":true,"signed_in":false,
                 "default":true,"default_provider":"cloud","default_model":"sample","default_effort":"high",
                 "home":"private","argv":["private"],"models":[
                   {"id":"sample","provider":"cloud","provider_name":"Cloud","efforts":["high"],
                    "default_effort":"high","hidden":false,"headers":"private"},
                   {"id":"sample","hidden":true,"efforts":[],"token":"private"}
                 ]}]},
            {"host":"box-b","reachable":false,"error":{"code":"unreachable","message":"private"}}
        ]}),
    );
    let cache = Cache::default();
    let recovered = Envelope::success("launch-options", "control", json!({"hosts":[]}));
    let (first, waiting) = tokio::join!(biased;
        cache.read(request.clone(), async {
            tokio::task::yield_now().await;
            reply
        }),
        cache.read(request.clone(), ready(recovered.clone())),
    );
    let bytes = first.ok_or("no partial")?;
    assert!(Arc::ptr_eq(
        &bytes,
        &waiting.ok_or("missing shared partial")?
    ));
    let result = decoded(&bytes)?;
    assert_eq!(result["ok"], false);
    assert_eq!(
        result["error"]["details"]["hosts"]["box-b"]["code"],
        "unreachable"
    );
    let hosts = &result["data"]["hosts"];
    assert_eq!(hosts[1]["reachable"], false);
    assert_eq!(hosts[1]["error"]["code"], "unreachable");
    assert_eq!(hosts[0]["roster_at"], 23);
    assert_eq!(hosts[0]["capacity"], json!({"slots":3,"used":2}));
    assert_eq!(hosts[0]["last"]["cwd"], "/demo");
    let agent = &hosts[0]["agents"][0];
    assert_eq!(agent["installed"], true);
    assert_eq!(agent["signed_in"], false);
    assert_eq!(agent["default_provider"], "cloud");
    assert_eq!(agent["default_model"], "sample");
    assert_eq!(agent["default_effort"], "high");
    assert_eq!(agent["models"][0]["provider"], "cloud");
    assert_eq!(agent["models"][0]["efforts"], json!(["high"]));
    assert_eq!(agent["models"][1]["hidden"], true);
    let bytes = cache
        .read(request, ready(recovered))
        .await
        .ok_or("no recovery")?;
    assert_eq!(decoded(&bytes)?["ok"], true);
    Ok(())
}

#[tokio::test]
async fn launch_limits_and_malformed_rows_preserve_healthy_hosts() -> TestResult {
    let host = |id: &str| {
        json!({"host":id,"reachable":true,"accepts":["agent"],
            "capacity":{"slots":3,"used":2},"agents":[]})
    };
    let mut oversized = host("box-a");
    oversized["agents"] = json!([{"runtime":"demo","account":"demo:work",
        "models":[{"id":"x".repeat(MAX_RESPONSE / 2),"hidden":false,"efforts":[]}]}]);
    let mut malformed = host("box-b");
    malformed["accepts"] = json!({"token":"private"});
    let reply = Envelope::success(
        "launch-options",
        "control",
        json!({"hosts":[oversized, malformed, host("box-c")]}),
    );
    let bytes = Cache::default()
        .read(request("/v1/launch-options").await?, ready(reply))
        .await
        .ok_or("no launch options")?;
    let result = decoded(&bytes)?;
    assert_eq!(result["ok"], false);
    assert_eq!(result["error"]["code"], "partial");
    assert_eq!(
        result["error"]["details"]["hosts"]["box-b"]["code"],
        "internal"
    );
    assert_eq!(result["data"]["truncated_hosts"], json!(["box-a"]));
    assert_eq!(result["data"]["hosts"][0]["host"], "box-b");
    assert_eq!(result["data"]["hosts"][0]["error"]["code"], "internal");
    assert_eq!(result["data"]["hosts"][1]["host"], "box-c");
    assert_eq!(result["data"]["hosts"][1]["accepts"], json!(["agent"]));
    Ok(())
}

#[tokio::test]
async fn project_limits_preserve_other_hosts_recents_and_failures() -> TestResult {
    let project = |host: &str| {
        json!({"host":host,"name":"example","path":"/demo",
        "repository":true,"branch":"main","last_used":101,"uses":6,
        "last":{"runtime":"demo","account":"demo:work","model":"sample","effort":"low","env":"private"}})
    };
    let mut rows = vec![project("box-a"); PROJECTS_PER_HOST + 1];
    let mut huge = project("box-c");
    huge["name"] = json!("x".repeat(MAX_RESPONSE / 2));
    let mut malformed = project("box-e");
    malformed["uses"] = json!("private");
    rows.extend([huge, project("box-d"), malformed]);
    let reply = partial("projects", json!({"projects":rows}));
    let bytes = Cache::default()
        .read(request("/v1/projects").await?, ready(reply))
        .await
        .ok_or("no projects")?;
    let result = decoded(&bytes)?;
    assert_eq!(
        result["error"]["details"]["hosts"]["box-b"]["code"],
        "unreachable"
    );
    assert_eq!(
        result["error"]["details"]["hosts"]["box-e"]["code"],
        "internal"
    );
    assert_eq!(result["data"]["truncated_hosts"], json!(["box-a", "box-c"]));
    let rows = result["data"]["projects"]
        .as_array()
        .ok_or("missing projects")?;
    assert_eq!(rows.len(), PROJECTS_PER_HOST + 1);
    assert_eq!(rows[0]["last"]["model"], "sample");
    assert_eq!(rows[0]["last_used"], 101);
    assert_eq!(rows[0]["uses"], 6);
    assert_eq!(rows[PROJECTS_PER_HOST]["host"], "box-d");
    Ok(())
}

fn accounts(host: &str, plan: &str) -> Envelope {
    Envelope::success(
        "accounts ls",
        host,
        json!({"accounts":[
            {"id":"demo:work","name":"work","runtime":"demo","home":"private","email":"private",
             "default":true,"signed_in":true,"plan":plan,"exhausted_until":900,
             "windows":[{"id":"5h","state":"fresh","window_minutes":300,"used_percent":100,
                 "resets_at":900,"observed_at":300,"key":"private"}]},
            {"id":"second:work","name":"work","runtime":"second","default":false,"signed_in":false}
        ]}),
    )
}

#[tokio::test(start_paused = true)]
async fn cache_shares_one_read_per_host_and_expires_without_background_work() -> TestResult {
    let a = request("/v1/accounts?host=box-a").await?;
    let b = request("/v1/accounts?host=box-b").await?;
    let cache = Cache::default();
    let (first, repeated) = tokio::join!(biased;
        cache.read(a.clone(), async {
            tokio::task::yield_now().await;
            accounts("box-a","standard")
        }),
        cache.read(a.clone(), ready(accounts("box-a","wrong"))),
    );
    let bytes = first.ok_or("missing accounts")?;
    assert!(Arc::ptr_eq(&bytes, &repeated.ok_or("cache miss")?));
    let result = decoded(&bytes)?;
    let rows = &result["data"]["accounts"];
    assert_eq!(rows[0]["plan"], "standard");
    assert_eq!(rows[0]["exhausted_until"], 900);
    assert_eq!(
        rows[0]["windows"][0],
        json!({"id":"5h","state":"fresh","window_minutes":300,
        "used_percent":100.0,"resets_at":900,"observed_at":300})
    );
    assert_eq!(rows[1]["id"], "second:work");
    assert_eq!(rows[1]["signed_in"], false);
    assert!(rows[1]["exhausted_until"].is_null() && rows[1]["windows"].is_null());
    assert!(result["data"].get("complete").is_none());
    let mut incomplete = accounts("box-b", "team");
    incomplete.data["complete"] = json!(false);
    let other = cache
        .read(b, ready(incomplete))
        .await
        .ok_or("missing second host")?;
    let other = decoded(&other)?;
    assert_eq!(other["host"], "box-b");
    assert_eq!(other["data"]["accounts"][0]["plan"], "team");
    assert_eq!(other["data"]["complete"], false);
    tokio::time::advance(LIFETIME).await;
    let fresh = cache
        .read(a, ready(accounts("box-a", "new")))
        .await
        .ok_or("no refresh")?;
    assert_eq!(decoded(&fresh)?["data"]["accounts"][0]["plan"], "new");
    Ok(())
}

#[tokio::test]
async fn account_projection_omits_invalid_optional_usage() -> TestResult {
    let mut malformed = accounts("box-a", "standard");
    malformed.data["accounts"][0]["plan"] = json!({"token":"private"});
    malformed.data["accounts"][0]["windows"][0]["used_percent"] = json!("private");
    let bytes = Cache::default()
        .read(request("/v1/accounts?host=box-a").await?, ready(malformed))
        .await
        .ok_or("missing accounts")?;
    let result = decoded(&bytes)?;
    let rows = &result["data"]["accounts"];
    assert_eq!(rows[0]["plan"], Value::Null);
    assert_eq!(rows[0]["windows"][0]["used_percent"], Value::Null);
    assert_eq!(rows[0]["windows"][0]["state"], "fresh");
    assert_eq!(rows[1]["id"], "second:work");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cache_evicts_least_recent_success_and_ignores_failures() -> TestResult {
    let read = request("/v1/accounts?host=box-a").await?;
    let cache = Cache::default();
    let mut malformed = accounts("box-a", "standard");
    malformed.data["accounts"][0]["id"] = json!({"token":"private"});
    for reply in [
        malformed,
        accounts("box-b", "wrong"),
        accounts("box-a", &"x".repeat(MAX_RESPONSE)),
    ] {
        assert!(cache.read(read.clone(), ready(reply)).await.is_none());
    }
    let mut failed = Envelope::failure("accounts ls", "box-a", error("operator_only", "private"));
    failed.data = json!({"accounts":["private"]});
    let bytes = cache
        .read(read, ready(failed))
        .await
        .ok_or("missing refusal")?;
    assert_eq!(decoded(&bytes)?["error"]["code"], "operator_only");
    assert!(cache.0.lock().await.cached.is_empty());
    for n in 0..CAPACITY {
        let host = format!("box-{n}");
        let read = request(&format!("/v1/accounts?host={host}")).await?;
        assert!(
            cache
                .read(read, ready(accounts(&host, "team")))
                .await
                .is_some()
        );
    }
    let hot = request("/v1/accounts?host=box-0").await?;
    assert!(
        cache
            .read(hot.clone(), std::future::pending())
            .await
            .is_some()
    );
    let failure_request = request("/v1/accounts?host=box-fail").await?;
    for host in ["box-fail", "box-new"] {
        let read = request(&format!("/v1/accounts?host={host}")).await?;
        let reply = if read == failure_request {
            Envelope::failure("accounts ls", host, error("not_found", "private"))
        } else {
            accounts(host, "team")
        };
        assert!(cache.read(read, ready(reply)).await.is_some());
    }
    let reads = cache.0.lock().await;
    assert_eq!(reads.cached.len(), CAPACITY);
    assert!(reads.cached.iter().any(|(key, _)| *key == hot));
    assert!(
        reads
            .cached
            .iter()
            .all(|(key, _)| { *key != failure_request && key.options["host"] != "box-1" })
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn absent_service_stays_stopped() -> TestResult {
    let home =
        std::env::temp_dir().join(format!("as-{}", airship_engine::operations::random_hex(6)?));
    fs::create_dir(&home)?;
    let context = Context {
        home,
        host: "control".into(),
        origin: "https://control.example".into(),
        port: 8765,
        uid: nix::unistd::geteuid().as_raw(),
        active: Arc::new(Semaphore::new(4)),
        routes: enabled()?,
        snapshots: Cache::default(),
    };
    for path in [
        "/v1/launch-options",
        "/v1/projects",
        "/v1/accounts?host=box-a",
    ] {
        assert!(
            snapshot_bytes(&context, request(path).await?)
                .await
                .is_none()
        );
    }
    fs::remove_dir(context.home)?;
    Ok(())
}

#[tokio::test]
async fn framework_catalog_is_controller_only_and_read_only() -> TestResult {
    let routes = http::Routes::from_plan(&json!({"requested_groups":["framework-read"]}))
        .map_err(|e| e.message)?;
    for (path, command, data) in [
        (
            "/v1/roles",
            CommandId::RoleLs,
            json!({"roles":[{
                "name":"plan","kind":"orchestrator","flags":[],"default_tier":"deep","run":"private"
            }]}),
        ),
        (
            "/v1/tiers",
            CommandId::TiersLs,
            json!({
                "order":["deep"],"role_tiers":{"agent":"deep"},"tiers":[{
                    "name":"deep","use":"Review","source":"override","model":{},"effort":{},
                    "options":[{"runtime":"demo","model":"sample","provider":"lab"}],"key":"private"
                }],"warnings":[{"code":"tier_limit_exceeded","message":"Too many tiers"}]
            }),
        ),
    ] {
        assert_eq!(get(&enabled()?, path, TOKEN).await, Err(404));
        assert_eq!(get(&routes, path, "bad").await, Err(401));
        assert_eq!(
            get(&routes, &format!("{path}?host=all"), TOKEN).await,
            Err(400)
        );
        let read = get(&routes, path, TOKEN).await.map_err(|_| "refused")?;
        assert_eq!(read.command, command);
        assert!(supports(command) && read.arguments.is_empty());
        assert_eq!(json!(read.options), json!({"client":"app"}));
        crate::cli::validate_invocation(&read).map_err(|e| e.message)?;
        let reply = Envelope::success(command.wire(), "control", data);
        let bytes = Cache::default()
            .read(read, ready(reply))
            .await
            .ok_or("catalog")?;
        let result = decoded(&bytes)?;
        let data = &result["data"];
        if command == CommandId::TiersLs {
            assert_eq!(data["tiers"][0]["options"][0]["provider"], "lab");
            assert_eq!(data["warnings"][0]["code"], "tier_limit_exceeded");
        } else {
            assert_eq!(data["roles"][0]["default_tier"], "deep");
        }
    }
    Ok(())
}
