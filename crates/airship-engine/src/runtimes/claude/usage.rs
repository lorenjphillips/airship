use std::collections::{BTreeMap, VecDeque};

use serde::Serialize;
use serde_json::Value;

use super::{session, string};
use crate::runtimes::sessions::TokenSplit;

pub fn epoch_seconds(value: &Value) -> Option<i64> {
    let at = epoch(value)?;
    Some(if at >= 1e11 { at / 1000.0 } else { at } as i64)
}

pub fn epoch(value: &Value) -> Option<f64> {
    if let Some(n) = value.as_f64().filter(|v| v.is_finite()) {
        return Some(n);
    }
    let s = value.as_str()?;
    let (date, time) = s.split_once('T')?;
    let mut date = date.split('-').map(str::parse::<i64>);
    let year = date.next()?.ok()?;
    let month = date.next()?.ok()?;
    let day = date.next()?.ok()?;
    if date.next().is_some() {
        return None;
    }
    if !(0..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if day > days_in_month {
        return None;
    }
    let (time, offset) = if let Some(time) = time.strip_suffix('Z') {
        (time, 0i64)
    } else {
        let index = time.find(['+', '-'])?;
        let (time, zone) = time.split_at(index);
        let (hours, minutes) = zone[1..].split_once(':')?;
        let hours: i64 = hours.parse().ok()?;
        let minutes: i64 = minutes.parse().ok()?;
        if !(0..=23).contains(&hours) || !(0..=59).contains(&minutes) {
            return None;
        }
        (
            time,
            (hours * 3600 + minutes * 60) * if zone.starts_with('-') { -1 } else { 1 },
        )
    };
    let mut clock = time.split(':');
    let hour: u32 = clock.next()?.parse().ok()?;
    let minute: u32 = clock.next()?.parse().ok()?;
    let second: f64 = clock.next()?.parse().ok()?;
    if clock.next().is_some() {
        return None;
    }
    if hour > 23 || minute > 59 || !(0.0..60.0).contains(&second) {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let days =
        era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + (153 * m + 2) / 5 + day - 1 - 719468;
    Some((days * 86400 + i64::from(hour) * 3600 + i64::from(minute) * 60 - offset) as f64 + second)
}

pub fn limit_message(text: &str) -> bool {
    let head: String = text
        .trim_start()
        .chars()
        .take(160)
        .collect::<String>()
        .to_lowercase()
        .replace('\u{2019}', "'");
    [
        "you've hit your",
        "you've reached your",
        "you're out of usage credits",
    ]
    .iter()
    .any(|prefix| head.starts_with(prefix))
        || head.contains("usage limit reached")
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct UsageWindow {
    pub id: String,
    pub used_percent: Option<serde_json::Number>,
    pub window_minutes: u32,
    pub resets_at: Option<f64>,
    pub observed_at: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct UsageSnapshot {
    pub plan: Option<String>,
    pub observed_at: i64,
    pub windows: Vec<UsageWindow>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ContextSnapshot {
    pub session_id: String,
    pub window: u64,
    pub model: Option<String>,
    pub observed_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct StatusLineObservation {
    pub usage_snapshot: Option<UsageSnapshot>,
    pub context_snapshot: Option<ContextSnapshot>,
}

pub fn statusline(payload: &[u8], session_id: &str, observed_at: i64) -> StatusLineObservation {
    let Ok(value) = serde_json::from_slice::<Value>(payload) else {
        return StatusLineObservation::default();
    };
    if session_id.is_empty() || value["session_id"] != session_id {
        return StatusLineObservation::default();
    }
    let windows: Vec<_> = [("five_hour", 300), ("seven_day", 10080)]
        .into_iter()
        .filter_map(|(id, minutes)| {
            let window = &value["rate_limits"][id];
            let percent = window["used_percentage"]
                .as_number()
                .filter(|number| {
                    number
                        .as_f64()
                        .is_some_and(|n| n.is_finite() && (0.0..=100.0).contains(&n))
                })
                .cloned();
            let reset = epoch(&window["resets_at"]);
            if percent.is_none() && reset.is_none() {
                return None;
            }
            Some(UsageWindow {
                id: id.into(),
                used_percent: percent,
                window_minutes: minutes,
                resets_at: reset,
                observed_at,
            })
        })
        .collect();
    let plan = ["subscription_type", "plan_type"]
        .iter()
        .find_map(|key| value[*key].as_str().filter(|s| !s.is_empty()))
        .map(String::from);
    let usage_snapshot = (!windows.is_empty()).then_some(UsageSnapshot {
        plan,
        windows,
        observed_at,
    });
    let context_snapshot = value["context_window"]["context_window_size"]
        .as_u64()
        .filter(|w| *w > 0)
        .map(|window| ContextSnapshot {
            session_id: session_id.into(),
            window,
            model: value["model"]["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(String::from),
            observed_at,
        });
    StatusLineObservation {
        usage_snapshot,
        context_snapshot,
    }
}

pub fn observed_window(snapshot: &ContextSnapshot, session_id: &str) -> Option<u64> {
    (snapshot.session_id == session_id && !session_id.is_empty() && snapshot.window > 0)
        .then_some(snapshot.window)
}

pub fn context_window(model: Option<&str>, roster_window: Option<u64>) -> u64 {
    roster_window.filter(|w| *w > 0).unwrap_or_else(|| {
        if model.is_some_and(|m| m.ends_with("[1m]")) {
            1_000_000
        } else {
            200_000
        }
    })
}

#[derive(Clone, Debug, Default)]
pub struct TokenUsage {
    messages: BTreeMap<(String, String), u64>,
    order: VecDeque<(String, String)>,
    settled: u64,
    pub observed_at: Option<f64>,
    retained_bytes: usize,
}

pub(super) fn has_tokens(usage: &Value) -> bool {
    [
        "input_tokens",
        "output_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ]
    .iter()
    .any(|key| usage.get(*key).is_some())
}

impl TokenUsage {
    pub fn consume(&mut self, record: &Value) {
        const KEY_BUDGET: usize = 1024 * 1024;
        let message = &record["message"];
        if record["type"] != "assistant" || !has_tokens(&message["usage"]) {
            return;
        }
        let Some(total) = session::usage_tokens(&message["usage"], true) else {
            return;
        };
        let id = message
            .get("id")
            .or_else(|| record.get("uuid"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let request = string(&record["requestId"]);
        if id.is_empty() || request.len() + id.len() > KEY_BUDGET {
            return;
        }
        let key = (request.into(), id.into());
        if !self.messages.contains_key(&key) {
            self.retained_bytes += key.0.len() + key.1.len();
            self.order.push_back(key.clone());
            while self.order.len() > 1024 || self.retained_bytes > KEY_BUDGET {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.retained_bytes -= oldest.0.len() + oldest.1.len();
                let tokens = self.messages.remove(&oldest).unwrap_or_default();
                self.settled = self.settled.saturating_add(tokens);
            }
        }
        let current = self.messages.entry(key).or_default();
        *current = (*current).max(total);
        if let Some(time) = epoch(&record["timestamp"]) {
            self.observed_at = Some(self.observed_at.unwrap_or(0.0).max(time));
        }
    }
    pub fn tokens(&self) -> Option<u64> {
        if self.messages.is_empty() {
            None
        } else {
            self.messages
                .values()
                .try_fold(self.settled, |a, b| a.checked_add(*b))
        }
    }
}

pub fn split(usage: &Value, total: u64) -> TokenSplit {
    let write = usage["cache_creation_input_tokens"].as_u64();
    let read = usage["cache_read_input_tokens"].as_u64();
    TokenSplit {
        input: usage["input_tokens"].as_u64(),
        cache_write: write,
        cache_write_5m: usage["cache_creation"]["ephemeral_5m_input_tokens"].as_u64(),
        cache_write_1h: usage["cache_creation"]["ephemeral_1h_input_tokens"].as_u64(),
        cache_read: read,
        output: usage["output_tokens"].as_u64(),
        reasoning: usage["output_tokens_details"]["thinking_tokens"].as_u64(),
        requests: Some(u64::from(total > 0)),
        cold_requests: write.zip(read).map(|(write, read)| u64::from(write > read)),
    }
}
