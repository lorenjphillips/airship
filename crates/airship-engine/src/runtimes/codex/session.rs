use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub fn valid_id(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}
fn filename_id(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    if !name.starts_with("rollout-") {
        return None;
    }
    let stem = name
        .strip_suffix(".jsonl.zst")
        .or_else(|| name.strip_suffix(".jsonl"))?;
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    valid_id(id).then(|| id.to_owned())
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
}
impl FileIdentity {
    pub fn at(path: &Path) -> std::io::Result<Self> {
        let m = path.metadata()?;
        Ok(Self {
            device: m.dev(),
            inode: m.ino(),
        })
    }
}
pub fn metadata(path: &Path) -> Option<Value> {
    let mut budget = 1048576;
    read_metadata(path, &mut budget).map(|(meta, _)| meta)
}
pub(super) fn read_metadata(path: &Path, budget: &mut usize) -> Option<(Value, FileIdentity)> {
    let id = filename_id(path)?;
    let file = File::open(path).ok()?;
    let stat = file.metadata().ok()?;
    if !stat.is_file() {
        return None;
    }
    let identity = FileIdentity {
        device: stat.dev(),
        inode: stat.ino(),
    };
    if path.extension().is_some_and(|s| s == "zst") {
        return Some((serde_json::json!({"id":id}), identity));
    }
    let mut line = Vec::new();
    let mut stream = BufReader::with_capacity(8192, file.take(*budget as u64));
    let n = stream.read_until(b'\n', &mut line).ok()?;
    *budget = budget.saturating_sub(n + stream.buffer().len());
    if line.last() != Some(&b'\n') {
        return None;
    }
    let row: Value = serde_json::from_slice(&line).ok()?;
    let payload = row.get("payload")?;
    if row["type"] != "session_meta" || payload["id"].as_str() != Some(id.as_str()) {
        return None;
    }
    Some((payload.clone(), identity))
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub launch_id: String,
    pub pane_id: String,
    pub pane_pid: u32,
    pub runtime: crate::host::process::ProcessIdentity,
    pub cwd: PathBuf,
}
#[derive(Clone, Debug)]
pub struct OpenRollout {
    pub binding: Binding,
    pub path: PathBuf,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub binding: Binding,
    pub session_id: String,
    pub path: PathBuf,
    pub compressed: bool,
    pub file: FileIdentity,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Discovery {
    Selected(Selection),
    Unknown(String),
}
pub fn select(root: &Path, binding: &Binding, candidates: &[OpenRollout]) -> Discovery {
    select_with_budget(
        root,
        binding,
        candidates,
        &mut crate::runtimes::ReadBudget::default(),
    )
}
pub fn select_with_budget(
    root: &Path,
    binding: &Binding,
    candidates: &[OpenRollout],
    budget: &mut crate::runtimes::ReadBudget,
) -> Discovery {
    let unknown =
        || Discovery::Unknown("codex session not determinable: send it a first prompt".into());
    if binding.launch_id.is_empty()
        || binding.pane_id.is_empty()
        || binding.pane_pid == 0
        || binding.runtime.pid == 0
        || binding.runtime.boot_id.is_empty()
    {
        return unknown();
    }
    let Ok(root) = root.join("sessions").canonicalize() else {
        return unknown();
    };
    let Ok(cwd) = binding.cwd.canonicalize() else {
        return unknown();
    };
    let mut seen = BTreeSet::new();
    let mut matches = Vec::new();

    for candidate in candidates.iter().take(1024) {
        if !budget.available() {
            return Discovery::Unknown("rollout discovery budget: reconciliation required".into());
        }
        if &candidate.binding != binding {
            continue;
        }
        let Ok(path) = candidate.path.canonicalize() else {
            continue;
        };
        if !path.starts_with(&root) || !seen.insert(path.clone()) {
            continue;
        }
        let mut remaining = budget.remaining();
        let meta = read_metadata(&path, &mut remaining);
        budget.consume(budget.remaining().saturating_sub(remaining));
        let Some((meta, file)) = meta else {
            continue;
        };
        let source = meta
            .get("thread_source")
            .or_else(|| meta.get("source"))
            .unwrap_or(&Value::Null);
        if source == "subagent"
            || source.get("subagent").is_some()
            || source.get("sub_agent").is_some()
        {
            continue;
        }
        let compressed = path.extension().is_some_and(|s| s == "zst");
        if !compressed
            && !meta["cwd"]
                .as_str()
                .and_then(|s| Path::new(s).canonicalize().ok())
                .is_some_and(|p| p == cwd)
        {
            continue;
        }
        if let Some(id) = meta["id"].as_str() {
            matches.push(Selection {
                binding: binding.clone(),
                session_id: id.into(),
                path,
                compressed,
                file,
            });
        }
    }
    if candidates.len() > 1024 {
        return Discovery::Unknown("rollout candidate limit: reconciliation required".into());
    }
    if matches.len() == 1 {
        Discovery::Selected(matches.remove(0))
    } else if matches.is_empty() {
        unknown()
    } else {
        Discovery::Unknown(format!("ambiguous: {} rollouts", matches.len()))
    }
}

pub fn observed_window(state: &super::RolloutState, sid: &str, model: Option<&str>) -> Option<u64> {
    if sid.is_empty()
        || state.session_id.as_deref() != Some(sid)
        || model
            .zip(state.model.as_deref())
            .is_some_and(|(a, b)| a != b)
    {
        None
    } else {
        state.window.filter(|window| *window > 0)
    }
}

pub fn observed_window_for_landing(
    state: &super::RolloutState,
    sid: &str,
    model: Option<&str>,
    provider: Option<&str>,
) -> Option<u64> {
    let actual = state.provider.as_deref()?;
    let provider_matches = match provider {
        Some(id) => actual == format!("airship_{}", id.replace('-', "_")),
        None => !actual.starts_with("airship_"),
    };
    if !provider_matches || model.is_some_and(|model| state.model.as_deref() != Some(model)) {
        return None;
    }
    observed_window(state, sid, model)
}

#[cfg(test)]
mod window_tests {
    use super::*;

    #[test]
    fn landing_window_requires_model_and_provider_identity() {
        let mut state = super::super::RolloutState {
            session_id: Some("session-a".into()),
            model: Some("synthetic-model".into()),
            provider: Some("airship_endpoint_a".into()),
            window: Some(200000),
            ..Default::default()
        };
        assert_eq!(
            observed_window_for_landing(
                &state,
                "session-a",
                Some("synthetic-model"),
                Some("endpoint-a")
            ),
            Some(200000)
        );
        assert_eq!(
            observed_window_for_landing(
                &state,
                "session-a",
                Some("other-model"),
                Some("endpoint-a")
            ),
            None
        );
        assert_eq!(
            observed_window_for_landing(
                &state,
                "session-a",
                Some("synthetic-model"),
                Some("endpoint-b")
            ),
            None
        );
        assert_eq!(
            observed_window_for_landing(&state, "session-a", Some("synthetic-model"), None),
            None
        );
        state.provider = Some("native".into());
        assert_eq!(
            observed_window_for_landing(&state, "session-a", Some("synthetic-model"), None),
            Some(200000)
        );
        state.provider = None;
        assert_eq!(
            observed_window_for_landing(&state, "session-a", Some("synthetic-model"), None),
            None
        );
    }
}

pub struct BoundRollout {
    binding: Binding,
    path: PathBuf,
    state: super::RolloutState,
}
impl BoundRollout {
    pub fn new(
        selection: &Selection,
        current: &Binding,
        reader: &super::transcript::Reader,
    ) -> Option<Self> {
        let state = &reader.parser.state;
        if !reader.matches(selection)
            || &selection.binding != current
            || state.session_id.as_deref() != Some(selection.session_id.as_str())
        {
            return None;
        }
        Some(Self {
            binding: current.clone(),
            path: selection.path.clone(),
            state: state.clone(),
        })
    }
    pub fn for_pane(&self, current: &Binding) -> Option<(&super::RolloutState, &Path)> {
        (current == &self.binding).then_some((&self.state, self.path.as_path()))
    }
}
