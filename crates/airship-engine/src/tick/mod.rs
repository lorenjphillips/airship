pub mod framework;
use crate::units::{Unit, session_ops::State};
use serde::{Deserialize, Serialize};

const LANE_RESTARTS: usize = 3;
const LANE_WINDOW: u64 = 300;

#[derive(Clone, Copy, Debug)]
pub struct Policy {
    pub restart_after: u64,
    pub max_restarts: usize,
    pub restart_window: u64,
    pub elapsed: fn(u64, u64) -> u64,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            restart_after: 1800,
            max_restarts: 3,
            restart_window: 21600,
            elapsed: crate::awake::elapsed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Moving,
    Refreshing,
    Live,
    Stopped,
    Waiting,
    Giveup,
    Restart,
}

pub fn plan(
    unit: &Unit,
    state: &State,
    dead: bool,
    moving: bool,
    now: u64,
    fast: bool,
    policy: Policy,
) -> (Action, State) {
    let mut next = state.clone();
    if moving {
        return (Action::Moving, next);
    }
    if state
        .refresh
        .as_ref()
        .is_some_and(|cycle| !cycle.phase.is_empty())
    {
        return (Action::Refreshing, next);
    }
    if !matches!(unit.phase.as_str(), "live" | "stopped") {
        return (Action::Stopped, next);
    }
    if !dead {
        next.restart_giveup = false;
        next.exited_seen = None;
        if state.restart_launch.as_deref() != Some(unit.launch_id.as_str()) {
            next.restart_times.clear();
            next.restart_launch = None;
        }
        return (Action::Live, next);
    }
    let seen = *next.exited_seen.get_or_insert(now);
    if fast || state.disabled || state.in_place || !unit.spec.capabilities.contains("restart") {
        return (Action::Stopped, next);
    }
    if exhausted(&mut next, now, policy) {
        return (Action::Giveup, next);
    }
    if looping(unit, &mut next, now, policy) || (policy.elapsed)(seen, now) < policy.restart_after {
        return (Action::Waiting, next);
    }
    if !matches!(unit.phase.as_str(), "live" | "stopped") {
        return (Action::Waiting, next);
    }
    restarted(unit, next, now)
}

pub fn resume(unit: &Unit, mut next: State, now: u64, policy: Policy) -> (Action, State) {
    if exhausted(&mut next, now, policy) {
        return (Action::Giveup, next);
    }
    if looping(unit, &mut next, now, policy) {
        return (Action::Waiting, next);
    }
    restarted(unit, next, now)
}

fn looping(unit: &Unit, next: &mut State, now: u64, policy: Policy) -> bool {
    next.recent_restarts
        .retain(|time| (policy.elapsed)(*time, now) < LANE_WINDOW);
    unit.spec.role == "lane" && next.recent_restarts.len() >= LANE_RESTARTS
}

fn exhausted(next: &mut State, now: u64, policy: Policy) -> bool {
    next.restart_times
        .retain(|time| time.saturating_add(policy.restart_window) > now);
    let exhausted = next.restart_times.len() >= policy.max_restarts;
    next.restart_giveup |= exhausted;
    exhausted
}

fn restarted(unit: &Unit, mut next: State, now: u64) -> (Action, State) {
    next.restart_times.push(now);
    next.recent_restarts.push(now);
    next.restart_launch = Some(unit.launch_id.clone());
    next.exited_seen = None;
    (Action::Restart, next)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn unit() -> Result<Unit, serde_json::Error> {
        serde_json::from_value(
            serde_json::json!({"id":"fixture-unit","name":"fixture","host":"local","spec":{"role":"agent","runtime":"fixture","cwd":"/fixture","tier":null,"weight":null,"model":null,"effort":null,"permissions":"ask","framework":"none","parent":null,"tags":{},"capabilities":["restart"],"oneshot":false,"launch":{"unit":"fixture","cwd":"/fixture","unit_dir":"/fixture/unit","mode":"tui","model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,"session_id":"fixture-session","resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}},"launch_id":"fixture-launch","session_id":"fixture-session","pane":"%1","phase":"live","diagnostic":null,"revision":1,"started":1,"closed":null,"operation_id":"fixture-operation"}),
        )
    }
    #[test]
    fn restart_waits_and_obeys_limit_and_suppression() -> Result<(), serde_json::Error> {
        let unit = unit()?;
        let policy = Policy {
            restart_after: 10,
            max_restarts: 1,
            restart_window: 100,
            elapsed: |since, now| now.saturating_sub(since),
        };
        let (action, state) = plan(&unit, &State::default(), true, false, 10, false, policy);
        assert_eq!(action, Action::Waiting);
        assert_eq!(
            plan(&unit, &state, true, false, 19, false, policy).0,
            Action::Waiting
        );
        let (action, state) = plan(&unit, &state, true, false, 20, false, policy);
        assert_eq!(action, Action::Restart);
        assert_eq!(
            plan(&unit, &state, true, false, 21, false, policy).0,
            Action::Giveup
        );
        assert_eq!(
            plan(&unit, &state, true, true, 21, false, policy).0,
            Action::Moving
        );
        assert_eq!(
            plan(
                &unit,
                &State {
                    disabled: true,
                    ..Default::default()
                },
                true,
                false,
                100,
                false,
                policy
            )
            .0,
            Action::Stopped
        );
        assert_eq!(
            plan(&unit, &State::default(), true, false, 100, true, policy).0,
            Action::Stopped
        );
        let (action, state) = resume(&unit, State::default(), 100, policy);
        assert_eq!(action, Action::Restart);
        let (action, state) = resume(&unit, state, 101, policy);
        assert_eq!(action, Action::Giveup);
        assert!(state.restart_giveup);
        assert_eq!(resume(&unit, state, 300, policy).0, Action::Restart);
        Ok(())
    }

    #[test]
    fn a_crash_looping_lane_restarts_three_times_in_five_minutes() -> Result<(), serde_json::Error>
    {
        let mut unit = unit()?;
        unit.spec.role = "lane".into();
        let policy = Policy {
            restart_after: 0,
            max_restarts: 100,
            elapsed: |since, now| now.saturating_sub(since),
            ..Policy::default()
        };
        for interrupted in [false, true] {
            let mut state = State::default();
            let mut restarts = Vec::new();
            for now in (1000..1400).step_by(20) {
                let (action, next) = if interrupted {
                    resume(&unit, state, now, policy)
                } else {
                    plan(&unit, &state, true, false, now, false, policy)
                };
                if action == Action::Restart {
                    restarts.push(now);
                    unit.launch_id = format!("launch-{now}");
                }
                state = plan(&unit, &next, false, false, now + 10, false, policy).1;
            }
            assert_eq!(restarts, [1000, 1020, 1040, 1300, 1320, 1340]);
        }
        Ok(())
    }

    #[test]
    fn restart_delay_excludes_time_asleep() -> Result<(), serde_json::Error> {
        let unit = unit()?;
        let policy = Policy {
            restart_after: 1800,
            elapsed: |since, now| now.saturating_sub(since).saturating_sub(28800),
            ..Policy::default()
        };
        let (_, exited) = plan(&unit, &State::default(), true, false, 1000, false, policy);
        assert_eq!(
            plan(&unit, &exited, true, false, 30000, false, policy).0,
            Action::Waiting
        );
        assert_eq!(
            plan(&unit, &exited, true, false, 31600, false, policy).0,
            Action::Restart
        );
        Ok(())
    }
}
