use super::timestamp_opt;
use crate::runtimes::sessions::TokenSplit;
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Snapshot {
    pub account: Option<String>,
    pub plan: Option<String>,
    pub session_id: Option<String>,
    pub tokens: Option<u64>,
    pub observed_at: Option<f64>,
    pub windows: Vec<Window>,
    pub reconcile: bool,
    pub limit_until: Option<f64>,
    #[serde(skip)]
    plan_at: Option<f64>,
    #[serde(skip)]
    limit_at: Option<f64>,
}
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Window {
    pub id: String,
    pub used_percent: Option<f64>,
    pub window_minutes: Option<u64>,
    pub resets_at: Option<f64>,
    pub observed_at: f64,
}
impl Snapshot {
    pub fn observe(&mut self, record: &Value, expected_sid: &str) {
        let p = &record["payload"];
        if record["type"] == "session_meta" {
            if p["id"].as_str() == Some(expected_sid) {
                self.session_id = Some(expected_sid.into());
                self.account = p["creator_account_id"].as_str().and_then(|s| {
                    if s.len() <= 256 {
                        Some(s.to_owned())
                    } else {
                        self.reconcile = true;
                        None
                    }
                });
            } else {
                *self = Self::default();
                self.reconcile = true;
            }
            return;
        }
        if self.session_id.as_deref() != Some(expected_sid)
            || record["type"] != "event_msg"
            || p["type"] != "token_count"
        {
            return;
        }
        let at = timestamp_opt(&record["timestamp"]);
        let total = &p["info"]["total_token_usage"];
        let tokens = total["input_tokens"]
            .as_u64()
            .zip(total["output_tokens"].as_u64())
            .and_then(|(a, b)| a.checked_add(b))
            .or(total["total_tokens"].as_u64());
        if let Some(tokens) = tokens
            && !self.observed_at.zip(at).is_some_and(|(old, new)| old > new)
        {
            self.tokens = Some(tokens);
            self.observed_at = at;
        }
        let Some(at) = at else {
            return;
        };
        let limits = &p["rate_limits"];
        if let Some(plan) = limits["plan_type"].as_str()
            && self.plan_at.is_none_or(|old| old <= at)
        {
            self.plan = Some(bounded(plan, 128));
            self.plan_at = Some(at);
        }
        if limits.is_object() && self.limit_at.is_none_or(|old| old <= at) {
            self.limit_at = Some(at);
            self.limit_until = limit_until(limits);
        }
        let bucket = limits["limit_id"]
            .as_str()
            .or(limits["quota_id"].as_str())
            .unwrap_or("default");
        for name in ["primary", "secondary"] {
            let native = &limits[name];
            if !native.is_object() {
                continue;
            }
            if bucket.len() > 256 {
                self.reconcile = true;
                continue;
            }
            let id = format!("{bucket}:{name}");
            let window = Window {
                id: id.clone(),
                used_percent: native["used_percent"]
                    .as_f64()
                    .filter(|n| n.is_finite() && (0.0..=100.0).contains(n)),
                window_minutes: native["window_minutes"].as_u64(),
                resets_at: native["resets_at"].as_f64(),
                observed_at: at,
            };
            if let Some(i) = self.windows.iter().position(|w| w.id == id) {
                if self.windows[i].observed_at <= at {
                    self.windows[i] = window;
                }
            } else if self.windows.len() < 64 {
                self.windows.push(window);
            } else {
                self.reconcile = true;
            }
        }
    }
}

impl Snapshot {
    pub fn public(&self) -> Value {
        serde_json::json!({"plan":self.plan,"observed_at":self.observed_at,"windows":self.windows,"limit_until":self.limit_until})
    }
}

pub fn split(info: &Value, total: u64) -> TokenSplit {
    let sum = &info["total_token_usage"];
    let last = &info["last_token_usage"];
    let write = sum["cache_write_input_tokens"].as_u64();
    let read = sum["cached_input_tokens"].as_u64();
    TokenSplit {
        input: sum["input_tokens"].as_u64().and_then(|input| {
            input
                .checked_sub(read.unwrap_or(0))?
                .checked_sub(write.unwrap_or(0))
        }),
        cache_write: write,
        cache_read: read,
        output: sum["output_tokens"].as_u64(),
        reasoning: sum["reasoning_output_tokens"].as_u64(),
        requests: Some(u64::from(total > 0)),
        cold_requests: last["cache_write_input_tokens"]
            .as_u64()
            .zip(last["cached_input_tokens"].as_u64())
            .map(|(write, read)| u64::from(write > read)),
        ..TokenSplit::default()
    }
}

fn limit_until(limits: &Value) -> Option<f64> {
    let reached = limits["rate_limit_reached_type"].as_str()?;
    let reset = |name: &str| limits[name]["resets_at"].as_f64();
    let full = |name: &str| {
        limits[name]["used_percent"]
            .as_f64()
            .is_some_and(|used| used >= 100.0)
    };
    let latest = |names: &[&str]| {
        names
            .iter()
            .filter_map(|name| reset(name))
            .fold(None, |latest: Option<f64>, value| {
                Some(latest.map_or(value, |latest| latest.max(value)))
            })
    };
    let exhausted: Vec<&str> = ["primary", "secondary"]
        .into_iter()
        .filter(|name| full(name))
        .collect();
    latest(&exhausted)
        .or_else(|| {
            ["primary", "secondary"]
                .into_iter()
                .find(|name| reached.contains(name))
                .and_then(reset)
        })
        .or_else(|| latest(&["primary", "secondary"]))
}

fn bounded(s: &str, limit: usize) -> String {
    let mut end = s.len().min(limit);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].into()
}

pub fn read_tail(path: &std::path::Path, expected_sid: &str) -> Snapshot {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::fs::MetadataExt;
    let started = std::time::Instant::now();
    let mut snapshot = Snapshot::default();
    if path.extension().is_some_and(|s| s == "zst") {
        return snapshot;
    }
    let result = (|| -> std::io::Result<()> {
        let mut budget = 65536;
        let Some((meta, identity)) = super::session::read_metadata(path, &mut budget) else {
            return Ok(());
        };
        if meta["id"].as_str() != Some(expected_sid) {
            return Ok(());
        }
        snapshot.observe(
            &serde_json::json!({"type":"session_meta","payload":meta}),
            expected_sid,
        );
        let mut file = std::fs::File::open(path)?;
        let before = file.metadata()?;
        if before.dev() != identity.device || before.ino() != identity.inode {
            snapshot = Snapshot::default();
            snapshot.reconcile = true;
            return Ok(());
        }
        let start = before.len().saturating_sub(512 * 1024);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.by_ref().take(512 * 1024).read_to_end(&mut bytes)?;
        let mut offset = 0;
        if start > 0 {
            offset = bytes
                .iter()
                .position(|b| *b == b'\n')
                .map(|n| n + 1)
                .unwrap_or(bytes.len());
        }
        let deadline = started + std::time::Duration::from_millis(10);
        for raw in bytes[offset..].split_inclusive(|b| *b == b'\n') {
            if std::time::Instant::now() >= deadline {
                snapshot.reconcile = true;
                break;
            }
            if raw.last() != Some(&b'\n') {
                break;
            }
            if let Ok(record) = serde_json::from_slice::<Value>(raw) {
                snapshot.observe(&record, expected_sid);
            }
        }
        let after = file.metadata()?;
        if before.len() != after.len()
            || before.mtime() != after.mtime()
            || before.mtime_nsec() != after.mtime_nsec()
            || before.ctime() != after.ctime()
            || before.ctime_nsec() != after.ctime_nsec()
        {
            snapshot = Snapshot::default();
            snapshot.reconcile = true;
        }
        Ok(())
    })();
    if result.is_err() {
        snapshot.reconcile = true;
    }
    snapshot
}
