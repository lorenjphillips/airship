use super::*;
use crate::host::{
    process::{NativeProcessInspector, ProcessInspector},
    tmux::{Adoption, ForeignServer},
};
use serde_json::json;
use std::path::PathBuf;

pub struct Discovered {
    pub adoption: Adoption,
    pub runtime: String,
    pub session: String,
    pub cwd: PathBuf,
    pub observed: Value,
    pub transcript: String,
    pub evidence: String,
    pub frame: String,
}

impl ReadAdapter {
    pub fn discover_adoption(
        self,
        server: &ForeignServer,
        pane: &str,
        environment: &BTreeMap<String, String>,
    ) -> Result<Option<Discovered>, AdapterError> {
        let inspect = || -> std::io::Result<Option<Discovered>> {
            let row = server
                .panes()
                .map_err(std::io::Error::other)?
                .into_iter()
                .find(|row| row.id == pane && !row.dead)
                .ok_or_else(|| std::io::Error::other("pane unavailable"))?;
            if !row.unit.is_empty() || !row.launch.is_empty() {
                return Ok(None);
            }
            let pane_root = NativeProcessInspector.inspect(row.pid)?.identity;
            let tree = crate::observations::process::descendants(&pane_root)?;
            let mut matches = Vec::new();
            for process in tree {
                let executable = NativeProcessInspector.inspect(process.pid)?.executable;
                let runtime = match self {
                    Self::Claude => "claude",
                    Self::Codex => "codex",
                };
                if executable.file_stem().and_then(|value| value.to_str()) != Some(runtime) {
                    continue;
                }
                let (argv, cwd) = crate::observations::process::launch_details(&process)?;
                let config = self.config_home(environment);
                let found = match self {
                    Self::Claude => claude::session::pid_session(&config, process.pid, pane)
                        .and_then(|record| {
                            let recorded = PathBuf::from(record["cwd"].as_str()?);
                            if recorded.canonicalize().ok()? != cwd.canonicalize().ok()? {
                                return None;
                            }
                            let session = record["sessionId"].as_str()?.to_owned();
                            let transcript =
                                claude::session::transcript(&config, &session, &cwd, None)
                                    .map(|path| path.display().to_string())
                                    .unwrap_or_default();
                            let evidence = config
                                .join("sessions")
                                .join(format!("{}.json", process.pid))
                                .display()
                                .to_string();
                            Some((session, transcript, evidence))
                        }),
                    Self::Codex => {
                        let binding = codex::session::Binding {
                            launch_id: "adoption-discovery".into(),
                            pane_id: pane.into(),
                            pane_pid: row.pid,
                            runtime: process.clone(),
                            cwd: cwd.clone(),
                        };
                        let opened = crate::observations::process::open_files(&process)?
                            .into_iter()
                            .map(|file| codex::session::OpenRollout {
                                binding: binding.clone(),
                                path: file.path,
                            })
                            .collect::<Vec<_>>();
                        match codex::session::select(&config, &binding, &opened) {
                            codex::session::Discovery::Selected(selected) => Some((
                                selected.session_id,
                                selected.path.display().to_string(),
                                selected.path.display().to_string(),
                            )),
                            _ => None,
                        }
                    }
                };
                let Some((session, transcript, evidence)) = found else {
                    continue;
                };
                let observed = self.observed_launch(&argv);
                matches.push(Discovered {
                    adoption: Adoption {
                        socket: server.socket().clone(),
                        pane: pane.into(),
                        pane_root: pane_root.clone(),
                        runtime: process,
                    },
                    runtime: runtime.into(),
                    session,
                    cwd,
                    observed,
                    transcript,
                    evidence,
                    frame: server
                        .capture(pane, 120, false)
                        .map_err(std::io::Error::other)?,
                });
            }
            if matches.len() != 1 {
                return Ok(None);
            }
            let found = matches.pop();
            if let Some(found) = &found {
                found.adoption.verify(&row).map_err(std::io::Error::other)?;
            }
            Ok(found)
        };
        inspect().map_err(|_|AdapterError {code:"not_adoptable".into(),message:"pane runtime identity or exact session is unavailable; send a first prompt, then retry".into()})
    }
    pub fn observed_launch(self, argv: &[String]) -> Value {
        match self {
            Self::Claude => {
                let value = |flag: &str| {
                    argv.windows(2)
                        .find(|pair| pair[0] == flag)
                        .map(|pair| pair[1].clone())
                };
                json!({"model":value("--model"),"effort":value("--effort"),"permission":if argv.iter().any(|arg|arg=="--dangerously-skip-permissions"){"unattended"}else if value("--permission-mode").as_deref()==Some("auto"){"auto"}else{"ask"}})
            }
            Self::Codex => {
                let value = |flag: &str| {
                    argv.windows(2)
                        .find(|pair| pair[0] == flag)
                        .map(|pair| pair[1].clone())
                };
                let effort = argv
                    .windows(2)
                    .filter(|pair| pair[0] == "-c" || pair[0] == "--config")
                    .find_map(|pair| {
                        pair[1]
                            .strip_prefix("model_reasoning_effort=")
                            .map(|value| value.trim_matches('"').to_owned())
                    });
                json!({"model":value("--model").or_else(||value("-m")),"effort":effort,"permission":if argv.iter().any(|arg|arg=="--dangerously-bypass-approvals-and-sandbox"){"unattended"}else if argv.iter().any(|arg|arg=="--approve-for-me"){"auto"}else{"ask"}})
            }
        }
    }
}

impl ReadAdapter {
    pub fn owns_process(self, identity: &crate::host::process::ProcessIdentity) -> bool {
        let expected = match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        };
        NativeProcessInspector
            .inspect(identity.pid)
            .is_ok_and(|process| {
                process.identity == *identity
                    && process
                        .executable
                        .file_stem()
                        .and_then(|name| name.to_str())
                        == Some(expected)
            })
    }
}
