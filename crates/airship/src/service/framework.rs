use super::*;
use airship_engine::{
    framework::{
        EntryPoint, hooks,
        jobs::{self, Intent},
    },
    identity::{CallbackScope, HelperRoot, ManagedRoot, Restrictions},
    storage::LaunchRoot,
};
use std::{collections::BTreeMap, ffi::OsString, time::Instant};

const RESOLVER_WAIT: Duration = Duration::from_secs(12);
const PREFLIGHT_WAIT: Duration = Duration::from_secs(3);
const QUEUED_LAUNCH: Duration = Duration::from_secs(24);

pub(super) async fn roots(service: &Service) -> Result<Arc<Vec<HelperRoot>>, ErrorRecord> {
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
async fn begin(
    writer: &Writer,
    intent: &mut Intent,
    timeout: Duration,
) -> Result<(Value, Value, u64), ErrorRecord> {
    intent.policy_revision = match jobs::request(writer, jobs::Request::Policy)
        .await
        .map_err(storage_error)?
    {
        jobs::Reply::Policy(policy) => policy,
        _ => return Err(error("internal", "policy unavailable")),
    };
    intent.deadline = SystemClock.now().saturating_add(timeout.as_secs().max(1));
    match jobs::request(writer, jobs::Request::Begin(intent.clone()))
        .await
        .map_err(storage_error)?
    {
        jobs::Reply::Cached {
            state,
            result,
            updated_at,
            ..
        } => Ok((state, result, updated_at)),
        _ => Err(error("internal", "hook state unavailable")),
    }
}

async fn admit(
    writer: &Writer,
    intent: &mut Intent,
    timeout: &mut Duration,
    (patience, limit): (Duration, Duration),
    cancelled: &watch::Receiver<bool>,
) -> Result<(Value, Value, u64), ErrorRecord> {
    if patience.is_zero() {
        return begin(writer, intent, *timeout).await;
    }
    let started = Instant::now();
    let place = writer.launches().join(&intent.framework, &intent.hook_id);
    let mut queued = !place.is_next();
    let mut cancelled = cancelled.clone();
    loop {
        let left = patience.saturating_sub(started.elapsed());
        let turn = tokio::select! {
            biased;
            Ok(_) = cancelled.wait_for(|cancelled| *cancelled) => None,
            turn = tokio::time::timeout(left, place.turn()) => turn.ok(),
        };
        let Some(turn) = turn else { break };
        let turn = turn.map_err(storage_error)?;
        if queued {
            *timeout = (*timeout).min(limit.saturating_sub(started.elapsed()));
        }
        match begin(writer, intent, *timeout).await {
            Err(failure) if failure.code == "store_busy" => place.refused(turn),
            admitted => return admitted,
        }
        queued = true;
        if started.elapsed() >= patience {
            break;
        }
    }
    Err(error(
        "busy",
        if intent.hook == "move.preflight" {
            "the move check could not start yet; try again in a moment"
        } else {
            "other launches are still resolving their roles; nothing was launched"
        },
    ))
}

fn patience(isolation: &hooks::Isolation, timeout: Duration) -> (Duration, Duration) {
    match isolation {
        hooks::Isolation::RefuseRole => (RESOLVER_WAIT, QUEUED_LAUNCH),
        hooks::Isolation::LeavablePreflight => ((timeout / 2).min(PREFLIGHT_WAIT), timeout),
        _ => (Duration::ZERO, timeout),
    }
}

pub(super) fn dispatch(
    writer: &Writer,
    context: &hooks::Context,
    mut hook: Hook<'_>,
) -> Result<Outcome, ErrorRecord> {
    let isolation =
        hooks::isolation(hook.hook).map_err(|failure| error(&failure.code, failure.message))?;
    let mut intent = Intent {
        id: hook.job_id,
        framework: hook.entry.framework.clone(),
        hook: hook.hook.into(),
        hook_id: hook.id.into(),
        scope: hook.scope,
        policy_revision: 0,
        deadline: 0,
    };
    let waits = patience(&isolation, hook.timeout);
    let runtime = tokio::runtime::Handle::try_current()
        .map_err(|failure| error("internal", failure.to_string()))?;
    let (state, cache, updated_at) = runtime.block_on(admit(
        writer,
        &mut intent,
        &mut hook.timeout,
        waits,
        &hook.cancelled,
    ))?;
    hook.request["state"] = state;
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
    );
    writer.launches().completed();
    let completion = completion?;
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
mod tests {
    use super::*;
    use crate::service::units::start_tests::{Fixture, TestResult, failure, run, service};

    async fn start(
        writer: &Writer,
        id: &str,
        role: &str,
        patience: u64,
        cancelled: &watch::Receiver<bool>,
    ) -> Result<Duration, ErrorRecord> {
        let mut timeout = Duration::from_secs(60);
        let mut intent = Intent {
            id: id.into(),
            framework: "sample@1".into(),
            hook: "role.resolve".into(),
            hook_id: role.into(),
            scope: CallbackScope {
                framework_label: "sample".into(),
                served: None,
            },
            policy_revision: 0,
            deadline: 0,
        };
        let patience = (Duration::from_millis(patience), QUEUED_LAUNCH);
        admit(writer, &mut intent, &mut timeout, patience, cancelled)
            .await
            .map(|_| timeout)
    }

    async fn finish(writer: &Writer, job: &str) -> TestResult {
        let done = jobs::Request::Complete {
            job: job.into(),
            response: None,
            failure: Some("synthetic".into()),
            logs: vec![],
        };
        jobs::request(writer, done).await?;
        writer.launches().completed();
        Ok(())
    }

    #[test]
    fn a_queued_launch_answers_inside_the_reply_deadline() -> TestResult {
        assert!(RESOLVER_WAIT < QUEUED_LAUNCH);
        assert!(QUEUED_LAUNCH < Duration::from_secs(30));
        run(async {
            let fixture = Fixture::new()?;
            let service = service(&fixture.0).await?;
            let writer = &service.writer;
            let (stop, cancelled) = watch::channel(false);
            for role in ["a", "b", "c", "d"] {
                let timeout = start(writer, role, role, 100, &cancelled).await;
                assert_eq!(timeout.map_err(failure)?, Duration::from_secs(60));
            }
            for role in ["a", "e"] {
                for (patience, code) in [(100, "busy"), (0, "store_busy")] {
                    let refused = start(writer, "late", role, patience, &cancelled).await;
                    assert_eq!(refused.err().ok_or("admitted")?.code, code);
                }
            }
            let ahead = writer.launches().join("sample@1", "e");
            let (queued, finished) =
                tokio::join!(start(writer, "late", "e", 5000, &cancelled), async {
                    let finished = finish(writer, "a").await;
                    drop(ahead);
                    finished
                });
            finished?;
            assert!(queued.map_err(failure)? <= QUEUED_LAUNCH);
            let (stopped, _) =
                tokio::join!(start(writer, "last", "e", 60_000, &cancelled), async {
                    stop.send(true)
                });
            assert_eq!(stopped.err().ok_or("admitted")?.code, "busy");
            Ok(())
        })
    }

    #[test]
    fn a_second_move_check_waits_for_the_first_within_its_own_limit() -> TestResult {
        run(async {
            let fixture = Fixture::new()?;
            let service = service(&fixture.0).await?;
            let writer = &service.writer;
            let (_stop, cancelled) = watch::channel(false);
            let check = async |id: &str, limit: Duration| {
                let mut timeout = limit;
                let mut intent = Intent {
                    id: id.into(),
                    framework: "sample@1".into(),
                    hook: "move.preflight".into(),
                    hook_id: "move-check".into(),
                    scope: CallbackScope {
                        framework_label: "sample".into(),
                        served: None,
                    },
                    policy_revision: 0,
                    deadline: 0,
                };
                let isolation = hooks::isolation(&intent.hook)
                    .map_err(|failure| error(&failure.code, failure.message))?;
                let waits = patience(&isolation, limit);
                admit(writer, &mut intent, &mut timeout, waits, &cancelled)
                    .await
                    .map(|_| timeout)
            };
            let limit = Duration::from_secs(10);
            check("first", limit).await.map_err(failure)?;
            let refused = check("second", Duration::from_millis(200)).await;
            let refused = refused.err().ok_or("admitted")?;
            assert_eq!(refused.code, "busy");
            assert!(
                refused.message.contains("move check could not start"),
                "{refused:?}"
            );
            let (second, finished) = tokio::join!(check("second", limit), async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                finish(writer, "first").await
            });
            finished?;
            assert!(second.map_err(failure)? < limit);
            Ok(())
        })
    }

    #[test]
    fn queued_launches_are_served_in_order() -> TestResult {
        run(async {
            let fixture = Fixture::new()?;
            let service = service(&fixture.0).await?;
            let writer = &service.writer;
            let (_stop, cancelled) = watch::channel(false);
            let order = std::sync::Mutex::new(Vec::new());
            let launch = async |id: &'static str, role: &str| -> TestResult {
                start(writer, id, role, 10_000, &cancelled)
                    .await
                    .map_err(failure)?;
                order.lock().map_err(|_| "poisoned")?.push(id);
                finish(writer, id).await
            };
            start(writer, "held", "a", 100, &cancelled)
                .await
                .map_err(failure)?;
            let (first, second, third, other) = tokio::join!(
                launch("first", "a"),
                launch("second", "a"),
                launch("third", "a"),
                async {
                    launch("other", "b").await?;
                    finish(writer, "held").await
                }
            );
            for launched in [first, second, third, other] {
                launched?;
            }
            for role in ["a", "b", "c", "d"] {
                start(writer, role, role, 100, &cancelled)
                    .await
                    .map_err(failure)?;
            }
            let (fifth, sixth, freed) = tokio::join!(
                launch("fifth", "e"),
                launch("sixth", "f"),
                finish(writer, "d")
            );
            for launched in [fifth, sixth, freed] {
                launched?;
            }
            assert_eq!(
                *order.lock().map_err(|_| "poisoned")?,
                ["other", "first", "second", "third", "fifth", "sixth"]
            );
            Ok(())
        })
    }
}
