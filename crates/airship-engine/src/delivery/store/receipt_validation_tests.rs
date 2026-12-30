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
