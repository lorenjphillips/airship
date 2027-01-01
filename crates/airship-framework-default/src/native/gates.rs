use super::*;
use std::collections::BTreeSet;

pub const REHYDRATE_LIMIT: Duration = Duration::from_secs(900);
const DEFAULT_TIMEOUT_MINUTES: u64 = 60;
const SCRIPT: &str = ":/.airship/gate";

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

pub(super) fn timeout_minutes(spec: &Value) -> u64 {
    spec["settings"]["gate.timeout_minutes"]
        .as_u64()
        .unwrap_or(DEFAULT_TIMEOUT_MINUTES)
        .clamp(1, 24 * 60)
}

pub fn rehydrate_limit(spec: &Value) -> Duration {
    REHYDRATE_LIMIT.max(Duration::from_secs(timeout_minutes(spec) * 60))
}

pub fn gate_runner(argv: &[String]) -> bool {
    matches!(argv, [_, flag, mode] if flag == "--framework-builtin" && mode == "default.gate")
}

pub fn main_gate_runner(argv: &[String], spec: &Value, role: &Value) -> bool {
    let worktree = &spec["worktree"];
    gate_runner(argv)
        && role["cwd"]["base"] == "@default"
        && role["resolve"]["builtin"] == "default.roles"
        && spec["kind"] == "lane"
        && spec["role"] == "gate"
        && spec["flags"].is_object()
        && (!truth(&spec["ref"])
            || names_branch(
                string(&spec["ref"]).trim(),
                text(&spec["vars"], "default_branch", ""),
            ))
        && !truth(&spec["flags"]["prs"])
        && !rows(&spec["flags"]["set"])
            .iter()
            .filter_map(Value::as_str)
            .any(|pair| pair.starts_with("gate.command="))
        && worktree["detach"] == true
        && spec["base"]
            .as_str()
            .is_some_and(|base| !base.is_empty() && worktree["head"] == base)
}

fn checkout_relative(reference: &str) -> bool {
    ["HEAD", "@"].iter().any(|name| {
        reference
            .strip_prefix(name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['~', '^', '@', '{']))
    })
}

fn local_commit(host: &mut impl Host, spec: &Value, reference: &str) -> Result<Option<String>> {
    let revision = format!("{reference}^{{commit}}");
    let args = [
        "git",
        "rev-parse",
        "--verify",
        "--quiet",
        "--end-of-options",
        &revision,
    ];
    let output = execute(host, spec, &args, false)?;
    let commit = output.stdout.trim();
    Ok((output.code == 0 && !commit.is_empty()).then(|| commit.to_owned()))
}

fn fetch_origin(host: &mut impl Host, spec: &Value, target: &str) -> Result<()> {
    let args = [
        "fetch",
        "--no-tags",
        "--no-recurse-submodules",
        "--no-write-fetch-head",
        "--",
        "origin",
        target,
    ];
    git(host, spec, &args, true).map(|_| ())
}

fn origin_commit(host: &mut impl Host, spec: &Value, name: &str) -> Result<Option<String>> {
    let listing = git(host, spec, &["ls-remote", "--refs", "origin", name], true)?;
    let Some(commit) = listing.lines().find_map(|line| {
        let (commit, found) = line.split_once(char::is_whitespace)?;
        (found.trim() == name).then(|| commit.to_owned())
    }) else {
        return Ok(None);
    };
    if local_commit(host, spec, &commit)?.is_none() {
        fetch_origin(host, spec, name)?;
    }
    local_commit(host, spec, &commit)?
        .map(Some)
        .ok_or_else(|| format!("{name} moved while it was fetched; retry the gate"))
}

pub(super) fn default_ref(host: &mut impl Host, spec: &Value) -> Result<String> {
    let named = text(&spec["repo"], "default_branch", "");
    if !named.is_empty() {
        return Ok(format!("refs/heads/{named}"));
    }
    git(
        host,
        spec,
        &["ls-remote", "--symref", "--", "origin", "HEAD"],
        true,
    )?
    .lines()
    .find_map(|line| line.strip_prefix("ref: ")?.strip_suffix("\tHEAD"))
    .map(String::from)
    .ok_or_else(|| "origin does not name a default branch".into())
}

fn names_branch(reference: &str, branch: &str) -> bool {
    !branch.is_empty()
        && ["", "origin/", "refs/heads/"]
            .iter()
            .any(|prefix| reference.strip_prefix(prefix) == Some(branch))
}

pub(super) fn named_default(host: &mut impl Host, spec: &Value, reference: &str) -> Option<String> {
    if reference.is_empty() || digits(reference) {
        return None;
    }
    let tracked = ["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"];
    let head = git(host, spec, &tracked, true)
        .or_else(|_| default_ref(host, spec))
        .ok()?;
    let branch = head
        .strip_prefix("refs/remotes/origin/")
        .or_else(|| head.strip_prefix("refs/heads/"))?;
    names_branch(reference, branch).then(|| branch.to_owned())
}

pub(super) fn script_changed(host: &mut impl Host, spec: &Value) -> Result<bool> {
    let name = default_ref(host, spec)?;
    let tip =
        origin_commit(host, spec, &name)?.ok_or_else(|| format!("{name} is not on origin"))?;
    let range = format!("{tip}...{}", text(spec, "base", "HEAD"));
    let args = [
        "git",
        "diff",
        "--quiet",
        "--no-ext-diff",
        &range,
        "--",
        SCRIPT,
    ];
    let output = execute(host, spec, &args, false)?;
    match output.code {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(output.stderr.trim().to_owned()),
    }
}

pub(super) fn commit(
    host: &mut impl Host,
    spec: &Value,
    reference: &str,
    delegated: bool,
) -> Result<String> {
    if reference.is_empty()
        || reference.len() > 256
        || reference.starts_with('-')
        || reference.contains("..")
        || reference
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ':' | '*' | '?' | '['))
    {
        return Err("gate needs one branch, commit or PR number".into());
    }
    let unresolved = || {
        format!(
            "Cannot resolve {reference} to a commit; nothing was gated{}",
            if delegated {
                ". Another host accepts only a pushed branch, a full commit or a PR number"
            } else {
                ""
            }
        )
    };
    if let Some(number) = Some(reference.strip_prefix('#').unwrap_or(reference))
        .filter(|number| digits(number) && number.len() <= 10)
    {
        let pull = origin_commit(host, spec, &format!("refs/pull/{number}/head"))?;
        if pull.is_some() || reference.starts_with('#') || number.len() < 7 {
            return pull.ok_or_else(unresolved);
        }
    }
    if matches!(reference.len(), 40 | 64) && reference.bytes().all(|b| b.is_ascii_hexdigit()) {
        if local_commit(host, spec, reference)?.is_none() {
            fetch_origin(host, spec, reference).map_err(|_| unresolved())?;
        }
        return local_commit(host, spec, reference)?.ok_or_else(unresolved);
    }
    let local = if delegated || reference.starts_with("origin/") {
        None
    } else {
        local_commit(host, spec, reference)?
    };
    if let Some(commit) = &local
        && (checkout_relative(reference)
            || reference.starts_with("refs/") && !reference.starts_with("refs/heads/")
            || reference.len() >= 7 && commit.starts_with(&reference.to_ascii_lowercase()))
    {
        return Ok(commit.clone());
    }
    let branch = reference
        .strip_prefix("refs/heads/")
        .or_else(|| reference.strip_prefix("origin/"))
        .unwrap_or(reference);
    let remote = origin_commit(host, spec, &format!("refs/heads/{branch}"))?;
    match (local, remote) {
        (Some(local), Some(remote)) if local != remote => {
            for (older, newer) in [(&local, &remote), (&remote, &local)] {
                let args = ["git", "merge-base", "--is-ancestor", older, newer];
                if execute(host, spec, &args, false)?.code == 0 {
                    return Ok(newer.clone());
                }
            }
            Err(format!(
                "{reference} is {local} here and {remote} on origin; pass the commit to gate"
            ))
        }
        (local, remote) => remote.or(local).ok_or_else(unresolved),
    }
}

pub(super) fn uncovered(
    host: &mut impl Host,
    spec: &Value,
    prefix: &str,
    owners: BTreeSet<&str>,
    now: f64,
    cutoff: f64,
    include_cutoff: bool,
) -> Option<usize> {
    let since = time::since(now);
    let mut merged = BTreeSet::new();
    let mut available = false;
    for owner in owners {
        if owner.is_empty() {
            continue;
        }
        let Ok(prs) = forge::call(
            host,
            "pr-merge-times",
            spec,
            json!({"label":format!("{prefix}{owner}"),"since":since}),
        ) else {
            continue;
        };
        available = true;
        for pr in rows(&prs) {
            let at = time::timestamp(&pr["mergedAt"]);
            if (at > cutoff || include_cutoff && at == cutoff)
                && let Some(number) = pr["number"].as_u64()
            {
                merged.insert(number);
            }
        }
    }
    available.then_some(merged.len())
}

pub(super) fn bound(state: &mut Value) {
    const MAX_OWNERS: usize = 256;
    if let Some(owners) = state.as_object_mut()
        && owners.len() > MAX_OWNERS
    {
        let mut entries = std::mem::take(owners).into_iter().collect::<Vec<_>>();
        entries.sort_unstable_by_key(|(_, value)| {
            std::cmp::Reverse(
                value["main_gate_fetch_started"]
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

    struct Forge(Vec<(&'static str, u64, u64)>);

    impl Host for Forge {
        fn run(&mut self, argv: &[String], _: Option<&Path>) -> Result<Output> {
            assert_eq!(&argv[..5], ["gh", "pr", "list", "--state", "merged"]);
            assert!(
                argv.windows(2)
                    .any(|args| args == ["--json", "number,mergedAt"])
            );
            let label = argv
                .windows(2)
                .find(|args| args[0] == "--label")
                .ok_or("missing label")?;
            let merged = self
                .0
                .iter()
                .filter(|(owner, ..)| label[1] == *owner)
                .map(|(_, number, at)| json!({"number":number,"mergedAt":at}))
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
        for action in rows(&reply["result"]["actions"]) {
            if let Some(owner) = action["unit_id"].as_str()
                && action["seen"].is_object()
            {
                request["state"][owner] = action["seen"].clone();
            }
        }
        Ok(reply["result"]["actions"].take())
    }

    #[test]
    fn idle_nudges_wait_for_time_awake() -> Result<()> {
        let mut forge = Forge(vec![]);
        let mut request = json!({
            "hook":"tick.check","id":"idle","now":40000,"sleeps":[[2000,39000]],
            "input":{"units":[{"name":"planner","role":"orchestrator","unit_id":"u-one","activity":"idle","since":1000}]}
        });
        assert_eq!(tick(&mut request, &mut forge)?, json!([]));
        request["sleeps"] = json!([]);
        assert_eq!(tick(&mut request, &mut forge)?[0]["unit"], "planner");
        Ok(())
    }

    #[test]
    fn gate_due_counts_each_pr_once_across_id_and_legacy_name_labels() -> Result<()> {
        let mut forge = Forge(vec![
            ("team:u-one", 1, 9000),
            ("team:u-one", 2, 9001),
            ("team:planner", 2, 9001),
            ("team:planner", 3, 9001),
        ]);
        let mut request = json!({
            "hook":"tick.check","id":"gate-due","now":10000,
            "settings":{"labels.owner_prefix":"team:","gate.every_merges":4},
            "input":{"units":[{"name":"planner","role":"orchestrator","unit_id":"u-one","started":8000}]}
        });
        assert_eq!(tick(&mut request, &mut forge)?, json!([]));
        request["settings"]["gate.every_merges"] = json!(3);
        assert_eq!(tick(&mut request, &mut forge)?[0]["unit"], "planner");
        request["input"]["units"][0] =
            json!({"name":"planner","role":"orchestrator","started":8000});
        request["settings"]["gate.every_merges"] = json!(2);
        assert_eq!(tick(&mut request, &mut forge)?[0]["unit"], "planner");
        request["state"] = json!({});
        request["input"]["units"][0] = json!({"name":"lead","role":"orchestrator","unit_id":"u-one",
            "started":8000,"former_names":["planner"]});
        request["settings"]["gate.every_merges"] = json!(4);
        assert_eq!(tick(&mut request, &mut forge)?, json!([]));
        request["settings"]["gate.every_merges"] = json!(3);
        assert_eq!(tick(&mut request, &mut forge)?[0]["unit"], "lead");
        Ok(())
    }

    #[test]
    fn gate_due_remembers_success_during_throttle_and_counts_the_fetch_second() -> Result<()> {
        let mut forge = Forge(vec![("airship:u-one", 1, 9999)]);
        let mut request = json!({
            "hook":"tick.check","id":"gate-due","now":10100,
            "settings":{"gate.every_merges":2,"gate.every_hours":2},
            "input":{"units":[{"name":"planner","role":"orchestrator","unit_id":"u-one","started":1000,"common_identity":[1,2]}],
                "main_gates":{"u-one":10000},"last_sent":{"planner":10050}}
        });
        assert_eq!(tick(&mut request, &mut forge)?, json!([]));
        assert_eq!(
            request["state"]["u-one"],
            json!({"main_gate_fetch_started":10000,"main_gate_repository":[1,2]})
        );
        request["input"]["main_gates"] = json!({});
        request["now"] = json!(14000);
        assert_eq!(tick(&mut request, &mut forge)?, json!([]));
        let mut covered = request.clone();
        covered["now"] = json!(50000);
        assert_eq!(tick(&mut covered, &mut forge)?, json!([]));
        forge.0.push(("airship:u-one", 2, 10000));
        assert_eq!(tick(&mut request, &mut forge)?, json!([]));
        request["input"]["main_gates"] = json!({"u-one":8000});
        request["now"] = json!(17199);
        assert_eq!(tick(&mut request, &mut forge)?, json!([]));
        let mut by_time = request.clone();
        by_time["now"] = json!(17200);
        assert_eq!(tick(&mut by_time, &mut forge)?[0]["unit"], "planner");
        forge.0.push(("airship:planner", 3, 15000));
        assert_eq!(tick(&mut request, &mut forge)?[0]["unit"], "planner");
        assert_eq!(request["state"]["u-one"]["main_gate_fetch_started"], 10000);
        assert_eq!(tick(&mut request, &mut forge)?, json!([]));
        Ok(())
    }

    #[test]
    fn gate_due_ignores_unverified_lanes_and_same_name_predecessors() -> Result<()> {
        let mut forge = Forge(vec![("airship:planner", 1, 9000)]);
        let mut request = json!({
            "hook":"tick.check","id":"gate-due","now":11000,
            "settings":{"gate.every_merges":1},
            "state":{"u-old":{"sent":10999,"main_gate_fetch_started":10000,"main_gate_repository":[1,2]}},
            "input":{"units":[{"name":"planner","role":"orchestrator","unit_id":"u-new","started":1000,"common_identity":[1,2]}],
                "main_gates":{"u-other":10000},
                "all":{"hosts":[{"units":[
                    {"role":"lane","tags":{"role":"gate"},"parent":"u-new","started":10000,"result":{"status":"failed"}},
                    {"role":"lane","tags":{"role":"gate"},"parent":"u-new","started":10500}
                ]}]}}
        });
        assert_eq!(tick(&mut request, &mut forge)?[0]["unit"], "planner");
        assert_eq!(request["state"]["u-new"]["sent"], 11000);
        assert!(request["state"]["u-new"]["main_gate_fetch_started"].is_null());
        Ok(())
    }

    #[test]
    fn gate_due_bounds_owner_state_by_recency() -> Result<()> {
        let mut request = json!({"hook":"tick.check","id":"gate-due","now":10000,"state":{},"input":{"units":[]}});
        for index in 1..=500 {
            request["state"][format!("u-{index}")] = json!({"main_gate_fetch_started":index});
        }
        request["state"]["u-1"]["sent"] = json!(9999);
        tick(&mut request, &mut Forge(vec![]))?;
        let state = &request["state"];
        assert_eq!(state.as_object().map(|map| map.len()), Some(256));
        assert_eq!(state["u-500"]["main_gate_fetch_started"], 500);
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
        for (reference, default, counts) in [
            ("trunk", "trunk", true),
            ("origin/trunk", "trunk", true),
            ("refs/heads/trunk", "trunk", true),
            ("main", "trunk", false),
            ("refs/tags/trunk", "trunk", false),
            ("main", "", false),
            ("origin/", "", false),
        ] {
            spec["ref"] = json!(reference);
            spec["vars"] = json!({"default_branch":default});
            assert_eq!(main_gate_runner(&argv, &spec, &role), counts, "{reference}");
        }
        spec["ref"] = json!("trunk");
        spec["vars"] = json!({"default_branch":"trunk"});
        for prs in [json!("17"), json!([17])] {
            spec["flags"]["prs"] = prs;
            assert!(!main_gate_runner(&argv, &spec, &role));
        }
        spec["settings"] = json!({"gate.command":"make check"});
        for (set, counts) in [
            ("gate.command=true", false),
            ("gate.timeout_minutes=7", true),
        ] {
            spec["flags"] = json!({"set":[set]});
            assert_eq!(main_gate_runner(&argv, &spec, &role), counts, "{set}");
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
