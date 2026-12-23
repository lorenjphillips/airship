use super::*;

const TIMED: [&str; 3] = ["idle", "stall", "gate-due"];

pub fn timed_check(id: &str) -> bool {
    TIMED.contains(&id)
}

pub(super) struct Nudges {
    own: f64,
    last: f64,
    unanswered: u64,
}

impl Nudges {
    pub(super) fn read(previous: &Value, last_sent: f64, activity: &Value) -> Self {
        let own = previous["sent"].as_f64().unwrap_or(0.0);
        let changed = activity["changed_at"].as_f64().is_some_and(|at| at > own)
            || previous["lanes"] != activity["lanes"];
        let recorded = previous["repeats"].as_u64().unwrap_or(0);
        Self {
            own,
            last: own.max(last_sent),
            unanswered: if changed { 0 } else { recorded },
        }
    }

    pub(super) fn wait(&self, settings: &Value, now: f64) -> bool {
        let number = |key: &str, default: f64| settings[key].as_f64().unwrap_or(default);
        let gap = number("tick.nudge_gap_minutes", 60.0);
        let longest = number("tick.nudge_gap_max_minutes", 480.0).max(gap);
        let backoff = number("tick.nudge_backoff", 2.0).max(1.0);
        let own_gap = (gap * backoff.powf(self.unanswered as f64)).min(longest);
        now - self.last < gap * 60.0 || self.unanswered > 0 && now - self.own < own_gap * 60.0
    }

    pub(super) fn record(&self, state: &mut Value, now: &Value, activity: &Value) {
        state["sent"] = now.clone();
        state["repeats"] = json!(self.unanswered.saturating_add(1));
        state["lanes"] = activity["lanes"].clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Quiet;

    impl Host for Quiet {
        fn run(&mut self, argv: &[String], _: Option<&Path>) -> Result<Output> {
            let stdout = if argv.iter().any(|arg| arg == "merged") {
                "[]"
            } else {
                r#"[{"number":1}]"#
            };
            Ok(Output {
                code: 0,
                stdout: stdout.into(),
                stderr: String::new(),
            })
        }
        fn airship_bin(&self) -> &Path {
            Path::new("/fixture/airship")
        }
        fn framework_dir(&self) -> &Path {
            Path::new("/fixture/default")
        }
        fn warning(&mut self, _: &str) {}
    }

    struct Clock {
        minute: u64,
        request: Value,
        pending: Value,
    }

    impl Clock {
        fn new(id: &str, settings: Value) -> Self {
            let request = json!({"hook":"tick.check","id":id,"settings":settings,"state":{},"input":{
                "units":[{"name":"planner","role":"orchestrator","unit_id":"u-one","activity":"idle",
                    "since":0,"started":0}],
                "last_sent":{},"activity":{"u-one":{"changed_at":0,"lanes":"none"}}}});
            Self {
                minute: 1000,
                request,
                pending: Value::Null,
            }
        }

        fn due(&mut self) -> Result<bool> {
            self.request["now"] = json!(self.minute * 60);
            let mut reply = hook("default.ticks", &self.request, &mut Quiet)?;
            assert_eq!(reply["ok"], true, "{reply}");
            self.request["state"] = reply["state"].take();
            self.pending = reply["result"]["actions"][0].clone();
            Ok(!self.pending.is_null())
        }

        fn other_sent(&mut self) {
            self.request["input"]["last_sent"]["planner"] = json!(self.minute * 60);
        }

        fn sent(&mut self) {
            self.other_sent();
            self.request["state"]["u-one"] = self.pending["seen"].clone();
        }

        fn gap(&mut self) -> Result<u64> {
            let from = self.minute;
            while !self.due()? {
                self.minute += 10;
                assert!(self.minute < from + 10_000);
            }
            self.sent();
            Ok(self.minute - from)
        }

        fn gaps(&mut self, count: usize) -> Result<Vec<u64>> {
            (0..count).map(|_| self.gap()).collect()
        }
    }

    #[test]
    fn unchanged_nudges_back_off_to_the_limit() -> Result<()> {
        for id in ["idle", "stall"] {
            let mut clock = Clock::new(id, json!({}));
            assert_eq!(clock.gaps(6)?, [0, 120, 240, 480, 480, 480], "{id}");
        }
        for (settings, expected) in [
            (json!({"tick.nudge_backoff":1}), [0, 60, 60, 60]),
            (json!({"tick.nudge_backoff":0}), [0, 60, 60, 60]),
            (json!({"tick.nudge_gap_max_minutes":30}), [0, 60, 60, 60]),
            (
                json!({"tick.nudge_gap_minutes":20,"tick.nudge_backoff":3,"tick.nudge_gap_max_minutes":100}),
                [0, 60, 100, 100],
            ),
        ] {
            assert_eq!(Clock::new("idle", settings).gaps(4)?, expected);
        }
        Ok(())
    }

    #[test]
    fn a_change_since_the_last_nudge_restores_the_first_gap() -> Result<()> {
        for (field, value) in [
            ("changed_at", json!(1360 * 60 + 1)),
            ("lanes", json!("one")),
        ] {
            let mut clock = Clock::new("idle", json!({}));
            assert_eq!(clock.gaps(3)?, [0, 120, 240]);
            assert_eq!(clock.minute, 1360);
            clock.request["input"]["activity"]["u-one"][field] = value;
            assert_eq!(clock.gaps(3)?, [60, 120, 240], "{field}");
        }
        Ok(())
    }

    #[test]
    fn a_nudge_that_was_not_sent_does_not_lengthen_the_gap() -> Result<()> {
        let mut clock = Clock::new("idle", json!({}));
        assert!(clock.due()?);
        assert_eq!(clock.gaps(2)?, [0, 120]);
        Ok(())
    }

    #[test]
    fn another_nudge_neither_restores_nor_lengthens_this_one() -> Result<()> {
        let mut clock = Clock::new("idle", json!({}));
        assert_eq!(clock.gaps(2)?, [0, 120]);
        clock.minute += 200;
        clock.other_sent();
        assert_eq!(clock.gaps(2)?, [60, 480]);
        Ok(())
    }

    #[test]
    fn refused_idle_then_accepted_stall_preserves_the_idle_gap() -> Result<()> {
        let mut idle = Clock::new("idle", json!({}));
        assert!(idle.due()?);
        let mut stall = Clock::new("stall", json!({}));
        stall.minute = idle.minute + 10;
        assert!(stall.due()?);
        stall.sent();
        idle.request["input"]["last_sent"] = stall.request["input"]["last_sent"].clone();
        idle.minute += 60;
        assert!(!idle.due()?);
        idle.minute += 10;
        assert!(idle.due()?);
        idle.sent();
        assert_eq!(idle.gap()?, 120);
        Ok(())
    }

    #[test]
    fn a_streak_belongs_to_the_unit_and_not_to_its_name() -> Result<()> {
        let mut clock = Clock::new("idle", json!({}));
        assert_eq!(clock.gaps(3)?, [0, 120, 240]);
        clock.request["input"]["units"][0]["unit_id"] = json!("u-two");
        clock.request["input"]["activity"]["u-two"] = json!({"changed_at":0,"lanes":"none"});
        clock.request["input"]["last_sent"] = json!({});
        assert_eq!(clock.gap()?, 0);
        Ok(())
    }
}
