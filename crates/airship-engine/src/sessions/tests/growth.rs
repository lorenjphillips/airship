use super::*;
use std::time::{Duration, Instant};

const RECORD: usize = 1024 * 1024;

fn large(id: &str, at: u64) -> Value {
    let mut record = message("session", id, at, &format!("{id} x"));
    record["padding"] = "x".repeat(RECORD).into();
    record
}

fn session(records: u64) -> Result<(Fixture, PathBuf)> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    let records: Vec<_> = (0..records)
        .map(|at| large(&format!("event-{at}"), at))
        .collect();
    let path = fixture.file("session", &records)?;
    Ok((fixture, path))
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn prepare(fixture: &Fixture, index: &mut Connection, warnings: &mut Vec<Value>) -> Result<()> {
    let references = index::references(&fixture.database, "unit")?;
    let prepared = index::prepare(&fixture.database, index, &references, warnings, later(), 0)?;
    assert_eq!(prepared, references.len());
    Ok(())
}

fn ingest(fixture: &Fixture, index: &mut Connection, warnings: &mut Vec<Value>) -> Result<bool> {
    let references = index::references(&fixture.database, "unit")?;
    index::ingest(&fixture.database, index, &references, warnings, later())
}

fn ingest_late(
    fixture: &Fixture,
    index: &mut Connection,
    warnings: &mut Vec<Value>,
) -> Result<bool> {
    let references = index::references(&fixture.database, "")?;
    index::ingest(
        &fixture.database,
        index,
        &references,
        warnings,
        Instant::now(),
    )
}

fn progress(index: &Connection) -> Result<(usize, u64, u64)> {
    Ok(index.query_row(
        "SELECT offset,(SELECT count(*) FROM versions WHERE dead IS NULL),(SELECT count(*) FROM versions WHERE dead IS NOT NULL) FROM sources",
        [],
        |row| {
            Ok((
                usize::try_from(row.get::<_, i64>(0)?).unwrap_or_default(),
                crate::storage::unsigned(row, 1)?,
                crate::storage::unsigned(row, 2)?,
            ))
        },
    )?)
}

fn rewrite(path: &std::path::Path, from: &str, to: &str) -> Result<()> {
    let text = fs::read_to_string(path)?;
    assert!(text.contains(from) && from.len() == to.len());
    fs::write(path, text.replace(from, to))?;
    Ok(())
}

#[test]
fn a_growing_transcript_past_one_pass_resumes_instead_of_restarting() -> Result<()> {
    let (fixture, path) = session(18)?;
    let mut index = index::open(&fixture.paths, 1000)?;
    let warnings = &mut Vec::new();
    prepare(&fixture, &mut index, warnings)?;
    assert!(!ingest(&fixture, &mut index, warnings)?);
    let (first, live, _) = progress(&index)?;
    assert!(first >= index::LIMIT && live > 0);

    fixture.append(&path, large("grown-in-pass", 100))?;
    assert!(!ingest(&fixture, &mut index, warnings)?);
    let (second, _, dead) = progress(&index)?;
    assert!(second >= first + index::LIMIT);
    assert_eq!(dead, 0);

    fixture.append(&path, large("grown-between-reads", 101))?;
    prepare(&fixture, &mut index, warnings)?;
    assert_eq!(progress(&index)?.0, second);
    assert!(ingest_late(&fixture, &mut index, warnings)?);
    assert_eq!(progress(&index)?.1, 20);

    fixture.append(&path, large("grown-after-completion", 102))?;
    prepare(&fixture, &mut index, warnings)?;
    assert!(ingest(&fixture, &mut index, warnings)?);
    let (end, live, dead) = progress(&index)?;
    assert_eq!(end as u64, fs::metadata(&path)?.len());
    assert_eq!((live, dead), (21, 0));
    assert!(warnings.is_empty(), "{warnings:?}");
    Ok(())
}

#[test]
fn a_second_reference_to_a_growing_session_does_not_use_up_the_deadline() -> Result<()> {
    let (fixture, path) = session(18)?;
    fixture.database.execute("INSERT INTO retained_sessions(unit,launch,runtime,session,name,host,cwd,env,path,started,observed) SELECT unit,'earlier',runtime,session,name,host,'/earlier',env,path,started,observed FROM retained_sessions", [])?;
    let references = index::references(&fixture.database, "unit")?;
    assert_eq!(references.len(), 2);
    let mut index = index::open(&fixture.paths, 1000)?;
    let warnings = &mut Vec::new();
    prepare(&fixture, &mut index, warnings)?;
    assert!(!ingest(&fixture, &mut index, warnings)?);
    let (first, _, _) = progress(&index)?;

    fixture.append(&path, large("grown", 100))?;
    let mut check = |references: &[index::Reference], deadline, start| {
        index::prepare(
            &fixture.database,
            &mut index,
            references,
            &mut Vec::new(),
            deadline,
            start,
        )
    };
    assert_eq!(check(&references, Instant::now(), 0)?, 0);
    assert_eq!(check(&references[..1], later(), 0)?, 1);
    assert_eq!(check(&references, Instant::now(), 1)?, 2);
    ingest_late(&fixture, &mut index, warnings)?;
    let (second, _, dead) = progress(&index)?;
    assert!(second > first);
    assert_eq!(dead, 0);
    Ok(())
}

#[test]
fn an_expired_deadline_allows_one_pass_over_one_source() -> Result<()> {
    let (fixture, _) = session(10)?;
    fixture.unit("tiny", "tiny")?;
    fixture.file("tiny", &[message("tiny", "small", 1, "body")])?;
    let mut index = index::open(&fixture.paths, 1000)?;
    let references = index::references(&fixture.database, "")?;
    let warnings = &mut Vec::new();
    index::prepare(
        &fixture.database,
        &mut index,
        &references,
        warnings,
        later(),
        0,
    )?;
    let unfinished = |index: &Connection| -> Result<i64> {
        let count = "SELECT count(*) FROM sources WHERE complete=0";
        Ok(index.query_row(count, [], |row| row.get(0))?)
    };
    let mut left = vec![unfinished(&index)?];
    while !ingest_late(&fixture, &mut index, warnings)? {
        left.push(unfinished(&index)?);
        assert!(left.len() < 8);
    }
    left.push(unfinished(&index)?);
    assert_eq!(left.first(), Some(&2));
    assert!(left.contains(&1), "{left:?}");
    assert_eq!(left.last(), Some(&0));
    Ok(())
}

#[test]
fn a_rewritten_prefix_is_indexed_again_from_the_start() -> Result<()> {
    for (event, prepared) in [(0, false), (0, true), (9, false)] {
        let (fixture, path) = session(10)?;
        let (old, new) = (format!("event-{event}"), format!("fresh-{event}"));
        let mut index = index::open(&fixture.paths, 1000)?;
        prepare(&fixture, &mut index, &mut Vec::new())?;
        assert!(!ingest(&fixture, &mut index, &mut Vec::new())?);
        if event == 9 {
            assert!(ingest(&fixture, &mut index, &mut Vec::new())?);
            fixture.append(&path, large("grown", 100))?;
            prepare(&fixture, &mut index, &mut Vec::new())?;
            assert_eq!(progress(&index)?.1, 10);
        }
        rewrite(&path, &format!("{old} x"), &format!("{new} x"))?;
        if event == 0 {
            fixture.append(&path, large("grown", 100))?;
        }
        if prepared {
            prepare(&fixture, &mut index, &mut Vec::new())?;
        } else {
            let mut warnings = Vec::new();
            assert!(!ingest(&fixture, &mut index, &mut warnings)?);
            assert_eq!(
                warnings,
                [json!("claude/session: transcript_changed_retry")]
            );
        }
        assert_eq!((progress(&index)?.0, progress(&index)?.1), (0, 0));
        search::passes(later(), |warnings| {
            prepare(&fixture, &mut index, warnings)?;
            ingest(&fixture, &mut index, warnings)
        })?;
        let texts = "SELECT count(*) FROM versions WHERE dead IS NULL AND text LIKE ?1";
        let count = |text: &str| index.query_row(texts, [text], |row| row.get::<_, i64>(0));
        assert_eq!(count(&format!("{old} %"))?, 0);
        assert_eq!(count(&format!("{new} %"))?, 1);
        assert_eq!(count("%")?, 11);
    }
    Ok(())
}

#[test]
fn a_search_over_a_rewritten_file_stays_partial_and_then_finds_the_new_text() -> Result<()> {
    let (fixture, path) = session(10)?;
    let request = |before: &str| {
        search::run(
            &fixture.database,
            &fixture.paths,
            Search {
                host: "local".into(),
                query: "fresh-0".into(),
                unit: String::new(),
                limit: 10,
                before: before.into(),
            },
            1000,
        )
    };
    let first = request("")?;
    assert_eq!(first["complete"], false);
    let cursor = token(&first, "before")?;
    for (from, to) in [("event-0 x", "stale-0 x"), ("stale-0 x", "fresh-0 x")] {
        rewrite(&path, from, to)?;
        let changed = request(cursor)?;
        assert_eq!(changed["complete"], false);
        assert_eq!(
            changed["warnings"],
            json!(["claude/session: transcript_changed_retry"])
        );
        let resumed = request(cursor)?;
        assert_eq!(resumed["complete"], false);
        assert_eq!(resumed["warnings"], json!([]));
    }
    let settled = fixture.search("fresh-0", 10, cursor)?;
    assert_eq!(settled["results"].as_array().map(Vec::len), Some(1));
    assert_eq!(settled["warnings"], json!([]));
    Ok(())
}

#[test]
fn a_source_lost_between_passes_keeps_its_warning() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    let path = fixture.file("session", &[message("session", "first", 1, "body")])?;
    let mut index = index::open(&fixture.paths, 1000)?;
    let mut attempts = 0;
    let warnings = search::passes(later(), |warnings| {
        attempts += 1;
        prepare(&fixture, &mut index, warnings)?;
        if attempts == 1 {
            fs::remove_file(&path)?;
            fs::create_dir(&path)?;
        }
        ingest(&fixture, &mut index, warnings)
    })?;
    assert_eq!(attempts, 2);
    assert_eq!(
        warnings,
        [json!("claude/session: transcript_missing_or_undiscovered")]
    );
    Ok(())
}

#[test]
fn passes_repeat_unfinished_work_only_until_the_deadline() {
    let mut attempts = 0;
    let settled = search::passes(later(), |_| {
        attempts += 1;
        Ok(attempts == 3)
    });
    assert!(settled.is_ok());
    assert_eq!(attempts, 3);
    let refused = search::passes(later(), |_| Err(Error::StoreBusy));
    assert!(matches!(refused, Err(Error::StoreBusy)));
    let mut attempts = 0;
    let expired = search::passes(Instant::now(), |_| {
        attempts += 1;
        Ok(false)
    });
    assert!(matches!(expired, Err(Error::DeliveryCode("timeout"))));
    assert_eq!(attempts, 1);
}

#[test]
fn index_open_skips_live_history() -> Result<()> {
    let fixture = Fixture::new()?;
    let db = index::open(&fixture.paths, 1000)?;
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<10001)
        INSERT INTO versions SELECT i,i,1,NULL,0,1,0,'{}','','' FROM n;
        DROP INDEX version_dead;
        PRAGMA user_version=0;",
    )?;
    drop(db);
    let upgraded = index::open(&fixture.paths, 1000)?;
    assert!(upgraded.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name='version_dead')",
        [],
        |row| row.get::<_, bool>(0),
    )?);
    upgraded.execute(
        "INSERT INTO versions VALUES('old','old',1,2,0,1,0,'{}','','')",
        [],
    )?;
    drop(upgraded);
    let mut db = crate::storage::open_connection(
        fixture.paths.session_index(),
        rusqlite::OpenFlags::default(),
    )?;
    db.progress_handler(1000, Some(|| true))?;
    index::configure(&db, 1001)?;
    db.progress_handler(0, None::<fn() -> bool>)?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM versions", [], |row| row
            .get::<_, i64>(0))?,
        10001
    );
    Ok(())
}

#[test]
fn index_open_finishes_interrupted_initialization() -> Result<()> {
    let fixture = Fixture::new()?;
    let db = index::open(&fixture.paths, 1000)?;
    db.execute_batch("DELETE FROM index_meta; PRAGMA user_version=0;")?;
    drop(db);
    let reopened = index::open(&fixture.paths, 1000)?;
    assert_eq!(
        reopened.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?,
        1
    );
    let generation: String = reopened.query_row(
        "SELECT generation FROM index_meta WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    assert!(!generation.is_empty());
    Ok(())
}
