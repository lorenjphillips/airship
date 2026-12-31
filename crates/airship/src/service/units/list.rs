use super::*;

const READ_BATCH: usize = 4;
const MAX_BYTES: usize = 512 * 1024;

#[derive(Default)]
pub(super) struct Cache {
    revision: u64,
    bytes: usize,
    rows: BTreeMap<String, Value>,
}

impl Cache {
    fn remember(&mut self, revision: u64, id: &str, value: &Value) {
        if self.revision > revision {
            return;
        }
        if self.revision != revision {
            *self = Self {
                revision,
                ..Self::default()
            };
        }
        if self.rows.contains_key(id) || self.bytes >= MAX_BYTES {
            return;
        }
        let Ok(encoded) = serde_json::to_vec(value) else {
            return;
        };
        if encoded.len() <= MAX_BYTES - self.bytes {
            self.bytes += encoded.len();
            self.rows.insert(id.to_owned(), value.clone());
        }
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
        && let Ok(mut saved) = context.list.write()
    {
        for (unit, value) in &rows {
            if !units::plain::is_plain(&unit.spec) && value["blocked"]["kind"] != "limit" {
                saved.remember(revision, &unit.id, value);
            }
        }
    }
    Ok(rows)
}
