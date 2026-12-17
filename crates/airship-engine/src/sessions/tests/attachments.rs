use super::*;
use crate::{
    delivery::{NativeReceipt, attachments::Attachment, transcript::Window},
    runtimes::ReadAdapter,
};

const SESSION: &str = "11111111-2222-4333-8444-555555555555";

fn setup(
    adapter: ReadAdapter,
    original: &str,
    host: &str,
) -> Result<(Fixture, PathBuf, NativeReceipt)> {
    setup_observed(adapter, original, host, |text| text.replace('\t', "    "))
}

fn setup_observed(
    adapter: ReadAdapter,
    original: &str,
    host: &str,
    observe: impl FnOnce(&str) -> String,
) -> Result<(Fixture, PathBuf, NativeReceipt)> {
    let fixture = Fixture::new()?;
    let file: Attachment = serde_json::from_value(json!({
        "name":"notes.txt","host_path":format!("/fixture/{host}/notes.txt"),"size":7,
        "kind":"file","host":host,"delivery":"host_reference","sha256":"a".repeat(64)
    }))?;
    let text = adapter.attachment_text(original, std::slice::from_ref(&file));
    let observed = observe(&text);
    let (runtime, records) = match adapter {
        ReadAdapter::Claude => (
            "claude",
            vec![
                json!({"type":"user","sessionId":SESSION,"uuid":"user-a","timestamp":1000,
                "message":{"content":[{"type":"text","text":observed}]}}),
            ],
        ),
        ReadAdapter::Codex => (
            "codex",
            vec![
                json!({"type":"session_meta","timestamp":999,"payload":{"id":SESSION,"cwd":fixture.root}}),
                json!({"type":"response_item","timestamp":1000,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":observed}]}}),
            ],
        ),
        _ => return Err(Error::Closed),
    };
    fixture.unit_runtime("unit", SESSION, runtime)?;
    let path = fixture.file(SESSION, &records)?;
    let raw = adapter.read_transcript(&path, SESSION, Window::Tail(20))?;
    let event = raw
        .events
        .iter()
        .find(|event| event["kind"] == "user")
        .ok_or(Error::Closed)?;
    assert_eq!(event["text"], observed);
    let mut baseline = raw.source.clone();
    baseline.offset = 0;
    let evidence = adapter
        .receipt_events(&baseline, SESSION)?
        .events
        .into_iter()
        .next()
        .ok_or(Error::Closed)?;
    let id = evidence.event.id;
    assert_eq!(event["id"], id);
    assert_eq!(evidence.source.offset, raw.offsets[&id]);
    let receipt = serde_json::from_value(json!({
        "attempt":{
            "id":"attempt","fence":{"unit":"unit","launch":"launch","session":SESSION,"unit_revision":1,"revision":1},
            "channel":"terminal","text":text,"created_at":999,"runtime":runtime,"pane":"%1","socket":"fixture",
            "process":{"launch_id":"launch","unit_id":"unit","pid":1,"native_start":"fixture","boot_id":"fixture",
                "uid":1,"gid":1,"oneshot":false,"read_only":false,"created_at":900},
            "baseline":[],"decisions":[],"attachments":[file],"original":original,"confirmed":true
        },
        "native_id":id,"ts":evidence.event.ts,"source":evidence.source,"display_text":evidence.body_v1.unwrap_or(evidence.event.text)
    }))?;
    Ok((fixture, path, receipt))
}

fn user(page: &Value) -> Result<&Value> {
    page["events"]
        .as_array()
        .and_then(|events| events.iter().find(|event| event["kind"] == "user"))
        .ok_or(Error::Closed)
}

#[test]
fn retained_attachments_match_live_after_native_whitespace_and_late_index_refresh() -> Result<()> {
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        let (mut fixture, path, receipt) = setup(adapter, "read\tthis", "local")?;
        let raw = fixture.transcript(SESSION, 20, "", "", "")?;
        assert_ne!(user(&raw)?["text"], receipt.attempt.original);
        fixture.database.execute_batch("CREATE TABLE delivery_receipts(attempt TEXT PRIMARY KEY, unit TEXT, session TEXT, payload TEXT, created_at INTEGER)")?;
        fixture.database.execute(
            "INSERT INTO delivery_receipts VALUES('attempt','unit',?1,?2,1000)",
            params![SESSION, serde_json::to_string(&receipt)?],
        )?;
        fixture.database.execute_batch("CREATE TABLE delivery_native_receipts(unit TEXT,session TEXT,native_id TEXT,attempt TEXT)")?;
        fixture.database.execute(
            "INSERT INTO delivery_native_receipts VALUES('unit',?1,?2,'attempt')",
            params![SESSION, receipt.native_id],
        )?;
        let snapshot = adapter.read_transcript(&path, SESSION, Window::Tail(20))?;
        let lookup = |native_ids| crate::delivery::Request::Receipts {
            unit: "unit".into(),
            session: SESSION.into(),
            native_ids,
        };
        let crate::delivery::Reply::Receipts(receipts) = crate::delivery::store::apply(
            &mut fixture.database,
            lookup(snapshot.receipt_ids()),
            1000,
        )?
        else {
            return Err(Error::Closed);
        };
        let live = snapshot
            .project_receipts(adapter, SESSION, &receipts)?
            .page();
        assert_eq!(user(&live)?["text"], "read\tthis");
        assert_eq!(
            user(&live)?["attachments"],
            json!(receipt.attempt.attachments)
        );
        for around in ["", receipt.native_id.as_str()] {
            let retained = fixture.transcript(SESSION, 20, "", "", around)?;
            assert_eq!(retained["events"], live["events"]);
        }
        assert_eq!(
            fixture.search("host references", 20, "")?["results"],
            json!([])
        );
    }
    Ok(())
}

#[test]
fn late_attachments_update_once_without_appends_or_resets() -> Result<()> {
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        for host in ["local", "staged"] {
            let (_fixture, path, receipt) = setup(adapter, "read this", host)?;
            let read = |window, receipts: &[NativeReceipt]| -> Result<Value> {
                let snapshot = adapter.read_transcript(&path, SESSION, window)?;
                assert!(receipts.is_empty() || snapshot.receipt_ids().contains(&receipt.native_id));
                Ok(snapshot
                    .project_receipts(adapter, SESSION, receipts)?
                    .page())
            };
            let receipts = std::slice::from_ref(&receipt);
            let confirmed = read(Window::Tail(20), receipts)?;
            let raw = read(Window::Tail(20), &[])?;
            assert_eq!(user(&raw)?["text"], receipt.attempt.text);
            assert_eq!(user(&confirmed)?["id"], user(&raw)?["id"]);
            assert_eq!(user(&confirmed)?["text"], "read this");
            assert_eq!(
                user(&confirmed)?["attachments"],
                json!(receipt.attempt.attachments)
            );
            let cursor = token(&raw, "cursor")?;
            let idle = read(Window::Follow(cursor, 20), &[])?;
            assert_eq!(idle["events"], json!([]));
            assert_eq!(idle["cursor"], cursor);
            for window in [Window::Follow(cursor, 20), Window::After(cursor, 20)] {
                let updated = read(window, receipts)?;
                assert_eq!(updated["events"], json!([user(&confirmed)?]));
                assert!(updated.get("reset").is_none());
                assert_eq!(updated["cursor"], confirmed["cursor"]);
                let next = adapter.read_transcript(
                    &path,
                    SESSION,
                    Window::Follow(token(&updated, "cursor")?, 20),
                )?;
                assert!(next.receipt_ids().is_empty());
                assert!(next.events.is_empty());
            }
        }
    }
    Ok(())
}

#[test]
fn attachment_projection_requires_exact_native_evidence() -> Result<()> {
    let (_fixture, path, receipt) = setup(ReadAdapter::Claude, "read this", "local")?;
    let snapshot = ReadAdapter::Claude.read_transcript(&path, SESSION, Window::Tail(20))?;
    let raw = &snapshot.events[0];
    let source = receipt.source.as_ref().ok_or(Error::Closed)?;
    for field in [
        "path", "device", "inode", "offset", "id", "ts", "text", "kind",
    ] {
        let mut location = source.clone();
        let mut event = raw.clone();
        match field {
            "path" => location.path.push('x'),
            "device" => location.device += 1,
            "inode" => location.inode += 1,
            "offset" => location.offset += 1,
            "ts" => event[field] = json!(receipt.ts + 1.0),
            _ => event[field] = json!("other"),
        }
        let before = event.clone();
        assert!(!receipt.project(&mut event, &location), "{field}");
        assert_eq!(event, before);
    }
    let mut legacy = receipt;
    legacy.display_text = None;
    assert!(legacy.project(
        &mut raw.clone(),
        legacy.source.as_ref().ok_or(Error::Closed)?
    ));
    Ok(())
}

#[test]
fn pending_attachment_survives_other_deltas_and_requires_matching_display_text() -> Result<()> {
    let adapter = ReadAdapter::Claude;
    let (fixture, path, receipt) = setup(adapter, "read\tthis", "staged")?;
    let first = adapter
        .read_transcript(&path, SESSION, Window::Tail(1))?
        .project_receipts(adapter, SESSION, &[])?
        .page();
    fixture.append(&path, message(SESSION, "reply", 1001, "answer"))?;
    let mut wrong = receipt.clone();
    wrong.display_text = Some(receipt.attempt.text.clone());
    let second = adapter
        .read_transcript(&path, SESSION, Window::Follow(token(&first, "cursor")?, 1))?
        .project_receipts(adapter, SESSION, &[wrong])?
        .page();
    assert_eq!(second["events"].as_array().map(Vec::len), Some(1));
    assert_eq!(second["events"][0]["text"], "answer");
    let corrected = adapter
        .read_transcript(&path, SESSION, Window::Follow(token(&second, "cursor")?, 1))?
        .project_receipts(adapter, SESSION, std::slice::from_ref(&receipt))?
        .page();
    assert_eq!(corrected["events"].as_array().map(Vec::len), Some(1));
    assert_eq!(user(&corrected)?["id"], receipt.native_id);
    assert_eq!(user(&corrected)?["text"], receipt.attempt.original);
    assert_eq!(
        user(&corrected)?["attachments"],
        json!(receipt.attempt.attachments)
    );
    Ok(())
}

#[test]
fn late_receipt_survives_whitespace_changes_inside_reference_header() -> Result<()> {
    for adapter in [ReadAdapter::Claude, ReadAdapter::Codex] {
        let (_fixture, path, mut receipt) =
            setup_observed(adapter, "read this", "local", |text| {
                text.replace("Attached files", "Attached  files")
                    .replace("host references", "hostref\u{2003}erences")
            })?;
        receipt.attempt.receipt_rule = crate::delivery::ReceiptRule::NativeWhitespaceV1;
        let first = adapter
            .read_transcript(&path, SESSION, Window::Tail(1))?
            .project_receipts(adapter, SESSION, &[])?
            .page();
        let observed = token(user(&first)?, "text")?;
        assert_ne!(observed, receipt.attempt.text);
        assert!(receipt.attempt.receipt_matches(observed, None));
        let update = adapter
            .read_transcript(&path, SESSION, Window::After(token(&first, "cursor")?, 1))?
            .project_receipts(adapter, SESSION, std::slice::from_ref(&receipt))?
            .page();
        assert_eq!(user(&update)?["id"], receipt.native_id);
        assert_eq!(
            user(&update)?["attachments"],
            json!(receipt.attempt.attachments)
        );
    }
    Ok(())
}

#[test]
fn pending_attachments_round_trip_within_mobile_after_limit() -> Result<()> {
    let adapter = ReadAdapter::Claude;
    let (fixture, path, receipt) = setup(adapter, "read this", "local")?;
    for index in 1..32 {
        fixture.append(&path, json!({"type":"user","sessionId":SESSION,"uuid":format!("pending-{index}"),
            "timestamp":1000+index,"message":{"content":[{"type":"text","text":receipt.attempt.text}]}}))?;
    }
    let first = adapter.read_transcript(&path, SESSION, Window::Tail(32))?;
    let ids = first.receipt_ids();
    assert_eq!(ids.len(), 32);
    let page = first.project_receipts(adapter, SESSION, &[])?.page();
    let cursor = token(&page, "cursor")?;
    assert!(cursor.len() <= 1024, "cursor length {}", cursor.len());
    let next = adapter.read_transcript(&path, SESSION, Window::After(cursor, 32))?;
    assert!(next.events.is_empty());
    let pending = next.receipt_ids();
    assert!(!pending.is_empty());
    assert!(ids.ends_with(&pending));
    assert_eq!(
        next.project_receipts(adapter, SESSION, &[])?.page()["cursor"],
        cursor
    );
    Ok(())
}
