use super::*;

fn indexed() -> Result<(Fixture, Value)> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    let mut record = message("session", "event", 1, "needle");
    record["message"]["usage"] = json!({"input_tokens":1,"output_tokens":2});
    fixture.file("session", &[record])?;
    let page = fixture.search("needle", 1, "")?;
    assert_eq!(index_counts(&fixture)?, (1, 1, 1));
    fixture.search("needle", 1, token(&page, "cursor")?)?;
    Ok((fixture, page))
}

pub(super) fn index_counts(fixture: &Fixture) -> Result<(i64, i64, i64)> {
    Ok(Connection::open(fixture.paths.session_index())?.query_row(
        "SELECT (SELECT count(*) FROM sources),(SELECT count(*) FROM versions),(SELECT count(*) FROM usage_totals)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?)
}

fn forget(fixture: &Fixture) -> Result<()> {
    fixture
        .database
        .execute("DELETE FROM retained_sessions WHERE unit='unit'", [])?;
    Ok(())
}

fn rejected(fixture: &Fixture, page: &Value) -> Result<()> {
    assert!(matches!(
        fixture.search("needle", 1, token(page, "cursor")?),
        Err(Error::DeliveryCode("invalid_value"))
    ));
    Ok(())
}

#[test]
fn unfinished_search_cannot_recreate_a_forgotten_source() -> Result<()> {
    let (fixture, page) = indexed()?;
    Connection::open(fixture.paths.session_index())?.execute_batch(
        "UPDATE snapshots SET version=NULL,prepared=0;
         DELETE FROM sources; DELETE FROM versions; DELETE FROM usage_totals;",
    )?;
    forget(&fixture)?;
    rejected(&fixture, &page)?;
    assert_eq!(index_counts(&fixture)?, (0, 0, 0));
    Ok(())
}

#[test]
fn restored_index_rechecks_forgotten_sessions() -> Result<()> {
    let (fixture, page) = indexed()?;
    let path = fixture.paths.session_index();
    let backup = fs::read(&path)?;
    forget(&fixture)?;
    rejected(&fixture, &page)?;
    assert_eq!(index_counts(&fixture)?, (0, 0, 0));
    fs::write(path, backup)?;
    rejected(&fixture, &page)?;
    assert_eq!(index_counts(&fixture)?, (0, 0, 0));
    Ok(())
}

#[test]
fn interrupted_cleanup_retries_on_reopen() -> Result<()> {
    let (fixture, _) = indexed()?;
    forget(&fixture)?;
    let mut index = index::open(&fixture.paths, 1000)?;
    index.commit_hook(Some(|| true))?;
    assert!(matches!(
        index::synchronize_retention(&index, &fixture.database),
        Err(Error::Sqlite(_))
    ));
    drop(index);
    assert_eq!(index_counts(&fixture)?, (1, 1, 1));
    let store = fixture.root.join("store");
    fixture
        .database
        .execute("VACUUM INTO ?1", [store.to_string_lossy()])?;
    let authority = Connection::open_with_flags(store, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    index::synchronize_retention(&index::open(&fixture.paths, 1000)?, &authority)?;
    assert_eq!(index_counts(&fixture)?, (0, 0, 0));
    Ok(())
}

#[test]
fn remaining_owner_keeps_the_source_but_invalidates_the_old_search() -> Result<()> {
    let (fixture, page) = indexed()?;
    fixture.unit("other", "session")?;
    forget(&fixture)?;
    rejected(&fixture, &page)?;
    assert_eq!(index_counts(&fixture)?, (1, 1, 1));
    Ok(())
}

#[test]
fn retaining_again_before_sync_keeps_the_source_but_invalidates_the_old_search() -> Result<()> {
    let (fixture, page) = indexed()?;
    forget(&fixture)?;
    fixture.unit("other", "session")?;
    rejected(&fixture, &page)?;
    assert_eq!(index_counts(&fixture)?, (1, 1, 1));
    Ok(())
}
