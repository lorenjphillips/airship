use super::*;
use airship_engine::{
    framework::{
        EntryPoint, hooks,
        jobs::{self, Intent},
    },
    identity::{CallbackScope, HelperRoot, ManagedRoot, Restrictions},
    storage::LaunchRoot,
};
use std::{collections::BTreeMap, ffi::OsString};

pub(super) async fn roots(service: &Service) -> Result<Vec<HelperRoot>, ErrorRecord> {
    match jobs::request(&service.writer, jobs::Request::Roots)
        .await
        .map_err(storage_error)?
    {
        jobs::Reply::Roots(roots) => Ok(roots),
        _ => Err(error("internal", "unexpected helper roots reply")),
    }
}
pub(super) async fn policy(service: &Service) -> Result<u64, ErrorRecord> {
    match jobs::request(&service.writer, jobs::Request::Policy)
        .await
        .map_err(storage_error)?
    {
        jobs::Reply::Policy(revision) => Ok(revision),
        _ => Err(error("internal", "unexpected policy reply")),
    }
}
fn submit(writer: &Writer, request: jobs::Request) -> Result<jobs::Reply, ErrorRecord> {
    match writer
        .submit_blocking(DbRequest::Framework(request))
        .map_err(storage_error)?
    {
        DbReply::Framework(reply) => Ok(reply),
        _ => Err(error("internal", "unexpected framework reply")),
    }
}
struct Admission<'a> {
    writer: &'a Writer,
    intent: &'a Intent,
    restrictions: Restrictions,
    cancelled: watch::Receiver<bool>,
}
impl hooks::Admission for Admission<'_> {
    fn cancelled(&self) -> bool {
        *self.cancelled.borrow()
    }
    fn register(&mut self, pid: u32) -> Result<(), airship_engine::framework::Failure> {
        let result = (|| {
            let own = NativeProcessInspector
                .inspect(std::process::id())
                .map_err(|_| error("caller_unverified", "service process unavailable"))?;
            let child = NativeProcessInspector
                .inspect(pid)
                .map_err(|_| error("caller_unverified", "helper process unavailable"))?;
            if child.parent_pid != own.identity.pid
                || child.identity.uid != own.identity.uid
                || pid == own.identity.pid
            {
                return Err(error(
                    "caller_unverified",
                    "helper root is not an owned child",
                ));
            }
            let root = ManagedRoot {
                process: child.identity.clone(),
                unit_id: self
                    .intent
                    .scope
                    .served
                    .as_ref()
                    .map(|served| served.unit_id.clone())
                    .unwrap_or_else(|| self.intent.scope.framework_label.clone()),
                launch_id: self.intent.id.clone(),
                restrictions: self.restrictions.clone(),
                known_descendants: Vec::new(),
            };
            submit(
                self.writer,
                jobs::Request::Bind {
                    job: self.intent.id.clone(),
                    root: LaunchRoot::from_managed(&root, child.gid, SystemClock.now()),
                },
            )?;
            if NativeProcessInspector.inspect(pid).ok().as_ref() != Some(&child) {
                return Err(error(
                    "caller_unverified",
                    "helper process changed before release",
                ));
            }
            Ok(())
        })();
        result.map_err(|failure| airship_engine::framework::Failure {
            code: failure.code,
            message: failure.message,
            hint: failure.hint.unwrap_or_default(),
        })
    }
}

#[derive(Debug)]
pub(super) enum Outcome {
    Completed(Value),
    Busy(Value),
    Skipped(Value),
    Stale(Value),
    Preflight(Value),
    Rehydrated(Value),
}
impl Outcome {
    pub(super) fn value(self) -> Value {
        match self {
            Self::Completed(value)
            | Self::Busy(value)
            | Self::Skipped(value)
            | Self::Stale(value)
            | Self::Preflight(value)
            | Self::Rehydrated(value) => value,
        }
    }
}
pub(super) struct Hook<'a> {
    pub entry: &'a EntryPoint,
    pub hook: &'a str,
    pub id: &'a str,
    pub job_id: String,
    pub request: Value,
    pub scope: CallbackScope,
    pub restrictions: Restrictions,
    pub timeout: Duration,
    pub cancelled: watch::Receiver<bool>,
}
fn redact(line: &str, context: &hooks::Context) -> String {
    let lower = line.to_ascii_lowercase();
    if [
        "token",
        "secret",
        "password",
        "credential",
        "authorization",
        "bearer",
        "api_key",
        "apikey",
        "private key",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return "[sensitive framework output redacted]".into();
    }
    let line = line.replace(context.home.to_string_lossy().as_ref(), "<airship-home>");
    let mut output = String::new();
    for character in line
        .chars()
        .filter(|character| !character.is_control() || *character == '\t')
    {
        if output.len() + character.len_utf8() > 1024 {
            break;
        }
        output.push(character);
    }
    output
}
fn redacted_lines(values: impl Iterator<Item = String>, context: &hooks::Context) -> Vec<String> {
    values.take(40).map(|line| redact(&line, context)).collect()
}
pub(super) fn dispatch(
    writer: &Writer,
    context: &hooks::Context,
    mut hook: Hook<'_>,
) -> Result<Outcome, ErrorRecord> {
    let isolation =
        hooks::isolation(hook.hook).map_err(|failure| error(&failure.code, failure.message))?;
    let revision = match submit(writer, jobs::Request::Policy)? {
        jobs::Reply::Policy(policy) => policy,
        _ => return Err(error("internal", "policy unavailable")),
    };
    let cached = submit(
        writer,
        jobs::Request::Cached {
            framework: hook.entry.framework.clone(),
            hook: hook.hook.into(),
            hook_id: hook.id.into(),
        },
    )?;
    let (state, cache, updated_at) = match cached {
        jobs::Reply::Cached {
            state,
            result,
            updated_at,
            ..
        } => (state, result, updated_at),
        _ => return Err(error("internal", "hook state unavailable")),
    };
    hook.request["state"] = state;
    let intent = Intent {
        id: hook.job_id,
        framework: hook.entry.framework.clone(),
        hook: hook.hook.into(),
        hook_id: hook.id.into(),
        scope: hook.scope,
        policy_revision: revision,
        deadline: SystemClock
            .now()
            .saturating_add(hook.timeout.as_secs().max(1)),
    };
    submit(writer, jobs::Request::Begin(intent.clone()))?;
    let mut admission = Admission {
        writer,
        intent: &intent,
        restrictions: hook.restrictions,
        cancelled: hook.cancelled,
    };
    let reply = crate::framework_builtin::dispatch_admitted(
        hook.entry,
        hook.hook,
        &hook.request,
        context,
        hook.timeout,
        &mut admission,
    );
    let logs = match &reply {
        Ok(reply) => redacted_lines(
            reply.stderr_tail.lines().map(String::from).chain(
                reply.response["log"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(String::from),
            ),
            context,
        ),
        Err(failure) => redacted_lines(failure.stderr_tail.lines().map(String::from), context),
    };
    let failure = reply
        .as_ref()
        .err()
        .map(|failure| failure.failure.code.clone());
    let completion = submit(
        writer,
        jobs::Request::Complete {
            job: intent.id,
            response: reply.as_ref().ok().map(|reply| reply.response.clone()),
            failure,
            logs,
        },
    )?;
    let notify = matches!(completion, jobs::Reply::Completed { notify: true, .. });
    let policy_changed = !matches!(
        completion,
        jobs::Reply::Completed {
            authorized: true,
            ..
        }
    );
    if policy_changed {
        return Err(error("busy", "authorization policy changed during hook"));
    }
    let result = match reply {
        Ok(reply) => reply.response["result"].clone(),
        Err(failure) => {
            return match isolation {
                hooks::Isolation::RefuseRole => {
                    let mut record = error(
                        "framework_hook_failed",
                        format!(
                            "framework role resolver failed: {}",
                            redact(&failure.failure.message, context)
                        ),
                    );
                    record.hint = Some(redact(&failure.failure.hint, context));
                    record.details = json!({"hook_code":failure.failure.code,"stderr_tail":redacted_lines(failure.stderr_tail.lines().map(String::from),context).join("\n")});
                    Err(record)
                }
                hooks::Isolation::Busy => Ok(Outcome::Busy(
                    json!({"busy":true,"reason":"framework busy probe failed"}),
                )),
                hooks::Isolation::SkipTick => Ok(Outcome::Skipped(
                    json!({"actions":[],"error":failure.failure.code,"notify":notify}),
                )),
                hooks::Isolation::KeepStaleCache => Ok(Outcome::Stale(
                    json!({"result":cache,"stale_s":SystemClock.now().saturating_sub(updated_at),"error":failure.failure.code}),
                )),
                hooks::Isolation::LeavablePreflight => Ok(Outcome::Preflight(
                    json!({"checks":[{"id":"framework.preflight","level":"fail","leavable":true,"title":"framework preflight crashed"}]}),
                )),
                hooks::Isolation::WarnRehydrate => Ok(Outcome::Rehydrated(
                    json!({"jobs":[],"replace":false,"notes":["framework rehydrate failed"],"warning":failure.failure.code}),
                )),
            };
        }
    };
    match isolation {
        hooks::Isolation::RefuseRole => {
            if let Some(refusal) = result.get("refuse").filter(|refusal| refusal.is_object()) {
                let mut record = error(
                    "role_refused",
                    refusal["message"]
                        .as_str()
                        .unwrap_or("framework role refused"),
                );
                record.hint = Some(
                    refusal["hint"]
                        .as_str()
                        .unwrap_or("airship framework validate")
                        .into(),
                );
                record.details = json!({"framework_code":refusal["code"]});
                return Err(record);
            }
            Ok(Outcome::Completed(result))
        }
        _ => Ok(Outcome::Completed(result)),
    }
}
pub(super) fn context(
    home: &Path,
    host: &str,
    python: Option<PathBuf>,
) -> Result<hooks::Context, ErrorRecord> {
    let environment: BTreeMap<OsString, OsString> = [
        "HOME",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "TMPDIR",
        "AIRSHIP_TEST_NO_SERVICES",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
    ]
    .iter()
    .filter_map(|key| std::env::var_os(key).map(|value| ((*key).into(), value)))
    .collect();
    Ok(hooks::Context {
        home: home.into(),
        host: host.into(),
        airship_bin: std::env::current_exe()
            .map_err(|failure| error("internal", failure.to_string()))?,
        path: std::env::var_os("PATH").unwrap_or_default(),
        python,
        environment,
    })
}

#[cfg(test)]
pub(super) fn contained_policies(
    writer: &Writer,
    paths: &Paths,
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = paths.home().join("framework-fixture");
    std::fs::create_dir_all(&directory)?;
    let script = directory.join("hook.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\nprintf '%s' malformed\nprintf '%s' 'credential=synthetic-sensitive' >&2\n",
    )?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))?;
    let context = context(paths.home(), "local", None)
        .map_err(|failure| io::Error::other(failure.message))?;
    let entry = EntryPoint {
        path: script,
        builtin: None,
        directory,
        framework: "fixture@1".into(),
    };
    let (_cancel, cancelled) = watch::channel(false);
    for (index, hook) in [
        "role.resolve",
        "refresh.busy",
        "tick.check",
        "tick.check",
        "status.collect",
        "move.preflight",
        "move.rehydrate",
    ]
    .into_iter()
    .enumerate()
    {
        let outcome = dispatch(
            writer,
            &context,
            Hook {
                entry: &entry,
                hook,
                id: "fixture",
                job_id: format!("fixture-{index}"),
                request: json!({"api":1,"input":{"root":paths.home()}}),
                scope: CallbackScope {
                    framework_label: "fixture".into(),
                    served: None,
                },
                restrictions: Restrictions::default(),
                timeout: Duration::from_secs(1),
                cancelled: cancelled.clone(),
            },
        );
        match (hook, outcome) {
            ("role.resolve", Err(failure)) => {
                assert_eq!(failure.code, "framework_hook_failed");
                assert!(
                    failure.details["stderr_tail"]
                        .as_str()
                        .is_some_and(|tail| tail.contains("redacted")),
                    "{}",
                    failure.message
                );
            }
            ("refresh.busy", Ok(Outcome::Busy(value))) => assert_eq!(value["busy"], true),
            ("tick.check", Ok(Outcome::Skipped(value))) => {
                assert_eq!(value["actions"], json!([]));
                assert_eq!(value["notify"], index == 2);
            }
            ("status.collect", Ok(Outcome::Stale(value))) => assert!(value["stale_s"].is_number()),
            ("move.preflight", Ok(Outcome::Preflight(value))) => {
                assert_eq!(value["checks"][0]["leavable"], true)
            }
            ("move.rehydrate", Ok(Outcome::Rehydrated(value))) => {
                assert!(value["notes"].is_array())
            }
            (_, outcome) => return Err(format!("incorrect hook isolation: {outcome:?}").into()),
        }
    }
    let root = NativeProcessInspector.inspect(std::process::id())?;
    let roots = storage::read_helper_roots(paths.home(), root.identity.uid)?;
    assert_eq!(roots.len(), 7);
    assert!(roots.iter().all(|root| !root.active));
    Ok(())
}
