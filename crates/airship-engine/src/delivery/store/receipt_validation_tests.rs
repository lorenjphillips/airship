use super::*;

#[test]
fn receipts_reject_partial_assistant_old_offset_wrong_identity_and_launch() -> Result<()> {
    #[derive(Debug)]
    enum InvalidReceipt {
        Partial,
        Assistant,
        OldTimestamp,
        WrongLaunch,
        WrongSession,
        OldOffset,
        WrongInode,
        MissingSource,
    }
    use InvalidReceipt::*;

    for case in [
        Partial,
        Assistant,
        OldTimestamp,
        WrongLaunch,
        WrongSession,
        OldOffset,
        WrongInode,
        MissingSource,
    ] {
        let mut db = database()?;
        let id = enqueue(&mut db, "whole message")?;
        let attempt = begin(&mut db, Some(id.clone()), "terminal")?.ok_or(Error::NotFound)?;
        submit(&mut db, &attempt)?;
        let mut invalid = evidence(&attempt);
        match case {
            Partial => invalid.text = "whole".into(),
            Assistant => invalid.user = false,
            OldTimestamp => invalid.ts = 998.0,
            WrongLaunch => invalid.launch = "new-launch".into(),
            WrongSession => invalid.session = "other-session".into(),
            OldOffset => invalid.source.as_mut().ok_or(Error::NotFound)?.offset = 99,
            WrongInode => invalid.source.as_mut().ok_or(Error::NotFound)?.inode = 3,
            MissingSource => invalid.source = None,
        }
        assert!(!confirmed(&mut db, invalid)?, "{case:?}");
        let pending = &queue(&db, "unit")?.messages[0];
        assert_eq!(pending.id, id, "{case:?}");
        assert_eq!(pending.status, "delivering", "{case:?}");
        assert!(confirmed(&mut db, evidence(&attempt))?, "{case:?}");
        assert_eq!(
            queue(&db, "unit")?.messages[0].status,
            "delivered",
            "{case:?}"
        );
        assert!(!confirmed(&mut db, evidence(&attempt))?, "{case:?}");
    }
    Ok(())
}

#[test]
fn lost_send_reply_recovers_one_correlated_receipt_after_restart() -> Result<()> {
    let path = std::env::temp_dir().join(format!("airship-send-{}.sqlite", random_hex(12)?));
    let mut db = initialize_database(Connection::open(&path)?)?;
    let mutation = Mutation {
        authorization: authorization(),
        generation: "generation".into(),
        key: RequestKey::generate(1000)?,
        action: Action::Send {
            unit: "unit".into(),
            launch: Some("launch".into()),
            conversation_revision: Some(0),
            text: "water the garden".into(),
            attachments: vec![],
            draft: false,
        },
        dry_run: false,
        answered_by: None,
    };
    let replay = |db: &mut Connection| -> Result<Value> {
        let Reply::Accepted {
            operation, result, ..
        } = apply(db, Request::Mutate(Box::new(mutation.clone())), 1000)?
        else {
            return Err(Error::NotFound);
        };
        assert_eq!(result["operation_id"], operation);
        Ok(result)
    };
    let accepted = replay(&mut db)?;
    assert_eq!(accepted["delivery"], "accepted");
    let operation = accepted["operation_id"].as_str().ok_or(Error::NotFound)?;
    let id = accepted["message_id"].as_str().ok_or(Error::NotFound)?;
    db.execute(
        "UPDATE operations SET payload=NULL,result=NULL WHERE id=?1",
        [operation],
    )?;
    drop(db);
    let mut db = Connection::open(&path)?;
    reservation::recover(&mut db, 1000)?;
    let mut foreign = mutation.clone();
    foreign.authorization.principal_key = "external:other".into();
    let mut retimed = mutation.clone();
    retimed.key.issued_at += 1;
    let mut stale = mutation.clone();
    stale.generation = "other".into();
    for invalid in [foreign, retimed, stale] {
        assert!(matches!(
            apply(&mut db, Request::LookupSend(Box::new(invalid)), 1000),
            Err(Error::IdempotencyConflict(_))
        ));
    }
    db.execute(
        "UPDATE delivery_jobs SET action=json_set(action,'$.text','other') WHERE operation=?1",
        [operation],
    )?;
    assert!(matches!(replay(&mut db), Err(Error::RevisionChanged)));
    db.execute(
        "UPDATE delivery_jobs SET action=?1 WHERE operation=?2",
        params![serde_json::to_string(&mutation.action)?, operation],
    )?;
    assert_eq!(replay(&mut db)?, accepted);
    assert!(begin(&mut db, Some(id.into()), "terminal")?.is_none());
    apply(&mut db, Request::Arm(operation.into()), 1000)?;
    let Reply::Attempt(Some(_)) =
        intent(&mut db, intent_request(Some(id.into()), "terminal"), 1000)?
    else {
        return Err(Error::NotFound);
    };
    reservation::recover(&mut db, 1000)?;
    assert_eq!(queue(&db, "unit")?.messages[0].status, "pending");
    let attempt = begin(&mut db, Some(id.into()), "terminal")?.ok_or(Error::NotFound)?;
    let submitted = || Request::Submitted(attempt.id.clone());
    assert!(matches!(
        apply(&mut db, submitted(), 1000)?,
        Reply::Updated(false)
    ));
    submit(&mut db, &attempt)?;
    assert!(replay(&mut db)?["submitted_at"].is_null());
    assert!(matches!(
        apply(&mut db, submitted(), 1000)?,
        Reply::Updated(true)
    ));
    let waiting = replay(&mut db)?;
    assert_eq!(waiting["delivery"], "submitted");
    assert_eq!(waiting["submitted_at"], 1000);
    assert!(waiting["native_event_id"].is_null());
    drop(db);
    let mut db = Connection::open(&path)?;
    reservation::recover(&mut db, 1001)?;
    let unknown = replay(&mut db)?;
    assert_eq!(unknown["delivery"], "unknown");
    assert_eq!(unknown["submitted_at"], 1000);
    assert_eq!(unknown["message_id"], id);
    assert_eq!(unknown["attempt_id"], attempt.id);
    assert_eq!(unknown["operation_id"], operation);
    assert!(unknown["native_event_id"].is_null());
    assert!(begin(&mut db, Some(id.into()), "terminal")?.is_none());
    assert!(matches!(
        apply(&mut db, Request::SubmitIntent(attempt.id.clone()), 1001)?,
        Reply::Updated(false)
    ));
    assert!(confirmed(&mut db, evidence(&attempt))?);
    drop(db);
    let mut db = Connection::open(&path)?;
    reservation::recover(&mut db, 1002)?;
    let saved = replay(&mut db)?;
    assert_eq!(saved["delivery"], "confirmed");
    assert_eq!(saved["operation_id"], operation);
    assert_eq!(saved["message_id"], id);
    assert_eq!(saved["attempt_id"], attempt.id);
    assert_eq!(saved["session_id"], "session");
    assert_eq!(saved["native_event_id"], evidence(&attempt).native_id);
    assert!(!confirmed(&mut db, evidence(&attempt))?);
    assert!(matches!(
        apply(&mut db, submitted(), 1002)?,
        Reply::Updated(false)
    ));
    assert_eq!(replay(&mut db)?, saved);
    assert_eq!(queue(&db, "unit")?.messages.len(), 1);
    drop(db);
    std::fs::remove_file(path)?;
    Ok(())
}

#[test]
fn native_confirmation_before_submit_ack_keeps_both_receipts() -> Result<()> {
    let mut db = database()?;
    let attempt = native_attempt(&mut db, "check the garden")?;
    let operation = attempt.operation.as_ref().ok_or(Error::NotFound)?;
    assert!(confirmed(&mut db, evidence(&attempt))?);
    for (at, changed) in [(1002, true), (1003, false)] {
        assert!(
            matches!(apply(&mut db, Request::Submitted(attempt.id.clone()), at)?, Reply::Updated(value) if value == changed)
        );
    }
    let Reply::Result(job) = apply(&mut db, Request::Job(operation.clone()), 1004)? else {
        return Err(Error::NotFound);
    };
    assert_eq!(job["result"]["submitted_at"], 1002);
    assert_eq!(job["result"]["delivery"], "confirmed");
    assert_eq!(
        job["result"]["native_event_id"],
        evidence(&attempt).native_id
    );
    assert!(attempts(&db, "unit")?.is_empty());
    Ok(())
}
