use super::*;
use std::error::Error;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn enabled() -> TestResult<http::Routes> {
    Ok(
        http::Routes::from_plan(&json!({"requested_groups":["transcript"]}))
            .map_err(|failure| failure.message)?,
    )
}

async fn receive(routes: &http::Routes, path: &str) -> Result<http::Route, http::Failure> {
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: control.example\r\nAuthorization: Bearer fixture\r\n\r\n"
    );
    http::receive(
        &mut request.as_bytes(),
        "https://control.example",
        8765,
        "fixture",
        routes,
    )
    .await
}

async fn read(routes: &http::Routes, query: &str) -> TestResult<Invocation> {
    let path = format!("/v1/transcript?target=box-a%3Aplanner{query}");
    let route = receive(routes, &path)
        .await
        .map_err(|failure| failure.code)?;
    assert!(!route.stream);
    Ok(route.invocation)
}

#[tokio::test]
async fn transcript_modes_are_single_app_reads_with_literal_tokens() -> TestResult {
    let routes = enabled()?;
    let cursor = "--follow+ /?&=%2B#λ+";
    let encoded = "--follow%2B%20%2F%3F%26%3D%252B%23%CE%BB+";
    let before = format!("&before={encoded}&tail=1&session=s-1");
    let after = format!("&tail=200&after={encoded}");
    for (query, mut expected) in [
        ("", json!({"tail":"100"})),
        ("&tail=50", json!({"tail":"50"})),
        ("&session=s-1", json!({"session":"s-1","tail":"100"})),
        (&before, json!({"session":"s-1","before":cursor,"tail":"1"})),
        (&after, json!({"after":cursor,"tail":"200"})),
        (
            "&after=now&session=s-1",
            json!({"after":"now","session":"s-1","tail":"100"}),
        ),
        ("&around=e%3A2", json!({"around":"e:2","tail":"100"})),
        (
            "&session=s-1&around=e-3&tail=40",
            json!({"session":"s-1","around":"e-3","tail":"40"}),
        ),
        ("&full=--follow", json!({"full":"--follow"})),
        (
            "&full=e%26id%3D1&session=s-1",
            json!({"full":"e&id=1","session":"s-1"}),
        ),
    ] {
        let invocation = read(&routes, query).await?;
        expected["target"] = json!("box-a:planner");
        assert_eq!(invocation.command, CommandId::Transcript);
        assert_eq!(json!(invocation.arguments), expected);
        assert_eq!(json!(invocation.options), json!({"client":"app"}));
        let checked = crate::cli::validate_invocation(&invocation).map_err(|e| e.message)?;
        assert_eq!(checked.arguments["follow"], false);
        for (key, value) in invocation.arguments {
            assert_eq!(checked.arguments[&key], value);
        }
    }
    Ok(())
}

#[tokio::test]
async fn transcript_admits_only_one_qualified_target_and_one_selector() -> TestResult {
    let routes = enabled()?;
    for query in [
        "",
        "tail=10",
        "target=planner",
        "target=box-a",
        "target=box-a:%251",
        "target=box-a:box-b:planner",
        "target=all:planner",
        "target=auto:planner",
        "target=box-a:../unit",
        "target=box-a:planner&host=box-b",
        "target=box-a:planner&target=box-b:planner",
    ] {
        assert!(
            receive(&routes, &format!("/v1/transcript?{query}"))
                .await
                .is_err(),
            "{query}"
        );
    }
    for suffix in [
        "&",
        "&before",
        "&before=",
        "&before=%20",
        "&before=%00",
        "&before=%ff",
        "&after=%",
        "&after=%0D",
        "&after=one#fragment",
        "&full=one?two",
        "&session=..",
        "&session=%2Ffile",
        "&session=a%5Cb",
        "&session=",
        "&tail=0",
        "&tail=-1",
        "&tail=01",
        "&tail=+1",
        "&tail=1.5",
        "&tail=201",
        "&tail=1&tail=1",
        "&around=x&tail=101",
        "&full=x&tail=1",
        "&follow=true",
        "&file=path",
        "&path=log",
        "&argv=--follow",
        "&client=cli",
        "&%74arget=box-b%3Aplanner",
        "&%62efore=x",
        "&stream=true",
    ] {
        assert!(read(&routes, suffix).await.is_err(), "{suffix}");
    }
    for first in ["before", "after", "around", "full"] {
        for second in ["before", "after", "around", "full"] {
            let query = format!("&{first}=one&{second}=two");
            assert!(read(&routes, &query).await.is_err(), "{query}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn transcript_limits_decoded_bytes_and_encoded_request_target() -> TestResult {
    let routes = enabled()?;
    let oversized_tail = "/v1/transcript?target=box-a:planner&tail=1000";
    assert_eq!(
        receive(&routes, oversized_tail)
            .await
            .err()
            .map(|e| e.status),
        Some(400)
    );
    for (field, limit) in [
        ("before", 1024),
        ("after", 1024),
        ("session", 256),
        ("full", 512),
        ("around", 512),
    ] {
        let prefix = format!(
            "/v1/transcript?target=box-a:planner&{field}={}",
            "a".repeat(limit - 2)
        );
        let exact = format!("{prefix}%CE%BB");
        assert!(receive(&routes, &exact).await.is_ok());
        assert_eq!(
            receive(&routes, &format!("{exact}x"))
                .await
                .err()
                .map(|e| e.status),
            Some(413)
        );
    }
    let query = format!(
        "/v1/transcript?target=box-a:planner&before={}",
        "%2B".repeat(700)
    );
    assert!(receive(&routes, &query).await.is_err());
    Ok(())
}

fn page() -> Envelope {
    Envelope::success(
        "transcript",
        "box-a",
        json!({
            "unit":"planner", "unit_id":"u-01", "host":"box-a", "runtime":"fixture",
            "session_id":"s-1", "launch_id":"l-7", "conversation_revision":5,
            "before":"older+/=&", "cursor":"next?%20", "reset":true,
            "events":[
                {"id":"e:1","ts":1.5,"kind":"assistant","text":"λ","truncated":true},
                {"id":"e:2","ts":2,"kind":"tool","text":"","truncated":true,"tool":{
                    "call_id":"x","name":"inspect","category":"read","title":"Read","input":{},
                    "status":"ok","result":{"text":"partial","diff":null,"exit":0}
                }}
            ]
        }),
    )
}

async fn respond(
    routes: &http::Routes,
    invocation: &Invocation,
    reply: Envelope,
) -> TestResult<(u16, Envelope)> {
    let envelope = bounded_reply("controller", invocation, async { Ok(reply) }).await;
    let (status, bytes) = single_response(routes, "controller", envelope)?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

#[tokio::test]
async fn transcript_relays_service_pages_partial_errors_and_unavailability() -> TestResult {
    let routes = enabled()?;
    let invocation = read(&routes, "").await?;
    let mut partial = page();
    partial.ok = false;
    let mut failure = error("partial", "incomplete read");
    failure.details = json!({"hosts":{"box-a":{"code":"timeout"}}});
    partial.error = Some(failure);
    partial.warnings.push(airship_protocol::public::Warning {
        code: "fixture".into(),
        message: "partial history".into(),
        hint: None,
    });
    let invalid = Envelope::failure(
        "transcript",
        "box-a",
        error("invalid_value", "stale cursor"),
    );
    let unrouted = Envelope::failure("transcript", "controller", error("bad_args", "fixture"));
    for reply in [page(), partial, invalid, unrouted] {
        assert_eq!(
            respond(&routes, &invocation, reply.clone()).await?,
            (200, reply)
        );
    }
    for reason in [
        "session_unknown",
        "transcript_missing",
        "runtime_unsupported",
    ] {
        let mut reply = page();
        reply.data["events"] = json!([]);
        reply.data["before"] = Value::Null;
        reply.data["cursor"] = Value::Null;
        reply.data["reason"] = json!(reason);
        if reason == "session_unknown" {
            reply.data["session_id"] = Value::Null;
        }
        assert_eq!(
            respond(&routes, &invocation, reply.clone()).await?,
            (200, reply)
        );
    }
    Ok(())
}

#[tokio::test]
async fn transcript_withholds_misattributed_or_oversized_replies() -> TestResult {
    let routes = enabled()?;
    let invocation = read(&routes, "&session=s-1&full=e%3A1").await?;
    let mut outer = page();
    outer.host = "box-b".into();
    let foreign = Envelope::failure("transcript", "box-b", error("not_found", "fixture"));
    let mut claimed = page();
    claimed.host = "controller".into();
    let mut inner = page();
    inner.data["host"] = json!("box-b");
    let mut session = page();
    session.data["session_id"] = json!("s-2");
    let mut command = page();
    command.command = "peek".into();
    let mut oversized = page();
    oversized.data["events"] = json!([{
        "id":"e:1","ts":1.5,"kind":"assistant","text":"","truncated":false
    }]);
    let limit = 2 * 1024 * 1024 - serde_json::to_vec(&oversized)?.len();
    oversized.data["events"][0]["text"] = json!("x".repeat(limit));
    assert_eq!(
        respond(&routes, &invocation, oversized.clone()).await?.0,
        200
    );
    oversized.data["events"][0]["text"] = json!("x".repeat(limit + 1));
    for reply in [outer, foreign, claimed, inner, session, command, oversized] {
        assert_eq!(
            respond(&routes, &invocation, reply).await?,
            (
                502,
                Envelope::failure("transcript", "controller", unknown())
            )
        );
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn transcript_deadline_ends_a_stalled_service_read() -> TestResult {
    let routes = enabled()?;
    let invocation = read(&routes, "").await?;
    let start = tokio::time::Instant::now();
    let reply = bounded_reply("controller", &invocation, std::future::pending()).await;
    assert_eq!(start.elapsed(), Duration::from_secs(45));
    assert_eq!(single_response(&routes, "controller", reply)?.0, 502);
    Ok(())
}

#[tokio::test]
async fn authorization_precedes_transcript_dispatch() -> TestResult {
    let plan = json!({"requested_groups":["transcript", "launch-read", "transcript"]});
    let enabled = http::Routes::from_plan(&plan).map_err(|e| e.message)?;
    let disabled = http::Routes::from_plan(&json!({})).map_err(|e| e.message)?;
    for (routes, token, refused) in [
        (&disabled, "wrong", Some(401)),
        (&enabled, "wrong", Some(401)),
        (&disabled, "fixture", Some(404)),
        (&enabled, "fixture", None),
    ] {
        let raw = format!(
            "GET /v1/transcript?target=box-a%3Aplanner HTTP/1.1\r\nHost: control.example\r\nAuthorization: Bearer {token}\r\n\r\n"
        );
        let result = http::receive(
            &mut raw.as_bytes(),
            "https://control.example",
            8765,
            "fixture",
            routes,
        )
        .await;
        assert_eq!(result.err().map(|failure| failure.status), refused);
    }
    let mut envelope = Envelope::failure("status", "box-a", unknown());
    envelope.data = json!({"hosts":[{"id":"box-a"}]});
    let encoded: Value = serde_json::from_slice(&enabled.encode(&envelope)?)?;
    assert_eq!(
        encoded["mobile_capabilities"],
        json!(["launch-read", "transcript"])
    );
    assert_eq!(serde_json::from_value::<Envelope>(encoded)?, envelope);
    Ok(())
}
