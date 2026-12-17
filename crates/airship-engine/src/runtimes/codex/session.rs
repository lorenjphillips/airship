mod headers;
pub use headers::Headers;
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
pub(crate) fn filename_id(path: &Path) -> Option<String> {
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
    Some((parse_header(&id, &line)?, identity))
}
fn parse_header(id: &str, line: &[u8]) -> Option<Value> {
    if line.last() != Some(&b'\n') {
        return None;
    }
    let row: Value = serde_json::from_slice(line).ok()?;
    let payload = row.get("payload")?;
    if row["type"] != "session_meta" || payload["id"].as_str() != Some(id) {
        return None;
    }
    Some(payload.clone())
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

#[cfg(test)]
mod discovery_tests {
    use super::*;
    use crate::runtimes::{ReadAdapter, ReadInput};
    use std::io::Write;

    type Result = std::result::Result<(), Box<dyn std::error::Error>>;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> std::io::Result<Self> {
            let token = crate::operations::random_hex(8).map_err(std::io::Error::other)?;
            let root = std::env::temp_dir().join(format!("airship-codex-discovery-{token}"));
            std::fs::create_dir(&root)?;
            Ok(Self(root.canonicalize()?))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn relocated_rollout_requires_exact_session_and_current_process_cwd() -> Result {
        use crate::host::process::ProcessInspector;
        let cwd = std::env::current_dir()?;
        let process = crate::host::process::NativeProcessInspector
            .inspect(std::process::id())?
            .identity;
        let metadata = serde_json::json!({"id":"87654321-4321-4321-8321-123456789abc","cwd":"/unavailable-source-workspace"});
        assert!(super::rollout_cwd_matches(
            &metadata,
            &cwd,
            Some("87654321-4321-4321-8321-123456789abc"),
            &process
        ));
        assert!(!super::rollout_cwd_matches(&metadata, &cwd, None, &process));
        assert!(!super::rollout_cwd_matches(
            &metadata,
            &cwd,
            Some("87654321-4321-4321-8321-000000000000"),
            &process
        ));
        let mut stale = process;
        stale.boot_id = "stale-fixture".into();
        assert!(!super::rollout_cwd_matches(
            &metadata,
            &cwd,
            Some("87654321-4321-4321-8321-123456789abc"),
            &stale
        ));
        Ok(())
    }

    #[test]
    fn runtime_codex_discovery_fresh_idle_without_sessions_directory() -> Result {
        use crate::host::process::ProcessInspector;
        let root = Fixture::new()?;
        let fixture: Value = serde_json::from_str(include_str!("fixtures/discovery.json"))?;
        let mut reader = ReadAdapter::Codex.reader(None);
        let processes = [crate::host::process::NativeProcessInspector
            .inspect(std::process::id())?
            .identity];
        let mut input = ReadInput {
            config: &root.0,
            cwd: &root.0,
            launch: "fixture-launch",
            pane: "%1",
            pane_pid: 900001,
            processes: &processes,
            opened: &[],
            expected_session: None,
            frame: fixture["frame"].as_str().ok_or("frame")?,
            running: true,
            recent: true,
            now: 946684800,
            state: &serde_json::json!({}),
        };
        let turn = reader.poll(&input);
        assert_eq!(turn.observation.activity, "idle");
        assert_eq!(turn.observation.reason, "Ready for first message");
        assert!(turn.observation.session_id.is_none());
        assert!(turn.observation.transcript.is_none());
        assert!(!turn.complete);
        assert!(turn.first_input_ready);
        assert!(turn.observation.turn_active.is_none());
        assert!(!turn.continuation);
        assert!(
            super::super::screen::ready_reason(&turn.observation, true, input.state, true)
                .is_empty()
        );
        input.expected_session = Some("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
        assert!(!reader.poll(&input).first_input_ready);
        input.expected_session = None;
        input.running = false;
        assert!(!reader.poll(&input).first_input_ready);
        input.running = true;
        input.processes = &[];
        assert!(!reader.poll(&input).first_input_ready);
        input.processes = &processes;
        for frame in [
            "",
            "Starting runtime",
            "• Working (esc to interrupt)\n› prompt",
            "• Previous response\n› prompt",
        ] {
            input.frame = frame;
            assert!(!reader.poll(&input).first_input_ready, "{frame}");
        }
        Ok(())
    }

    #[test]
    fn runtime_codex_discovery_retries_late_rollout_across_date_rollover() -> Result {
        let root = Fixture::new()?;
        let fixture: Value = serde_json::from_str(include_str!("fixtures/discovery.json"))?;
        std::fs::create_dir_all(
            root.0.join(
                fixture["previous_directory"]
                    .as_str()
                    .ok_or("previous directory")?,
            ),
        )?;
        let runtime = crate::host::process::ProcessIdentity {
            pid: 900002,
            uid: 501,
            boot_id: "fixture-boot".into(),
            start: crate::host::process::NativeStartIdentity::LinuxTicks(123),
        };
        let processes = [runtime.clone()];
        let mut reader = ReadAdapter::Codex.reader(None);
        let mut input = ReadInput {
            config: &root.0,
            cwd: &root.0,
            launch: "fixture-launch",
            pane: "%1",
            pane_pid: 900001,
            processes: &processes,
            opened: &[],
            expected_session: None,
            frame: fixture["frame"].as_str().ok_or("frame")?,
            running: true,
            recent: false,
            now: 946684800,
            state: &serde_json::json!({}),
        };
        assert_eq!(reader.poll(&input).observation.activity, "idle");
        let path = root.0.join(fixture["rollout"].as_str().ok_or("rollout")?);
        std::fs::create_dir_all(path.parent().ok_or("rollout parent")?)?;
        let mut rows = fixture["records"].as_array().ok_or("records")?.clone();
        rows[0]["payload"]["cwd"] = serde_json::json!(root.0);
        let mut file = std::fs::File::create(&path)?;
        let metadata = serde_json::to_vec(&rows[0])?;
        file.write_all(&metadata)?;
        let identity = FileIdentity::at(&path)?;
        let opened = [crate::runtimes::OpenFile {
            process: runtime,
            path: path.clone(),
            device: identity.device,
            inode: identity.inode,
        }];
        input.opened = &opened;
        let turn = reader.poll(&input);
        assert_eq!(turn.observation.activity, "idle");
        assert!(turn.observation.session_id.is_none());
        assert!(!turn.complete);
        writeln!(file)?;
        for row in &rows[1..] {
            writeln!(file, "{row}")?;
        }
        let turn = reader.poll(&input);
        assert!(turn.complete);
        assert_eq!(turn.observation.activity, "idle");
        assert_eq!(
            turn.observation.session_id.as_deref(),
            fixture["session_id"].as_str()
        );
        assert_eq!(turn.observation.transcript.as_deref(), path.to_str());
        input.expected_session = fixture["session_id"].as_str();
        let turn = reader.poll(&input);
        assert!(turn.complete);
        assert_eq!(turn.observation.activity, "idle");
        let processes = [
            processes[0].clone(),
            crate::host::process::ProcessIdentity {
                pid: 900003,
                ..processes[0].clone()
            },
        ];
        let shared = [
            opened[0].clone(),
            crate::runtimes::OpenFile {
                process: processes[1].clone(),
                ..opened[0].clone()
            },
        ];
        input.processes = &processes;
        input.opened = &shared;
        let turn = reader.poll(&input);
        assert!(turn.complete, "one rollout held by two verified processes");
        assert_eq!(turn.observation.activity, "idle");
        input.expected_session = Some("11111111-2222-3333-4444-555555555555");
        let turn = reader.poll(&input);
        assert!(!turn.complete);
        assert!(turn.observation.session_id.is_none());
        assert_eq!(turn.observation.activity, "unknown");
        input.expected_session = fixture["session_id"].as_str();
        let rejected = [
            crate::runtimes::OpenFile {
                process: crate::host::process::ProcessIdentity {
                    pid: 900004,
                    ..shared[0].process.clone()
                },
                ..shared[0].clone()
            },
            crate::runtimes::OpenFile {
                inode: shared[0].inode.wrapping_add(1),
                ..shared[0].clone()
            },
        ];
        for opened in &rejected {
            input.opened = std::slice::from_ref(opened);
            let turn = reader.poll(&input);
            assert!(!turn.complete);
            assert!(turn.observation.session_id.is_none());
            assert!(turn.observation.transcript.is_none());
        }
        Ok(())
    }

    #[test]
    fn fresh_codex_binds_after_image_spans_read_budgets() -> Result {
        use crate::delivery::transcript::Window;
        use crate::runtimes::codex::transcript::READ_LIMIT;
        use serde_json::json;
        let root = Fixture::new()?;
        let session = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let directory = root.0.join("sessions");
        std::fs::create_dir(&directory)?;
        let path = directory.join(format!("rollout-{session}.jsonl"));
        let header =
            json!({"type":"session_meta","payload":{"id":session,"cwd":root.0,"source":"cli"}});
        let message = json!({"type":"response_item","payload":{"type":"message","role":"user","content":[
            {"type":"input_text","text":"inspect this"},
            {"type":"input_image","image_url":format!("data:image/png;base64,{}", "A".repeat(READ_LIMIT))}
        ]}});
        std::fs::write(&path, format!("{header}\n{message}\n"))?;
        let identity = FileIdentity::at(&path)?;
        let process = crate::host::process::ProcessIdentity {
            pid: 900002,
            uid: 501,
            boot_id: "fixture-boot".into(),
            start: crate::host::process::NativeStartIdentity::LinuxTicks(123),
        };
        let input = ReadInput {
            config: &root.0,
            cwd: &root.0,
            launch: "fixture-launch",
            pane: "%1",
            pane_pid: 900001,
            processes: std::slice::from_ref(&process),
            opened: &[crate::runtimes::OpenFile {
                process: process.clone(),
                path: path.clone(),
                device: identity.device,
                inode: identity.inode,
            }],
            expected_session: None,
            frame: "❯ ",
            running: true,
            recent: false,
            now: 946684800,
            state: &json!({}),
        };
        let page = ReadAdapter::Codex.read_transcript(&path, session, Window::Tail(10))?;
        let user_image = |e: &Value| {
            e["kind"] == "user"
                && e["text"].as_str().map(str::trim_end) == Some("inspect this")
                && e["attachments"][0]["kind"] == "image"
        };
        assert!(page.events.iter().any(user_image));
        let mut reader = ReadAdapter::Codex.reader(None);
        let mut turn = reader.poll(&input);
        assert!(turn.continuation && !turn.complete);
        for _ in 0..100 {
            assert!(!turn.first_input_ready);
            turn = reader.poll(&input);
            if turn.complete {
                break;
            }
        }
        assert!(turn.complete, "{:?}", turn.diagnostic);
        assert_eq!(turn.observation.session_id.as_deref(), Some(session));
        assert_eq!(turn.observation.transcript.as_deref(), path.to_str());
        assert!(turn.events.iter().any(|event| user_image(&json!(event))));
        Ok(())
    }

    #[test]
    fn runtime_codex_discovery_rejects_ambiguity_across_processes() -> Result {
        let root = Fixture::new()?;
        let directory = root.0.join("sessions/2000/01/01");
        std::fs::create_dir_all(&directory)?;
        let processes = [900001, 900002].map(|pid| crate::host::process::ProcessIdentity {
            pid,
            uid: 501,
            boot_id: "fixture-boot".into(),
            start: crate::host::process::NativeStartIdentity::LinuxTicks(123),
        });
        let mut opened = Vec::new();
        for sid in [
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "11111111-2222-3333-4444-555555555555",
        ] {
            let path = directory.join(format!("rollout-2000-01-01T00-00-00-{sid}.jsonl"));
            std::fs::write(
                &path,
                format!(
                    "{}\n",
                    serde_json::json!({
                        "type":"session_meta", "payload":{"id":sid,"cwd":root.0,"source":"cli"}
                    })
                ),
            )?;
            let identity = FileIdentity::at(&path)?;
            opened.push(crate::runtimes::OpenFile {
                process: processes[0].clone(),
                path,
                device: identity.device,
                inode: identity.inode,
            });
        }
        opened.push(crate::runtimes::OpenFile {
            process: processes[1].clone(),
            ..opened[0].clone()
        });
        let turn = ReadAdapter::Codex.reader(None).poll(&ReadInput {
            config: &root.0,
            cwd: &root.0,
            launch: "fixture-launch",
            pane: "%1",
            pane_pid: processes[0].pid,
            processes: &processes,
            opened: &opened,
            expected_session: None,
            frame: "❯ ",
            running: true,
            recent: false,
            now: 946684800,
            state: &serde_json::json!({}),
        });
        assert!(
            !turn.complete,
            "two distinct rollouts cannot bind a session"
        );
        assert!(turn.observation.session_id.is_none());
        assert!(turn.observation.transcript.is_none());
        Ok(())
    }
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
    if !valid_binding(binding) {
        return missing_session();
    }
    if candidates.len() > 1024 {
        return Discovery::Unknown("rollout candidate limit: reconciliation required".into());
    }
    select_candidates(
        root,
        &binding.cwd,
        None,
        candidates
            .iter()
            .filter(|candidate| &candidate.binding == binding)
            .cloned(),
        budget,
        &mut Headers::default(),
    )
}

fn valid_binding(binding: &Binding) -> bool {
    !binding.launch_id.is_empty()
        && !binding.pane_id.is_empty()
        && binding.pane_pid != 0
        && binding.runtime.pid != 0
        && !binding.runtime.boot_id.is_empty()
}

fn missing_session() -> Discovery {
    Discovery::Unknown("codex session not determinable: send it a first prompt".into())
}

pub(crate) fn select_for_pane(
    input: &crate::runtimes::ReadInput<'_>,
    budget: &mut crate::runtimes::ReadBudget,
    headers: &mut Headers,
) -> Discovery {
    if input.opened.len() > 1024 {
        return Discovery::Unknown("rollout candidate limit: reconciliation required".into());
    }
    let mut candidates = Vec::new();
    for opened in input.opened {
        if !budget.available() {
            return Discovery::Unknown("rollout discovery budget: reconciliation required".into());
        }
        if !input.processes.contains(&opened.process)
            || !FileIdentity::at(&opened.path).is_ok_and(|identity| {
                identity.device == opened.device && identity.inode == opened.inode
            })
        {
            continue;
        }
        let binding = Binding {
            launch_id: input.launch.into(),
            pane_id: input.pane.into(),
            pane_pid: input.pane_pid,
            runtime: opened.process.clone(),
            cwd: input.cwd.into(),
        };
        if valid_binding(&binding) {
            candidates.push(OpenRollout {
                binding,
                path: opened.path.clone(),
            });
        }
    }
    candidates.sort_by(|a, b| a.path.cmp(&b.path));
    headers.retain(&candidates);
    select_candidates(
        input.config,
        input.cwd,
        input.expected_session,
        candidates.into_iter(),
        budget,
        headers,
    )
}

pub(crate) fn rollout_cwd_matches(
    metadata: &Value,
    cwd: &Path,
    expected: Option<&str>,
    process: &crate::host::process::ProcessIdentity,
) -> bool {
    let Ok(cwd) = cwd.canonicalize() else {
        return false;
    };
    if metadata["cwd"]
        .as_str()
        .and_then(|path| Path::new(path).canonicalize().ok())
        .as_ref()
        == Some(&cwd)
    {
        return true;
    }
    expected.is_some_and(|session| metadata["id"].as_str() == Some(session))
        && crate::observations::process::launch_details(process)
            .ok()
            .and_then(|(_, current)| current.canonicalize().ok())
            .as_ref()
            == Some(&cwd)
}

fn select_candidates(
    root: &Path,
    cwd: &Path,
    expected: Option<&str>,
    candidates: impl Iterator<Item = OpenRollout>,
    budget: &mut crate::runtimes::ReadBudget,
    headers: &mut Headers,
) -> Discovery {
    let Ok(root) = root.join("sessions").canonicalize() else {
        return missing_session();
    };
    let Ok(cwd) = cwd.canonicalize() else {
        return missing_session();
    };
    let mut seen = BTreeSet::new();
    let mut matches = Vec::new();

    for candidate in candidates {
        if !budget.available() {
            return Discovery::Unknown("rollout discovery budget: reconciliation required".into());
        }
        let Ok(path) = candidate.path.canonicalize() else {
            continue;
        };
        if !path.starts_with(&root) || !seen.insert(path.clone()) {
            continue;
        }
        let meta = headers.read(&path, budget);
        if !budget.available() {
            return Discovery::Unknown("rollout discovery budget: reconciliation required".into());
        }
        let Some((meta, file)) = meta else {
            if !headers.done.contains_key(&path) && filename_id(&path).is_some() {
                return Discovery::Unknown("rollout metadata unavailable".into());
            }
            continue;
        };
        let compressed = path.extension().is_some_and(|s| s == "zst");
        if !compressed && !rollout_cwd_matches(&meta, &cwd, expected, &candidate.binding.runtime) {
            continue;
        }
        if let Some(id) = meta["id"].as_str() {
            matches.push(Selection {
                binding: candidate.binding,
                session_id: id.into(),
                path,
                compressed,
                file,
            });
        }
    }
    if matches.len() == 1 {
        Discovery::Selected(matches.remove(0))
    } else if matches.is_empty() {
        missing_session()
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

impl super::transcript::Reader {
    pub(crate) fn unbound_observation(
        &self,
        observation: &mut crate::runtimes::Observation,
        input: &crate::runtimes::ReadInput<'_>,
        selected: Option<&Selection>,
        batch: Option<&super::transcript::Batch>,
        discovering: bool,
        mismatch: bool,
    ) {
        if observation.blocked.is_some() {
            return;
        }
        observation.activity = "unknown".into();
        if let Some(selection) = selected
            && batch
                .is_some_and(|batch| batch.pending || self.buffered_bytes() > 0 && !batch.reconcile)
            && self.parser.state.session_id.as_deref() == input.expected_session
            && !self.parser.reconcile
            && !self.parser.usage.reconcile
            && FileIdentity::at(&selection.path).as_ref().ok() == Some(&selection.file)
        {
            observation.session_id = Some(selection.session_id.clone());
            observation.transcript = Some(selection.path.display().to_string());
        }
        if discovering || observation.session_id.is_some() {
            if super::screen::busy(input.frame) {
                observation.activity = "working".into();
                observation.turn_active = Some(true);
                observation.reason.clear();
            } else {
                observation.reason = "Verifying native conversation".into();
            }
        } else if mismatch {
            observation.reason = "Native conversation changed; the known session is retained. Restart returns to it; Close preserves queued work".into();
        } else {
            observation.reason = "Native conversation source unavailable; the runtime may have changed conversations. Restart resumes the known session; Close preserves queued work".into();
        }
    }
}
