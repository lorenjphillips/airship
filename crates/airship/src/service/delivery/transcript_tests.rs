use super::*;
use std::future::pending;
use tokio::{sync::broadcast, time::Instant};

fn page() -> Value {
    json!({"unit_id":"one","cursor":"current","events":[]})
}

#[tokio::test(start_paused = true)]
async fn transcript_wait_matches_unit_and_cursor() -> Result<(), String> {
    let (tx, rx) = broadcast::channel(4);
    let refresh = async { Ok((json!({"events":[{"text":"new"}],"cursor":"next"}), None)) };
    let mut waiting = Box::pin(wait_for_transcript(
        rx,
        pending(),
        (page(), None),
        "current",
        refresh,
    ));
    assert!(tx.send("two".into()).is_ok());
    assert!(matches!(
        race(&mut waiting, tokio::task::yield_now()).await,
        Right(())
    ));
    assert!(tx.send("one".into()).is_ok());
    let (fresh, _) = waiting.await.map_err(|e| e.message)?;
    assert_eq!(fresh["events"][0]["text"], "new");
    assert_eq!(fresh["cursor"], "next");
    assert_eq!(fresh["follow_waited"], true);

    for (field, value) in [
        ("cursor", json!("advanced")),
        ("reset", json!(true)),
        ("events", json!([{"text":"ready"}])),
        ("reason", json!("runtime_unsupported")),
    ] {
        let mut immediate = page();
        immediate[field] = value;
        let reply = wait_for_transcript(
            tx.subscribe(),
            pending(),
            (immediate.clone(), None),
            "current",
            async { Err(error("internal", "unexpected refresh")) },
        )
        .await
        .map_err(|e| e.message)?;
        assert_eq!(reply.0, immediate);
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn lag_refreshes_once_and_slow_refresh_shares_the_wait_deadline() -> Result<(), String> {
    let (tx, rx) = broadcast::channel(1);
    for _ in 0..2 {
        assert!(tx.send("other".into()).is_ok());
    }
    let reply = wait_for_transcript(rx, pending(), (page(), None), "current", async {
        Ok((
            json!({"reset":true,"events":[],"cursor":"replacement"}),
            None,
        ))
    })
    .await
    .map_err(|e| e.message)?;
    assert_eq!(reply.0["reset"], true);
    assert_eq!(reply.0["cursor"], "replacement");

    let started = Instant::now();
    let unknown = json!({"unit_id":"one","reason":"session_unknown","events":[]});
    let reply = wait_for_transcript(tx.subscribe(), pending(), (unknown, None), "", async {
        Err(error("internal", "unexpected refresh"))
    })
    .await
    .map_err(|e| e.message)?;
    assert_eq!(reply.0["follow_waited"], true);
    assert_eq!(started.elapsed(), Duration::from_secs(1));

    let started = Instant::now();
    let reply = wait_for_transcript(
        tx.subscribe(),
        tokio::time::sleep(Duration::from_millis(950)),
        (page(), None),
        "current",
        async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Err(error("internal", "late result"))
        },
    )
    .await
    .map_err(|e| e.message)?;
    assert_eq!(started.elapsed(), Duration::from_secs(1));
    assert_eq!(reply.0["cursor"], "current");
    assert_eq!(reply.0["follow_waited"], true);
    Ok(())
}
