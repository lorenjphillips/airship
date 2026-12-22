use super::*;
use std::time::{Duration, Instant};

const RECORD: usize = 1024 * 1024;

fn large(id: &str, at: u64) -> Value {
    message("session", id, at, &format!("{id} {}", "x".repeat(RECORD)))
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
    assert!(ingest(&fixture, &mut index, warnings)?);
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
fn a_rewritten_prefix_is_indexed_again_from_the_start() -> Result<()> {
    for prepared in [false, true] {
        let (fixture, path) = session(10)?;
        let mut index = index::open(&fixture.paths, 1000)?;
        prepare(&fixture, &mut index, &mut Vec::new())?;
        assert!(!ingest(&fixture, &mut index, &mut Vec::new())?);
        rewrite(&path, "event-0 x", "fresh-0 x")?;
        fixture.append(&path, large("grown", 100))?;
        if prepared {
            prepare(&fixture, &mut index, &mut Vec::new())?;
        } else {
            let refused = ingest(&fixture, &mut index, &mut Vec::new());
            assert!(matches!(refused, Err(Error::RevisionChanged)));
        }
        assert_eq!((progress(&index)?.0, progress(&index)?.1), (0, 0));
        search::passes(later(), |warnings| {
            prepare(&fixture, &mut index, warnings)?;
            ingest(&fixture, &mut index, warnings)
        })?;
        let texts = "SELECT count(*) FROM versions WHERE dead IS NULL AND text LIKE ?1";
        let count = |text: &str| index.query_row(texts, [text], |row| row.get::<_, i64>(0));
        assert_eq!(count("event-0 %")?, 0);
        assert_eq!(count("fresh-0 %")?, 1);
        assert_eq!(count("%")?, 11);
    }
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
fn passes_repeat_changed_files_only_until_the_deadline() {
    let mut attempts = 0;
    let settled = search::passes(later(), |_| {
        attempts += 1;
        if attempts < 3 {
            return Err(Error::RevisionChanged);
        }
        Ok(true)
    });
    assert!(settled.is_ok());
    assert_eq!(attempts, 3);
    let refused = search::passes(later(), |_| Err(Error::StoreBusy));
    assert!(matches!(refused, Err(Error::StoreBusy)));
    let mut attempts = 0;
    let expired = search::passes(Instant::now(), |_| {
        attempts += 1;
        Err(Error::RevisionChanged)
    });
    assert!(matches!(expired, Err(Error::RevisionChanged)));
    assert_eq!(attempts, 1);
}
