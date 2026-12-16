use super::*;

pub fn gate_check(check: &Value) -> bool {
    check["id"] == "gate-due" && check["exec"]["builtin"] == "default.ticks"
}

pub fn gate_since(now: u64, settings: &std::collections::BTreeMap<String, Value>) -> u64 {
    let hours = settings
        .get("gate.every_hours")
        .and_then(Value::as_f64)
        .unwrap_or(2.0);
    now.saturating_sub((hours.max(24.0) * 3600.0).ceil() as u64)
}

pub fn main_gate_runner(argv: &[String], spec: &Value, role: &Value) -> bool {
    let worktree = &spec["worktree"];
    matches!(argv, [_, flag, mode] if flag == "--framework-builtin" && mode == "default.gate")
        && role["cwd"]["base"] == "@default"
        && role["resolve"]["builtin"] == "default.roles"
        && spec["kind"] == "lane"
        && spec["role"] == "gate"
        && spec["flags"].is_object()
        && !truth(&spec["ref"])
        && !truth(&spec["flags"]["prs"])
        && worktree["detach"] == true
        && spec["base"]
            .as_str()
            .is_some_and(|base| !base.is_empty() && worktree["head"] == base)
}

pub(super) fn bound(state: &mut Value) {
    const MAX_OWNERS: usize = 256;
    if let Some(owners) = state.as_object_mut()
        && owners.len() > MAX_OWNERS
    {
        let mut entries = std::mem::take(owners).into_iter().collect::<Vec<_>>();
        entries.sort_unstable_by_key(|(_, value)| {
            std::cmp::Reverse(
                value["main_gate_started"]
                    .as_u64()
                    .max(value["sent"].as_u64()),
            )
        });
        owners.extend(entries.into_iter().take(MAX_OWNERS));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Forge(Vec<u64>);

    impl Host for Forge {
        fn run(&mut self, argv: &[String], _: Option<&Path>) -> Result<Output> {
            assert_eq!(&argv[..5], ["gh", "pr", "list", "--state", "merged"]);
            assert!(
                argv.windows(2)
                    .any(|args| args == ["--label", "airship:planner"])
            );
            let merged = self
                .0
                .iter()
                .map(|at| json!({"mergedAt":at}))
                .collect::<Vec<_>>();
            Ok(Output {
                code: 0,
                stdout: json!(merged).to_string(),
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

    fn tick(request: &mut Value, forge: &mut Forge) -> Result<Value> {
        let mut reply = hook("default.ticks", request, forge)?;
        assert_eq!(reply["ok"], true, "{reply}");
        request["state"] = reply["state"].take();
        Ok(reply["result"]["actions"].take())
    }

    #[test]
    fn gate_due_remembers_success_during_throttle_and_counts_only_later_merges() -> Result<()> {
        let mut forge = Forge(vec![9000, 10000]);
        let mut request = json!({
            "hook":"tick.check","id":"gate-due","now":10100,
            "settings":{"gate.every_merges":2,"gate.every_hours":2},
            "input":{"units":[{"name":"planner","role":"orchestrator","unit_id":"u-one","started":1000}],
                "main_gates":{"u-one":10000},"last_sent":{"planner":10050}}
        });
        assert_eq!(tick(&mut request, &mut forge)?, json!([]));
        assert_eq!(
            request["state"]["u-one"],
            json!({"main_gate_started":10000})
        );
        request["input"]["main_gates"] = json!({});
        request["now"] = json!(14000);
        assert_eq!(tick(&mut request, &mut forge)?, json!([]));
        forge.0.push(10001);
        assert_eq!(tick(&mut request, &mut forge)?, json!([]));
        request["input"]["main_gates"] = json!({"u-one":8000});
        request["now"] = json!(17199);
        assert_eq!(tick(&mut request, &mut forge)?, json!([]));
        let mut by_time = request.clone();
        by_time["now"] = json!(17200);
        assert_eq!(tick(&mut by_time, &mut forge)?[0]["unit"], "planner");
        forge.0.push(15000);
        assert_eq!(tick(&mut request, &mut forge)?[0]["unit"], "planner");
        assert_eq!(request["state"]["u-one"]["main_gate_started"], 10000);
        assert_eq!(tick(&mut request, &mut forge)?, json!([]));
        Ok(())
    }

    #[test]
    fn gate_due_ignores_unverified_lanes_and_same_name_predecessors() -> Result<()> {
        let mut forge = Forge(vec![9000]);
        let mut request = json!({
            "hook":"tick.check","id":"gate-due","now":11000,
            "settings":{"gate.every_merges":1},
            "state":{"u-old":{"sent":10999,"main_gate_started":10000}},
            "input":{"units":[{"name":"planner","role":"orchestrator","unit_id":"u-new","started":1000}],
                "main_gates":{"u-other":10000},
                "all":{"hosts":[{"units":[
                    {"role":"lane","tags":{"role":"gate"},"parent":"u-new","started":10000,"result":{"status":"failed"}},
                    {"role":"lane","tags":{"role":"gate"},"parent":"u-new","started":10500}
                ]}]}}
        });
        assert_eq!(tick(&mut request, &mut forge)?[0]["unit"], "planner");
        assert_eq!(request["state"]["u-new"], json!({"sent":11000}));
        Ok(())
    }

    #[test]
    fn gate_due_bounds_owner_state_by_recency() -> Result<()> {
        let mut request = json!({"hook":"tick.check","id":"gate-due","now":10000,"state":{},"input":{"units":[]}});
        for index in 1..=500 {
            request["state"][format!("u-{index}")] = json!({"main_gate_started":index});
        }
        request["state"]["u-1"]["sent"] = json!(9999);
        tick(&mut request, &mut Forge(vec![]))?;
        let state = &request["state"];
        assert_eq!(state.as_object().map(|map| map.len()), Some(256));
        assert_eq!(state["u-500"]["main_gate_started"], 500);
        assert_eq!(state["u-1"]["sent"], 9999);
        assert!(state.get("u-2").is_none());
        Ok(())
    }

    #[test]
    fn gate_due_requires_the_builtin_and_main_worktree_metadata() {
        let argv = ["airship", "--framework-builtin", "default.gate"].map(String::from);
        let mut role = json!({"cwd":{"base":"@default"},"resolve":{"builtin":"default.roles"}});
        let mut spec = json!({"kind":"lane","role":"gate","ref":"","flags":{"prs":[]},
            "base":"main-tip","worktree":{"detach":true,"head":"main-tip"}});
        assert!(main_gate_runner(&argv, &spec, &role));
        assert!(!main_gate_runner(&["custom".into()], &spec, &role));
        for prs in [json!("17"), json!([17])] {
            spec["flags"]["prs"] = prs;
            assert!(!main_gate_runner(&argv, &spec, &role));
        }
        spec["flags"] = json!({});
        spec["worktree"]["head"] = json!("topic");
        assert!(!main_gate_runner(&argv, &spec, &role));
        spec["base"] = json!("topic");
        role["cwd"]["base"] = json!("release");
        assert!(!main_gate_runner(&argv, &spec, &role));
        assert!(!gate_check(
            &json!({"id":"gate-due","exec":{"path":"custom"}})
        ));
        assert!(gate_check(
            &json!({"id":"gate-due","exec":{"builtin":"default.ticks"}})
        ));
    }
}
