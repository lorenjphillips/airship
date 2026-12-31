use super::*;

const READ_BATCH: usize = 4;
const MAX_BYTES: usize = 512 * 1024;

#[derive(Default)]
pub(super) struct Cache {
    revision: u64,
    bytes: usize,
    rows: BTreeMap<String, Value>,
}

struct Budget(usize);

impl std::io::Write for Budget {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let count = self.0.min(buf.len());
        self.0 -= count;
        Ok(count)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn remember(cache: &RwLock<Cache>, revision: u64, rows: &[(&units::Unit, Value)]) {
    let Ok(saved) = cache.read() else {
        return;
    };
    let current = saved.revision == revision;
    if saved.revision > revision || (current && saved.bytes == MAX_BYTES) {
        return;
    }
    let before = (saved.revision, saved.bytes);
    let mut budget = Budget(if current {
        MAX_BYTES - saved.bytes
    } else {
        MAX_BYTES
    });
    let missing = rows
        .iter()
        .filter(|(unit, value)| {
            (!current || !saved.rows.contains_key(&unit.id))
                && !units::plain::is_plain(&unit.spec)
                && value["blocked"]["kind"] != "limit"
        })
        .collect::<Vec<_>>();
    drop(saved);
    if missing.is_empty() {
        return;
    }
    let mut additions = Vec::new();
    for (unit, value) in missing {
        if budget.0 == 0 || serde_json::to_writer(&mut budget, value).is_err() {
            budget.0 = 0;
            break;
        }
        additions.push((unit.id.clone(), value.clone()));
    }
    if let Ok(mut saved) = cache.write()
        && (saved.revision, saved.bytes) == before
    {
        if !current {
            saved.rows.clear();
            saved.revision = revision;
        }
        saved.bytes = MAX_BYTES - budget.0;
        saved.rows.extend(additions);
    }
}

async fn row(
    service: &Service,
    cache: &RwLock<Cache>,
    unit: &units::Unit,
    revision: Option<u64>,
) -> Result<Value, ErrorRecord> {
    if let Some(revision) = revision
        && let Ok(saved) = cache.read()
        && saved.revision == revision
        && let Some(row) = saved.rows.get(&unit.id)
    {
        return Ok(row.clone());
    }
    let mut value = super::super::observations::observed_unit(service, unit).await?;
    airship_engine::delivery::omit_delivered(&mut value);
    Ok(value)
}

pub(super) async fn rows<'a>(
    service: &Service,
    context: &Context,
    selected: &[&'a units::Unit],
    revision: Option<u64>,
) -> Result<Vec<(&'a units::Unit, Value)>, ErrorRecord> {
    let mut rows = Vec::with_capacity(selected.len());
    for batch in selected.chunks(READ_BATCH) {
        let reads = batch
            .iter()
            .map(|unit| row(service, &context.list, unit, revision));
        for (&unit, result) in batch.iter().zip(crate::async_util::join_all(reads).await) {
            rows.push((unit, result?));
        }
    }
    if let Some(revision) = revision
        && service
            .writer
            .completed_revision()
            .is_some_and(|current| current.all == revision)
    {
        remember(&context.list, revision, &rows);
    }
    Ok(rows)
}
