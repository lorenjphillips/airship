use crate::storage::{Clock, SystemClock};
use std::{
    collections::VecDeque,
    io,
    sync::{Mutex, MutexGuard},
    time::Duration,
};

const KEPT: usize = 256;

struct Sleeps {
    total: Option<Duration>,
    intervals: VecDeque<(u64, u64)>,
}

impl Sleeps {
    const fn new() -> Self {
        Self {
            total: None,
            intervals: VecDeque::new(),
        }
    }

    fn observe(&mut self, total: Duration, now: u64) {
        let Some(previous) = self.total else {
            self.total = Some(total);
            return;
        };
        let slept = total.saturating_sub(previous).as_secs();
        if slept == 0 {
            return;
        }
        self.total = Some(total);
        let ended = self.intervals.back().map_or(0, |(_, to)| *to);
        let from = now.saturating_sub(slept).max(ended);
        if from >= now {
            return;
        }
        if self.intervals.len() == KEPT {
            self.intervals.pop_front();
        }
        self.intervals.push_back((from, now));
    }

    fn elapsed(&self, since: u64, now: u64) -> u64 {
        let asleep: u64 = self
            .intervals
            .iter()
            .map(|(from, to)| (*to).min(now).saturating_sub((*from).max(since)))
            .sum();
        now.saturating_sub(since).saturating_sub(asleep)
    }
}

static SLEEPS: Mutex<Sleeps> = Mutex::new(Sleeps::new());

#[cfg(target_os = "macos")]
fn clocks() -> (nix::time::ClockId, nix::time::ClockId) {
    use nix::{libc, time::ClockId};
    (
        ClockId::from_raw(libc::CLOCK_MONOTONIC_RAW),
        ClockId::from_raw(libc::CLOCK_UPTIME_RAW),
    )
}

#[cfg(target_os = "linux")]
fn clocks() -> (nix::time::ClockId, nix::time::ClockId) {
    use nix::time::ClockId;
    (ClockId::CLOCK_BOOTTIME, ClockId::CLOCK_MONOTONIC)
}

fn asleep_since_boot() -> io::Result<Duration> {
    let (running, awake) = clocks();
    let awake = Duration::from(awake.now()?);
    Ok(Duration::from(running.now()?).saturating_sub(awake))
}

fn current() -> Option<MutexGuard<'static, Sleeps>> {
    let mut sleeps = SLEEPS.lock().ok()?;
    if let Ok(total) = asleep_since_boot() {
        sleeps.observe(total, SystemClock.now());
    }
    Some(sleeps)
}

pub fn observe() {
    drop(current());
}

pub fn elapsed(since: u64, now: u64) -> u64 {
    current().map_or(now.saturating_sub(since), |sleeps| {
        sleeps.elapsed(since, now)
    })
}

pub fn intervals() -> Vec<(u64, u64)> {
    current().map_or_else(Vec::new, |sleeps| {
        sleeps.intervals.iter().copied().collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 3600;

    #[test]
    fn only_time_awake_counts_as_elapsed() {
        let mut sleeps = Sleeps::new();
        sleeps.observe(Duration::from_secs(9 * HOUR), 1000);
        assert_eq!(sleeps.elapsed(0, 1000), 1000);
        let woke = 1000 + 8 * HOUR;
        sleeps.observe(Duration::from_secs(17 * HOUR), woke);
        assert_eq!(sleeps.elapsed(400, woke + 60), 660);
        assert_eq!(sleeps.elapsed(woke, woke + 60), 60);
        assert_eq!(sleeps.elapsed(1000 + HOUR, woke + 60), 60);
        assert_eq!(sleeps.elapsed(400, 1000 + HOUR), 600);
        assert_eq!(sleeps.elapsed(woke + 60, woke), 0);
    }

    #[test]
    fn short_naps_accumulate_and_history_stays_bounded() {
        let mut sleeps = Sleeps::new();
        for step in 0..=10u64 {
            sleeps.observe(Duration::from_millis(step * 200), 1000);
        }
        assert_eq!(sleeps.intervals.iter().map(|(a, b)| b - a).sum::<u64>(), 1);
        for step in 1..=1000 {
            sleeps.observe(Duration::from_secs(2 + step * 10), 1000 + step * 60);
        }
        assert_eq!(sleeps.intervals.len(), KEPT);
        assert_eq!(sleeps.elapsed(1000 + 999 * 60, 1000 + 1000 * 60), 50);
    }
}
