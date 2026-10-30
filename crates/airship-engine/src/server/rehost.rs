use super::{HostingChange, HostingEffect, HostingState, Request, desired_definition};
use crate::{
    host::tmux::{self, HostedBy, Hosting, HostingManager, ManagedServer, RegisteredOwner, Socket},
    install::manager::{
        Action, Backend, Inspection, NativeHostingManager, NativeManager, NativeServiceManager,
        ServiceManager,
    },
    storage::{self, DbReply, DbRequest, Writer},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

fn request(writer: &Writer, request: Request) -> storage::Result<serde_json::Value> {
    match writer.submit_blocking(DbRequest::Server(request))? {
        DbReply::Server(Ok(value)) => Ok(value),
        DbReply::Server(Err(_)) => Err(storage::Error::Refused),
        _ => Err(storage::Error::InvalidRequest("hosting_reply")),
    }
}
fn satisfied(action: Action, backend: Backend, state: &Inspection) -> bool {
    match action {
        Action::Register => state.loaded && state.enabled && state.definition_current,
        Action::Start => state.active && state.pid.is_some(),
        Action::Stop => !state.active,
        Action::Quiesce => !state.enabled,
        Action::Unregister => match backend {
            Backend::Launchd => !state.loaded,
            Backend::Systemd => !state.enabled,
        },
    }
}

pub fn reconcile(
    writer: &Writer,
    manager: &dyn ServiceManager,
    running: impl Fn() -> storage::Result<bool>,
) -> storage::Result<Option<HostingState>> {
    for _ in 0..64 {
        let value = request(writer, Request::Hosting)?;
        if value.is_null() {
            return Ok(None);
        }
        let mut saved: HostingState = serde_json::from_value(value)?;
        if !saved.pending {
            return Ok(Some(saved));
        }
        if saved.actions.is_empty() {
            request(
                writer,
                Request::HostingTransition {
                    revision: saved.revision,
                    change: HostingChange::Prepare,
                },
            )?;
            continue;
        }
        let Some(next) = saved
            .actions
            .iter()
            .find(|action| action.phase != "applied")
            .cloned()
        else {
            let value = request(
                writer,
                Request::HostingTransition {
                    revision: saved.revision,
                    change: HostingChange::Complete,
                },
            )?;
            return Ok(Some(serde_json::from_value(value)?));
        };
        match next.effect {
            HostingEffect::Retire { .. } => {
                if running()? {
                    return Err(storage::Error::RevisionChanged);
                }
                if next.phase == "pending" {
                    request(
                        writer,
                        Request::HostingTransition {
                            revision: saved.revision,
                            change: HostingChange::Intent,
                        },
                    )?;
                    continue;
                }
                request(
                    writer,
                    Request::HostingTransition {
                        revision: saved.revision,
                        change: HostingChange::Retire,
                    },
                )?;
            }
            HostingEffect::Publish => {
                if running()? {
                    return Err(storage::Error::RevisionChanged);
                }
                request(
                    writer,
                    Request::HostingTransition {
                        revision: saved.revision,
                        change: HostingChange::Publish,
                    },
                )?;
            }
            HostingEffect::Manager { definition, action } => {
                if matches!(action, Action::Stop | Action::Unregister) && running()? {
                    return Err(storage::Error::RevisionChanged);
                }
                let inspection = manager.inspect(&definition)?;
                if !satisfied(action, definition.backend, &inspection) {
                    if next.phase == "intent" {
                        return Err(storage::Error::RevisionChanged);
                    }
                    manager.preflight()?;
                    let value = request(
                        writer,
                        Request::HostingTransition {
                            revision: saved.revision,
                            change: HostingChange::Intent,
                        },
                    )?;
                    saved = serde_json::from_value(value)?;
                    manager.request(definition.clone(), action)?;
                    let deadline = Instant::now() + Duration::from_secs(3);
                    loop {
                        if satisfied(action, definition.backend, &manager.inspect(&definition)?) {
                            break;
                        }
                        if Instant::now() >= deadline {
                            return Err(storage::Error::RevisionChanged);
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
                request(
                    writer,
                    Request::HostingTransition {
                        revision: saved.revision,
                        change: HostingChange::Applied,
                    },
                )?;
            }
        }
    }
    Err(storage::Error::RevisionChanged)
}

pub struct ManagedHosting {
    pub base: ManagedServer,
    pub writer: Arc<Writer>,
    pub uid: u32,
}
impl HostingManager for ManagedHosting {
    fn request_start(&self, _: RegisteredOwner, _: &Socket) -> tmux::Result<()> {
        Err(tmux::Error::HostingUnavailable)
    }
    fn ensure_override(&self, socket: &Socket) -> tmux::Result<Option<HostedBy>> {
        if socket != self.base.socket() {
            return Err(tmux::Error::HostingUnavailable);
        }
        let saved = reconcile(&self.writer, &NativeServiceManager, || {
            self.base
                .read()
                .running()
                .map_err(|failure| storage::Error::Io(std::io::Error::other(failure.to_string())))
        })
        .map_err(|failure| tmux::Error::Io(std::io::Error::other(failure.to_string())))?;
        let server = if let Some(state) = saved {
            if let Some(definition) = desired_definition(&state.plan, self.uid) {
                let owner = match state.plan.owner.as_str() {
                    "app" => RegisteredOwner::App,
                    "launchd" => RegisteredOwner::LaunchAgent,
                    "systemd" => RegisteredOwner::Systemd,
                    _ => return Err(tmux::Error::HostingUnavailable),
                };
                self.base.with_hosting(
                    Hosting::Registered(owner),
                    Arc::new(NativeHostingManager {
                        manager: NativeManager::new(definition),
                        socket: socket.clone(),
                        owner,
                    }),
                )
            } else {
                self.base.with_hosting(
                    Hosting::Unregistered,
                    Arc::new(tmux::RefusingHostingManager),
                )
            }
        } else {
            self.base.clone()
        };
        server.ensure()?;
        server.hosted_by()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        decisions::DecisionLimits,
        operations::{Authorization, InspectionScope, random_hex},
        paths::Paths,
        storage::SystemClock,
    };
    use std::{collections::BTreeMap, fs, io, os::unix::fs::MetadataExt, sync::Mutex};
    #[derive(Default)]
    struct Fixture {
        observations: Mutex<BTreeMap<String, Inspection>>,
        calls: Mutex<Vec<Action>>,
        crash: Mutex<bool>,
        applied: bool,
    }
    impl ServiceManager for Fixture {
        fn preflight(&self) -> io::Result<()> {
            Ok(())
        }
        fn inspect(
            &self,
            definition: &crate::install::manager::OwnedDefinition,
        ) -> io::Result<Inspection> {
            Ok(self
                .observations
                .lock()
                .map_err(|_| io::Error::other("fixture lock"))?
                .get(&definition.label)
                .cloned()
                .unwrap_or_default())
        }
        fn request(
            &self,
            definition: crate::install::manager::OwnedDefinition,
            action: Action,
        ) -> io::Result<()> {
            self.calls
                .lock()
                .map_err(|_| io::Error::other("fixture lock"))?
                .push(action);
            let mut crash = self
                .crash
                .lock()
                .map_err(|_| io::Error::other("fixture lock"))?;
            if self.applied || !*crash {
                let mut map = self
                    .observations
                    .lock()
                    .map_err(|_| io::Error::other("fixture lock"))?;
                let state = map.entry(definition.label).or_default();
                match action {
                    Action::Register => {
                        state.loaded = true;
                        state.enabled = true;
                        state.definition_current = true;
                    }
                    Action::Start => {
                        state.active = true;
                        state.pid = Some(1234);
                    }
                    Action::Stop => {
                        state.active = false;
                        state.pid = None;
                    }
                    Action::Quiesce => state.enabled = false,
                    Action::Unregister => {
                        state.loaded = false;
                        state.enabled = false;
                    }
                }
            }
            if *crash {
                *crash = false;
                return Err(io::Error::other("fixture interrupted after manager call"));
            }
            Ok(())
        }
    }
    #[test]
    fn reconciles_applied_intent_without_replay_and_fences_unproven_effect()
    -> Result<(), Box<dyn std::error::Error>> {
        for applied in [true, false] {
            let root = std::env::temp_dir().join(format!("airship-rehost-{}", random_hex(16)?));
            fs::create_dir(&root)?;
            let root = root.canonicalize()?;
            let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
                let paths = Paths::resolve(&root.join("home"), fs::metadata(&root)?.uid())?;
                let writer = Writer::open(
                    paths.clone(),
                    "box-a".into(),
                    Arc::new(SystemClock),
                    DecisionLimits::default(),
                )?;
                let authorization = Authorization {
                    principal_key: "external:fixture".into(),
                    asker_key: "fixture".into(),
                    policy_revision: 0,
                    inspect: InspectionScope::External,
                };
                let plan = super::super::HostPlan {
                    owner: "systemd".into(),
                    path: Some(root.join("definitions/airship-tmux.service")),
                    label: Some("airship-tmux.service".into()),
                    content: Some("fixture definition".into()),
                    socket: root.join("tmux.sock").display().to_string(),
                    running: false,
                    pid: None,
                    hosted_by: None,
                };
                request(
                    &writer,
                    Request::Rehost {
                        authorization: authorization.clone(),
                        plan: plan.clone(),
                        dry_run: true,
                    },
                )?;
                assert!(request(&writer, Request::Hosting)?.is_null());
                request(
                    &writer,
                    Request::Rehost {
                        authorization: authorization.clone(),
                        plan: plan.clone(),
                        dry_run: false,
                    },
                )?;
                assert!(!plan.path.as_ref().ok_or("path")?.exists());
                let fixture = Fixture {
                    crash: Mutex::new(true),
                    applied,
                    ..Default::default()
                };
                assert!(reconcile(&writer, &fixture, || Ok(false)).is_err());
                assert_eq!(
                    fixture.calls.lock().map_err(|_| "lock")?.as_slice(),
                    [Action::Register]
                );
                let result = reconcile(&writer, &fixture, || Ok(false));
                if applied {
                    assert!(!result?.ok_or("missing state")?.pending);
                    assert_eq!(
                        fixture.calls.lock().map_err(|_| "lock")?.as_slice(),
                        [Action::Register, Action::Start]
                    );
                    let mut cli = plan.clone();
                    cli.owner = "cli".into();
                    cli.path = None;
                    cli.label = None;
                    cli.content = None;
                    request(
                        &writer,
                        Request::Rehost {
                            authorization: authorization.clone(),
                            plan: cli,
                            dry_run: false,
                        },
                    )?;
                    assert!(reconcile(&writer, &fixture, || Ok(true)).is_err());
                    assert_eq!(fixture.calls.lock().map_err(|_| "lock")?.len(), 2);
                    let path = plan.path.as_ref().ok_or("path")?;
                    fs::write(path, "operator edit")?;
                    assert!(reconcile(&writer, &fixture, || Ok(false)).is_err());
                    assert_eq!(fs::read_to_string(path)?, "operator edit");
                    fs::write(path, "fixture definition")?;
                    assert!(
                        !reconcile(&writer, &fixture, || Ok(false))?
                            .ok_or("state")?
                            .pending
                    );
                    assert!(!path.exists());
                    assert!(
                        crate::install::state(paths.home())?
                            .ok_or("installation")?
                            .outside
                            .is_empty()
                    );
                } else {
                    assert!(result.is_err());
                    assert_eq!(
                        fixture.calls.lock().map_err(|_| "lock")?.as_slice(),
                        [Action::Register]
                    );
                }
                Ok(())
            })();
            fs::remove_dir_all(root)?;
            outcome?;
        }
        Ok(())
    }
}
