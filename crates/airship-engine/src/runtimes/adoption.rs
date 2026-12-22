use super::*;
use crate::host::{
    process::{NativeProcessInspector, ProcessInspector},
    tmux::{Adoption, ForeignServer},
};
use serde_json::json;
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub struct Discovered {
    pub adoption: Adoption,
    pub runtime: String,
    pub session: String,
    pub cwd: PathBuf,
    pub observed: Value,
    pub transcript: String,
    pub evidence: String,
    pub frame: String,
    pub environment: BTreeMap<String, String>,
}

impl ReadAdapter {
    pub fn discover_adoption(
        self,
        server: &ForeignServer,
        pane: &str,
        environment: &BTreeMap<String, String>,
        runtime_home: Option<&Path>,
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
            if pane_root.uid
                != NativeProcessInspector
                    .inspect(std::process::id())?
                    .identity
                    .uid
            {
                return Err(std::io::Error::other("pane belongs to another user"));
            }
            let runtime_environment =
                self.adoption_environment(environment, runtime_home, pane_root.uid)?;
            let tree = crate::observations::process::descendants(&pane_root)?;
            let mut matches = Vec::new();
            for process in tree {
                let executable = NativeProcessInspector
                    .inspect(process.pid)?
                    .executable
                    .ok_or_else(|| {
                        std::io::Error::other("runtime executable evidence unavailable")
                    })?;
                let runtime = match self {
                    Self::Claude => "claude",
                    Self::Codex => "codex",
                    Self::Antigravity => "agy",
                };
                if executable.file_stem().and_then(|value| value.to_str()) != Some(runtime) {
                    continue;
                }
                let (argv, cwd) = crate::observations::process::launch_details(&process)?;
                let config = self.config_home(&runtime_environment);
                let found = match self {
                    Self::Antigravity => None,
                    Self::Claude => claude::session::process_session(&config, &process, pane)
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
                    environment: runtime_environment.clone(),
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
        inspect().map_err(|failure| AdapterError {
            code: "not_adoptable".into(),
            message: format!("pane runtime identity or exact session is unavailable: {failure}; verify --runtime-home or send a first prompt, then retry"),
        })
    }
    fn adoption_environment(
        self,
        environment: &BTreeMap<String, String>,
        runtime_home: Option<&Path>,
        uid: u32,
    ) -> std::io::Result<BTreeMap<String, String>> {
        let mut environment = environment.clone();
        if let Some(home) = runtime_home {
            if !home.is_absolute() {
                return Err(std::io::Error::other("runtime home must be absolute"));
            }
            let home = home.canonicalize()?;
            let metadata = home.metadata()?;
            if !metadata.is_dir() || metadata.uid() != uid {
                return Err(std::io::Error::other(
                    "runtime home must be an owned directory",
                ));
            }
            let variable = match self {
                Self::Claude => "CLAUDE_CONFIG_DIR",
                Self::Codex => "CODEX_HOME",
                Self::Antigravity => "GEMINI_HOME",
            };
            environment.insert(
                variable.into(),
                home.to_str()
                    .ok_or_else(|| std::io::Error::other("runtime home must be UTF-8"))?
                    .into(),
            );
        }
        Ok(environment)
    }
    pub fn observed_launch(self, argv: &[String]) -> Value {
        match self {
            Self::Antigravity => {
                let auto = argv.windows(2).any(|pair| pair == ["--mode", "auto"])
                    || argv.iter().any(|arg| arg == "--mode=auto");
                json!({"permission":if argv.iter().any(|arg|arg=="--dangerously-skip-permissions"){"unattended"}else if auto{"auto"}else{"ask"}})
            }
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
            Self::Antigravity => "agy",
        };
        NativeProcessInspector
            .inspect(identity.pid)
            .is_ok_and(|process| {
                process.identity == *identity
                    && process
                        .executable
                        .as_deref()
                        .and_then(std::path::Path::file_stem)
                        .and_then(|name| name.to_str())
                        == Some(expected)
            })
    }
}

#[cfg(test)]
mod tests;
