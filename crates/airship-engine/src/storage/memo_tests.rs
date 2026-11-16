use super::*;
use std::os::unix::fs::MetadataExt;

fn ask(database: &mut Database, request: DbRequest) -> Result<DbReply> {
    let charge = RequestCharge::reserve(&request, &Arc::new(AtomicUsize::new(0)))?;
    let (reply, result) = oneshot::channel();
    database.handle(Envelope {
        request,
        reply: Reply(reply),
        charge,
    });
    result.blocking_recv().map_err(|_| Error::Closed)?.result
}

fn listings() -> [DbRequest; 4] {
    [
        DbRequest::Moves(crate::moves::Request::List { active_only: true }),
        DbRequest::Moves(crate::moves::Request::List { active_only: false }),
        DbRequest::Delivery(crate::delivery::Request::PendingUnits),
        DbRequest::Delivery(crate::delivery::Request::WorkUnits),
    ]
}

fn exercise(root: &std::path::Path) -> Result<()> {
    let paths = Paths::resolve(&root.join("home"), std::fs::metadata(root)?.uid())?;
    let owner = paths.acquire_owner()?;
    paths.prepare_database()?;
    let mut database = Database::open(
        paths,
        "host-test".into(),
        Arc::new(SystemClock),
        owner,
        DecisionLimits::default(),
    )?;
    for request in listings() {
        ask(&mut database, request)?;
    }
    assert_eq!(database.read_memo.hits, 0);
    for request in listings() {
        ask(&mut database, request)?;
    }
    assert_eq!(database.read_memo.hits, 4);
    database.connection.execute(
        "UPDATE meta SET clock_floor=clock_floor+1 WHERE singleton=1",
        [],
    )?;
    for request in listings() {
        ask(&mut database, request)?;
    }
    assert_eq!(database.read_memo.hits, 4);
    Ok(())
}

#[test]
fn unchanged_listings_are_answered_from_memory_until_a_commit() -> Result<()> {
    let root = std::env::temp_dir().join(format!(
        "airship-memo-{}",
        crate::operations::random_hex(16)?
    ));
    std::fs::create_dir(&root)?;
    let outcome = exercise(&root);
    std::fs::remove_dir_all(&root)?;
    outcome
}
