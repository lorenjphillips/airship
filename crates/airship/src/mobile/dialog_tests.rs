use super::*;
use airship_protocol::catalog::{Effect, find};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const ID: &str = "u-0123456789abcdef0123456789abcdef";
const FP: &str = "0123456789abcdef0123456789abcdef01234567";
const REPLY: &str = "/v1/dialog/reply";

fn routes(groups: &[&str]) -> TestResult<http::Routes> {
    Ok(http::Routes::from_plan(&json!({"requested_groups":groups})).map_err(|e| e.message)?)
}

fn read() -> String {
    format!("/v1/dialog?target=box-a%3A{ID}")
}

fn body() -> Value {
    json!({"target":format!("box-a:{ID}"),"kind":"permission","fingerprint":FP,"choose":"1"})
}

async fn receive(
    routes: &http::Routes,
    path: &str,
    body: &str,
) -> Result<http::Route, http::Failure> {
    let method = if body.is_empty() { "GET" } else { "POST" };
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: control.example\r\nAuthorization: Bearer fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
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

#[tokio::test]
async fn separate_opt_ins_map_only_to_reviewed_dialog_operations() -> TestResult {
    let catalog = find("dialog").ok_or("missing dialog")?;
    for groups in [
        &[][..],
        &["dialog-read"],
        &["dialog-reply"],
        &["dialog-read", "dialog-reply"],
    ] {
        let routes = routes(groups)?;
        assert_eq!(json!(routes.capabilities()), json!(groups));
        for (group, path, payload, expected, effect) in [
            (
                "dialog-read",
                read(),
                String::new(),
                json!({"target":format!("box-a:{ID}"),"review":"read"}),
                Effect::Read,
            ),
            (
                "dialog-reply",
                REPLY.into(),
                body().to_string(),
                json!({"target":format!("box-a:{ID}"),"review":"permission","operator":true,"fingerprint":FP,"choose":"1"}),
                Effect::Write,
            ),
        ] {
            let route = receive(&routes, &path, &payload).await;
            if !groups.contains(&group) {
                assert_eq!(route.err().map(|e| e.status), Some(404));
                continue;
            }
            let route = route.map_err(|e| e.code)?;
            assert!(!route.stream);
            let invocation = route.invocation;
            assert_eq!(invocation.command, CommandId::Dialog);
            assert_eq!(json!(invocation.options), json!({"client":"app"}));
            assert_eq!(json!(invocation.arguments), expected);
            let checked = crate::cli::validate_invocation(&invocation).map_err(|e| e.message)?;
            assert_eq!(catalog.effect_for(&checked.arguments), effect);
            assert_eq!(checked.arguments["review"], expected["review"]);
        }
    }
    Ok(())
}

#[tokio::test]
async fn no_names_panes_extra_fields_or_implicit_choices() -> TestResult {
    let routes = routes(&["dialog-read", "dialog-reply"])?;
    for target in [
        ID,
        "box-a:planner",
        "box-a:u-1",
        "box-a:server:%1",
        "box-a:%1",
        &format!("all:{ID}"),
        &format!("auto:{ID}"),
        &format!("box-a:box-b:{ID}"),
    ] {
        let mut request = body();
        request["target"] = json!(target);
        assert!(receive(&routes, REPLY, &request.to_string()).await.is_err());
        assert!(
            receive(&routes, &format!("/v1/dialog?target={target}"), "")
                .await
                .is_err()
        );
    }
    for suffix in [
        "&target=x",
        "&choose=1",
        "&host=all",
        "#fragment",
        "?",
        "%00",
    ] {
        assert!(
            receive(&routes, &format!("{}{suffix}", read()), "")
                .await
                .is_err()
        );
    }
    for key in [
        "key",
        "keys",
        "operator",
        "adopt",
        "accept_all",
        "text",
        "host",
        "args",
        "review",
    ] {
        let mut request = body();
        request[key] = json!("Enter");
        assert!(
            receive(&routes, REPLY, &request.to_string()).await.is_err(),
            "{key}"
        );
    }
    for (key, bad) in [
        (
            "choose",
            &["", "0", "-1", "01", "+1", "33", "all", "1,2"][..],
        ),
        (
            "kind",
            &[
                "read",
                "trust",
                "login",
                "picker",
                "bypass_confirm",
                "other",
            ],
        ),
        ("fingerprint", &["", "x", "--operator", " "]),
    ] {
        let mut request = body();
        for value in bad {
            request[key] = json!(value);
            assert!(receive(&routes, REPLY, &request.to_string()).await.is_err());
        }
    }
    let duplicate = body().to_string().replace('{', r#"{"choose":"1","#);
    assert!(receive(&routes, REPLY, &duplicate).await.is_err());
    assert!(
        receive(&routes, &format!("{REPLY}?key=Enter"), &body().to_string())
            .await
            .is_err()
    );
    Ok(())
}

fn receipt() -> Envelope {
    Envelope::success(
        "dialog",
        "box-a",
        json!({
            "unit":"planner","unit_id":ID,"fingerprint":FP,"result":"chosen","chose":1,"cleared":true
        }),
    )
}

async fn respond(
    routes: &http::Routes,
    request: &Invocation,
    response: Envelope,
) -> TestResult<(u16, Envelope)> {
    let reply = bounded_reply("controller", request, async { Ok(response) }).await;
    let (status, bytes) = single_response(routes, "controller", reply)?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

#[tokio::test]
async fn only_matching_evidence_and_receipts_cross_the_bridge() -> TestResult {
    let both = routes(&["dialog-read", "dialog-reply"])?;
    let write = receive(&both, REPLY, &body().to_string())
        .await
        .map_err(|e| e.code)?
        .invocation;
    let read = receive(&both, &read(), "")
        .await
        .map_err(|e| e.code)?
        .invocation;
    let mut current = json!({"unit":"planner","unit_id":ID,"choices":[1],"screen_tail":"context",
        "blocked":{"kind":"question","source":"screen","options":["One"],"fingerprint":FP}});
    let page = Envelope::success("dialog", "box-a", current.clone());
    assert_eq!(respond(&both, &read, page.clone()).await?, (200, page));
    let mut stale = error("dialog_changed", "dialog changed");
    stale.details = json!({"current":current});
    let failure = Envelope::failure("dialog", "box-a", stale);
    assert_eq!(
        respond(&both, &write, failure.clone()).await?,
        (200, failure.clone())
    );
    let only_write = routes(&["dialog-reply"])?;
    let (_, redacted) = respond(&only_write, &write, failure).await?;
    assert!(
        redacted
            .error
            .ok_or("missing error")?
            .details
            .get("current")
            .is_none()
    );
    current["blocked"]["kind"] = json!("trust");
    for page in [
        current,
        json!({"unit":"planner","blocked":null}),
        json!({"unit_id":"other","choices":[],"blocked":null}),
    ] {
        assert_eq!(
            respond(&both, &read, Envelope::success("dialog", "box-a", page))
                .await?
                .0,
            502
        );
    }
    assert_eq!(respond(&both, &write, receipt()).await?, (200, receipt()));
    let mut wrong = receipt();
    wrong.host = "box-b".into();
    assert_eq!(respond(&both, &write, wrong).await?.0, 502);
    for (key, value) in [
        ("unit_id", json!("other")),
        ("chose", json!(2)),
        ("cleared", json!(false)),
        ("fingerprint", Value::Null),
        ("result", json!("accepted")),
    ] {
        let mut invalid = receipt();
        invalid.data[key] = value;
        assert_eq!(
            respond(&both, &write, invalid).await?,
            (502, Envelope::failure("dialog", "controller", unknown()))
        );
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn unsupported_or_uncertain_reply_never_falls_back_or_replays() -> TestResult {
    let routes = routes(&["dialog-reply"])?;
    let write = receive(&routes, REPLY, &body().to_string())
        .await
        .map_err(|e| e.code)?
        .invocation;
    for code in [
        "bad_args",
        "dialog_unconfirmed",
        "not_running",
        "operation_outcome_unknown",
        "timeout",
    ] {
        let mut calls = 0;
        let mut failure = error(code, "fixture");
        if code == "not_running" {
            failure.details = json!({"operation_id":"op-fixture"});
        }
        let refusal = Envelope::failure("dialog", "box-a", failure);
        let result = bounded_reply("controller", &write, async {
            calls += 1;
            if code == "timeout" {
                std::future::pending::<()>().await;
            }
            Ok(refusal.clone())
        })
        .await;
        let (status, bytes) = single_response(&routes, "controller", result)?;
        let reply: Envelope = serde_json::from_slice(&bytes)?;
        assert_eq!(calls, 1);
        if matches!(code, "timeout" | "operation_outcome_unknown") {
            assert_eq!(status, 502);
            assert_eq!(reply.error, Some(unknown()));
        } else if matches!(code, "dialog_unconfirmed" | "not_running") {
            let failure = reply.error.ok_or("missing uncertainty")?;
            assert_eq!(failure.code, code);
            assert_eq!(failure.details["outcome"], "unknown");
            assert_eq!(failure.details["retry"], false);
        } else {
            assert_eq!(reply, refusal);
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_was_never_sent_is_not_reported_as_uncertain() -> TestResult {
    let routes = routes(&["dialog-reply"])?;
    let mut unsent = error("dialog_changed", "fixture");
    unsent.details = json!({"operation_id":"op-fixture","outcome":"not_attempted"});
    let refusal = Envelope::failure("dialog", "box-a", unsent);
    let (status, bytes) = single_response(&routes, "controller", refusal.clone())?;
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_slice::<Envelope>(&bytes)?, refusal);
    Ok(())
}
