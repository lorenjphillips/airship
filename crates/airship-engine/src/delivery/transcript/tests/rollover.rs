use super::*;

fn at_limit(fixture: &Fixture) -> Result<String> {
    fixture.append(&[user(0, "header")])?;
    let header = fixture.read(Window::Tail(1))?;
    let start = header.source.offset;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(fixture.path())?;
    let end = start + LARGEST;
    let pending = format!("{}\n", call("active"));
    let resume = end - pending.len() as u64;
    file.seek(SeekFrom::Start(resume - 1))?;
    file.write_all(b"\n")?;
    file.write_all(pending.as_bytes())?;
    let mut history = Sha256::new();
    cursor::extend(&File::open(fixture.path())?, &mut history, start, end)?;
    let digest = cursor::fingerprint(history);
    Ok(format!(
        "{PREFIX}.{}.{start}.{digest}.-.{end}.{resume}",
        header.scope
    ))
}

#[test]
fn drained_rollover_reads_the_union_and_checks_both_edges() -> Result<()> {
    let fixture = Fixture::new()?;
    let previous = at_limit(&fixture)?;
    let before = fixture.path().metadata()?.len();
    fixture.append(&[result("active"), user(1, &"a".repeat(70_000)), call("next")])?;
    let growth = fixture.path().metadata()?.len() - before;
    let (base, _) = previous.rsplit_once('.').ok_or(Error::NotFound)?;
    let too_old = format!("{base}.{}", before - PENDING - 1);
    assert!(fixture.read(Window::Follow(&too_old, 1))?.reset);
    let fields: Vec<_> = previous.split('.').collect();
    let forged = previous.replace(fields[3], &"0".repeat(64)).replace(
        ".-.",
        &format!(".{}.", cursor::stamp(&fixture.path().metadata()?)),
    );
    assert!(fixture.read(Window::Follow(&forged, 1))?.reset);
    HASH_READS.set(0);
    let delta = fixture.read(Window::Follow(&previous, 3))?;
    assert!(!delta.reset);
    assert_eq!(HASH_READS.get(), LARGEST + growth);
    assert_eq!(delta.events[0]["update_only"], true);
    assert_eq!(delta.events[0]["tool"]["result"]["text"], "done");
    let token = delta.cursor.as_deref().ok_or(Error::NotFound)?;
    fixture.append(&[result("next")])?;
    let completed = fixture.read(Window::After(token, 5))?;
    assert!(!completed.reset);
    assert_eq!(completed.events[0]["id"], delta.events[2]["id"]);
    assert_eq!(completed.events[0]["tool"]["status"], "ok");

    let mut writer = std::fs::OpenOptions::new()
        .write(true)
        .open(fixture.path())?;
    writer.seek(SeekFrom::Start(before - LARGEST + 1))?;
    writer.write_all(b"x")?;
    assert!(fixture.read(Window::Follow(&previous, 1))?.reset);
    assert!(!fixture.read(Window::Follow(token, 1))?.reset);
    writer.seek(SeekFrom::Start(before - LARGEST + growth))?;
    writer.write_all(b"x")?;
    assert!(fixture.read(Window::After(token, 1))?.reset);
    Ok(())
}

#[test]
fn short_batch_and_torn_last_record_only_commit_consumed_bytes() -> Result<()> {
    let fixture = Fixture::new()?;
    let previous = at_limit(&fixture)?;
    fixture.append(&[user(1, "first"), result("active")])?;
    let mut writer = std::fs::OpenOptions::new()
        .append(true)
        .open(fixture.path())?;
    serde_json::to_writer(&mut writer, &user(2, "last"))?;
    HASH_READS.set(0);
    let first = fixture.read(Window::Follow(&previous, 1))?;
    assert!(!first.reset);
    assert_eq!(first.events[0]["text"], "first");
    assert_eq!(HASH_READS.get(), 2 * LARGEST);
    let token = first.cursor.as_deref().ok_or(Error::NotFound)?;
    let second = fixture.read(Window::After(token, 5))?;
    assert!(!second.reset);
    assert_eq!(second.events.len(), 1);
    assert_eq!(second.events[0]["tool"]["status"], "ok");
    assert_eq!(HASH_READS.get(), 4 * LARGEST);
    writer.write_all(b"\n")?;
    let last = fixture.read(Window::Follow(
        second.cursor.as_deref().ok_or(Error::NotFound)?,
        1,
    ))?;
    assert!(!last.reset);
    assert_eq!(texts(&last.page()), ["last"]);
    Ok(())
}
