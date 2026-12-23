use super::*;

pub(super) async fn control_frame(
    service: &Service,
    unit: &Unit,
) -> Result<
    (
        airship_engine::storage::LaunchRoot,
        String,
        Observation,
        Projection,
    ),
    ErrorRecord,
> {
    Box::pin(control_frame_scoped(service, unit, None)).await
}

async fn current_control_unit(service: &Service, unit: &Unit) -> Result<Unit, ErrorRecord> {
    let current = find_unit(service, &unit.id).await?;
    if current.id != unit.id
        || current.launch_id != unit.launch_id
        || current.pane != unit.pane
        || current.spec.runtime != unit.spec.runtime
        || current.conversation_revision != unit.conversation_revision
        || unit
            .session_id
            .as_ref()
            .is_some_and(|session| current.session_id.as_ref() != Some(session))
    {
        return Err(error("not_running", "control conversation changed"));
    }
    Ok(current)
}

pub(super) async fn control_frame_scoped(
    service: &Service,
    unit: &Unit,
    move_trust: Option<&delivery::controls::MoveTrust>,
) -> Result<
    (
        airship_engine::storage::LaunchRoot,
        String,
        Observation,
        Projection,
    ),
    ErrorRecord,
> {
    let current = current_control_unit(service, unit).await?;
    let unit = &current;
    let projection = observations::projection(service, unit).await?;
    if let Some(trust) = move_trust {
        if !matches!(
            request(
                service,
                Request::Control(delivery::controls::Request::MoveAuthority {
                    trust: Box::new(trust.clone()),
                    fence: projection.fence.clone()
                })
            )
            .await?,
            Reply::Updated(true)
        ) {
            return Err(error("move_frozen", "destination trust authority changed"));
        }
    } else if airship_engine::units::move_hooks::moving(&service.writer, &unit.id)
        .await
        .map_err(storage_error)?
    {
        return Err(error("unit_moving", "unit is leased by a move"));
    }
    let mut observation: Observation =
        serde_json::from_value(projection.data["observation"].clone())
            .map_err(|_| error("busy", "observation unavailable"))?;
    let root = units::snapshot(service)
        .await?
        .launches
        .iter()
        .find(|launch| launch.id == unit.launch_id)
        .cloned()
        .and_then(|launch| launch.root)
        .ok_or_else(|| error("not_running", "launch root unavailable"))?;
    let process = root.managed().map_err(storage_error)?.process;
    let server = super::super::session_cmds::server(service, unit).await?;
    let saved = unit.clone();
    let creation = move_trust.map(|trust| {
        (
            trust.directory.clone(),
            service.home.join("moves").join(&trust.key.move_id),
        )
    });
    let frame = tokio::task::spawn_blocking(move || -> Result<String, ErrorRecord> {
        if let Some((directory, journal)) = creation
            && !airship_engine::moves::landing::created(&directory, &journal)
                .map_err(|failure| error(&failure.code, failure.message))?
        {
            return Err(error(
                "preflight_failed",
                "destination was not created by this import",
            ));
        }
        let pane = server
            .read()
            .panes()
            .map_err(|_| error("not_running", "pane unavailable"))?
            .into_iter()
            .find(|pane| {
                Some(&pane.id) == saved.pane.as_ref()
                    && pane.launch == saved.launch_id
                    && pane.unit == saved.name
                    && !pane.dead
            })
            .ok_or_else(|| error("not_running", "pane unavailable"))?;
        if !server.process_matches(&pane, &process) {
            return Err(error("not_running", "runtime identity changed"));
        }
        server
            .read()
            .capture_screen(&pane.id, false)
            .map_err(|_| error("not_running", "screen unavailable"))
    })
    .await
    .map_err(|_| error("internal", "control observation failed"))??;
    adapter(service, unit)?.delivery_screen(&frame, &mut observation, now() as i64);
    Ok((root, frame, observation, projection))
}
pub(super) async fn run_control(
    service: &Service,
    operation: &str,
    unit: &Unit,
    kind: &str,
    choice: Option<usize>,
    fingerprint: &str,
) -> Result<Value, ErrorRecord> {
    Box::pin(run_control_scoped(
        service,
        operation,
        unit,
        kind,
        choice,
        fingerprint,
        None,
    ))
    .await
}

pub(super) async fn run_control_scoped(
    service: &Service,
    operation: &str,
    unit: &Unit,
    kind: &str,
    choice: Option<usize>,
    fingerprint: &str,
    move_trust: Option<&delivery::controls::MoveTrust>,
) -> Result<Value, ErrorRecord> {
    use airship_engine::delivery::controls;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("not_running", "unit context unavailable"))?;
    let guard = context.gate.lock().await;
    let unit = current_control_unit(service, unit).await?;
    let Reply::Result(prior) = request(
        service,
        Request::Control(if let Some(trust) = move_trust {
            controls::Request::MoveFind(trust.key.move_id.clone())
        } else {
            controls::Request::Find {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
                session: unit.session_id.clone(),
                kind: kind.into(),
                fingerprint: fingerprint.into(),
                choice,
            }
        }),
    )
    .await?
    else {
        return Err(error("internal", "control lookup reply"));
    };
    let adapter = adapter(service, &unit)?;
    let mut last: Option<controls::Step> = None;
    let started = tokio::time::Instant::now();
    let prior: Option<controls::Step> = if prior.is_null() {
        None
    } else {
        Some(
            serde_json::from_value(prior)
                .map_err(|_| error("internal", "invalid control receipt"))?,
        )
    };
    let fresh_turn = if kind == "interrupt" {
        if let Some(prior) = &prior {
            new_interrupt_turn(service, &unit, prior).await?
        } else {
            false
        }
    } else {
        false
    };
    if let Some(prior) = prior.filter(|_| !fresh_turn) {
        let (_, frame, observed, _) =
            Box::pin(control_frame_scoped(service, &unit, move_trust)).await?;
        let closed = if kind == "dialog" {
            let mut seen = None;
            observed.blocked.is_none()
                && (prior.confirmed
                    || answered(&prior, KeySent::Unknown, None, &mut seen)
                    || closes_before(
                        tokio::time::Instant::now() + Duration::from_millis(100),
                        || control_frame_scoped(service, &unit, move_trust),
                        |(_, _, observed, _)| {
                            answered(
                                &prior,
                                KeySent::Unknown,
                                observed.blocked.as_ref(),
                                &mut seen,
                            )
                        },
                    )
                    .await?)
        } else {
            observed.blocked.is_none()
                && (observed.turn_active == Some(false) || adapter.interrupt_complete(&frame))
        };
        if prior.choice == choice && closed && matches!(prior.key.as_str(), "Enter" | "Escape") {
            if !prior.confirmed && !confirm_control(service, &prior).await? {
                return Err(error(
                    if kind == "dialog" {
                        "dialog_unconfirmed"
                    } else {
                        "interrupt_timeout"
                    },
                    "control receipt was superseded",
                ));
            }
            return Ok(
                json!({"unit":unit.name,"result":if kind=="dialog"{"chosen"}else{"interrupted"},"chose":choice,"cleared":true}),
            );
        }
        if !closed && prior.answerable_again(now()) {
            last = None;
        } else if prior.choice != choice || !matches!(prior.key.as_str(), "Up" | "Down") {
            return Err(error(
                if kind == "dialog" {
                    "dialog_unconfirmed"
                } else {
                    "interrupt_timeout"
                },
                "previous key delivery is uncertain; inspect Terminal",
            ));
        } else {
            last = Some(prior);
        }
    }
    Box::pin(run_control_keys(
        service,
        ControlInput {
            unit,
            operation,
            kind,
            choice,
            fingerprint,
            move_trust,
            started,
        },
        guard,
        last,
    ))
    .await
}

struct ControlInput<'a> {
    unit: Unit,
    operation: &'a str,
    kind: &'a str,
    choice: Option<usize>,
    fingerprint: &'a str,
    move_trust: Option<&'a delivery::controls::MoveTrust>,
    started: tokio::time::Instant,
}

async fn run_control_keys(
    service: &Service,
    input: ControlInput<'_>,
    guard: tokio::sync::MutexGuard<'_, ()>,
    mut last: Option<delivery::controls::Step>,
) -> Result<Value, ErrorRecord> {
    use airship_engine::delivery::controls;
    let ControlInput {
        unit,
        operation,
        kind,
        choice,
        fingerprint,
        move_trust,
        started,
    } = input;
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("not_running", "unit context unavailable"))?;
    let adapter = adapter(service, &unit)?;
    let mut guard = Some(guard);
    let mut keys = 0;
    while keys < 32 {
        if guard.is_none() {
            guard = Some(if move_trust.is_some() && last.is_none() {
                tokio::time::timeout_at(started + Duration::from_secs(10), context.gate.lock())
                    .await
                    .map_err(|_| {
                        error(
                            "dialog_unconfirmed",
                            "destination trust reservation deadline expired before any key intent; no key was sent",
                        )
                    })?
            } else {
                context.gate.lock().await
            });
        }
        let (root, frame, observation, projection) =
            Box::pin(control_frame_scoped(service, &unit, move_trust)).await?;
        if kind == "dialog" {
            let Some(blocked) = observation.blocked.as_ref() else {
                if let Some(step) = last.as_ref().filter(|step| step.key == "Enter") {
                    if !confirm_control(service, step).await? {
                        return Err(error(
                            if step.kind == "dialog" {
                                "dialog_unconfirmed"
                            } else {
                                "interrupt_timeout"
                            },
                            "control receipt was superseded",
                        ));
                    }
                    return Ok(
                        json!({"unit":unit.name,"result":"chosen","chose":choice,"cleared":true}),
                    );
                }
                return Err(error(
                    "dialog_closed",
                    "dialog closed without matching submit evidence",
                ));
            };
            if blocked.fingerprint != fingerprint {
                return Err(error("dialog_changed", "dialog changed"));
            }
        } else if observation.blocked.is_some() {
            return Err(error("dialog_open", "dialog open"));
        } else if observation.turn_active == Some(false) && last.is_none() {
            return Ok(json!({"unit":unit.name,"result":"not_working","cleared":true}));
        } else if interrupt_fingerprint(service, &unit, &projection).await? != fingerprint {
            return Err(error("busy", "The turn changed. Review again."));
        }
        let key = if kind == "dialog" {
            adapter
                .dialog_key(&frame, choice.unwrap_or(0))
                .ok_or_else(|| error("dialog_unanswerable", "unsupported menu"))?
        } else {
            "Escape"
        };
        if let Some(trust) = move_trust
            && (key != "Enter" || adapter.move_trust_choice(&frame, &trust.directory) != choice)
        {
            return Err(error(
                "dialog_unanswerable",
                "destination trust path or selection is unverified",
            ));
        }
        if let Some(previous) = &last {
            if previous.key == "Enter"
                || previous.key == "Escape"
                || observation
                    .blocked
                    .as_ref()
                    .and_then(|blocked| adapter.dialog_position(&frame, blocked.options.len()))
                    != previous.position.and_then(|position| {
                        if previous.key == "Down" {
                            position.checked_add(1)
                        } else {
                            position.checked_sub(1)
                        }
                    })
            {
                return Err(error(
                    if kind == "dialog" {
                        "dialog_unconfirmed"
                    } else {
                        "interrupt_timeout"
                    },
                    "previous key unconfirmed; inspect Terminal",
                ));
            }
            if !previous.confirmed && !confirm_control(service, previous).await? {
                return Err(error(
                    "dialog_unconfirmed",
                    "navigation receipt was superseded",
                ));
            }
        }
        let Reply::Result(turn_token) =
            request(service, Request::TurnToken(unit.id.clone())).await?
        else {
            return Err(error("internal", "control turn token reply"));
        };
        let source = source(&projection);
        let startup_trust = kind == "dialog"
            && (projection.fence.session.is_none()
                || observation
                    .blocked
                    .as_ref()
                    .is_some_and(|blocked| blocked.kind == "trust"));
        let step = controls::Step {
            move_trust: move_trust.map(|trust| Box::new(trust.clone())),
            id: String::new(),
            operation: operation.into(),
            source,
            startup_trust,
            conversation_revision: None,
            bound_session: None,
            fence: projection.fence,
            turn_token: turn_token.as_str().map(String::from),
            kind: kind.into(),
            fingerprint: fingerprint.into(),
            choice,
            key: key.into(),
            position: observation
                .blocked
                .as_ref()
                .and_then(|blocked| adapter.dialog_position(&frame, blocked.options.len())),
            process: root,
            pane: unit
                .pane
                .clone()
                .ok_or_else(|| error("not_running", "pane unavailable"))?,
            confirmed: false,
            created_at: now(),
        };
        #[cfg(debug_assertions)]
        move_fault::before_intent(service, &step).await?;
        if move_trust.is_some()
            && last.is_none()
            && tokio::time::Instant::now() >= started + Duration::from_secs(10)
        {
            return Err(error(
                "dialog_unconfirmed",
                "destination trust reservation deadline expired before any key intent; no key was sent",
            ));
        }
        let result = delivery::request(
            &service.writer,
            Request::Control(controls::Request::Intent(Box::new(step))),
        )
        .await;
        let result = match result {
            Err(storage::Error::RevisionChanged) if move_trust.is_some() && last.is_none() => {
                let remaining = (started + Duration::from_secs(10))
                    .saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    return Err(error(
                        "dialog_unconfirmed",
                        "destination trust reservation deadline expired before any key intent; no key was sent",
                    ));
                }
                drop(guard.take());
                tokio::time::sleep(remaining.min(Duration::from_millis(100))).await;
                continue;
            }
            result => result.map_err(storage_error)?,
        };
        let Reply::Result(saved) = result else {
            return Err(error("internal", "key intent reply"));
        };
        keys += 1;
        let step: controls::Step =
            serde_json::from_value(saved).map_err(|_| error("internal", "invalid key intent"))?;
        if move_trust.is_some()
            && !matches!(
                request(
                    service,
                    Request::Control(controls::Request::Current(step.id.clone()))
                )
                .await?,
                Reply::Updated(true)
            )
        {
            return Err(error(
                "dialog_unconfirmed",
                "destination trust intent was superseded",
            ));
        }
        let server = super::super::session_cmds::server(service, &unit).await?;
        let saved = step.clone();
        let name = unit.name.clone();
        let expected = fingerprint.to_owned();
        let kind = kind.to_owned();
        let journal = move_trust.map(|trust| service.home.join("moves").join(&trust.key.move_id));
        let sent = tokio::task::spawn_blocking(move || {
            use airship_engine::host::tmux::Error::GateClosed;
            let Ok(process) = saved.process.managed() else {
                return KeySent::Unknown;
            };
            let Ok(owned) = server.own(&saved.pane, &name, &saved.fence.launch, process.process)
            else {
                return KeySent::Unknown;
            };
            let outcome = server.send_key(&owned, &saved.key, || {
                let frame = server.read().capture_screen(&saved.pane, false)?;
                let mut observed = observation.clone();
                adapter.delivery_screen(&frame, &mut observed, now() as i64);
                if let Some(trust) = &saved.move_trust
                    && (journal.as_ref().is_none_or(|journal| {
                        airship_engine::moves::landing::created(&trust.directory, journal).ok()
                            != Some(true)
                    }) || adapter.move_trust_choice(&frame, &trust.directory) != saved.choice)
                {
                    return Err(GateClosed);
                }
                if kind == "dialog"
                    && (observed
                        .blocked
                        .as_ref()
                        .is_none_or(|blocked| blocked.fingerprint != expected)
                        || adapter.dialog_key(&frame, saved.choice.unwrap_or(0))
                            != Some(saved.key.as_str()))
                {
                    return Err(GateClosed);
                }
                if kind == "interrupt"
                    && (observed.blocked.is_some() || observed.turn_active == Some(false))
                {
                    return Err(GateClosed);
                }
                Ok(())
            });
            match outcome {
                Ok(()) => KeySent::Yes,
                Err(GateClosed) => KeySent::No,
                Err(_) => KeySent::Unknown,
            }
        })
        .await
        .unwrap_or(KeySent::Unknown);
        if sent == KeySent::No && step.kind == "dialog" && step.move_trust.is_none() {
            request(
                service,
                Request::Control(controls::Request::Unsent(step.id.clone())),
            )
            .await?;
            return Err(unsent());
        }
        drop(guard.take());
        if step.key == "Enter" || step.key == "Escape" {
            let until = if step.key == "Escape" {
                started + Duration::from_secs(10)
            } else {
                tokio::time::Instant::now() + answer_wait(&step)
            };
            let mut seen = None;
            let closed = closes_before(
                until,
                || control_frame_scoped(service, &unit, move_trust),
                |(_, frame, observed, _)| {
                    if step.kind == "dialog" {
                        answered(&step, sent, observed.blocked.as_ref(), &mut seen)
                    } else {
                        observed.blocked.is_none()
                            && (observed.turn_active == Some(false)
                                || adapter.interrupt_complete(&frame))
                    }
                },
            )
            .await?;
            if closed {
                if !confirm_control(service, &step).await? {
                    return Err(error(
                        if step.kind == "dialog" {
                            "dialog_unconfirmed"
                        } else {
                            "interrupt_timeout"
                        },
                        "control receipt was superseded",
                    ));
                }
                return Ok(
                    json!({"unit":unit.name,"result":if step.kind=="dialog"{"chosen"}else{"interrupted"},"chose":choice,"cleared":true}),
                );
            }
            return Err(error(
                if step.kind == "dialog" {
                    "dialog_unconfirmed"
                } else {
                    "interrupt_timeout"
                },
                if step.kind == "dialog" && sent == KeySent::Yes {
                    "The answer was sent, but the dialog is still open; inspect Terminal"
                } else {
                    "key outcome unknown; inspect Terminal"
                },
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        last = Some(step);
    }
    Err(error(
        "dialog_unconfirmed",
        "navigation bound reached; inspect Terminal",
    ))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum KeySent {
    Yes,
    No,
    Unknown,
}

fn unsent() -> ErrorRecord {
    let mut failure = error(
        "dialog_changed",
        "The dialog changed first. The answer was not submitted.",
    );
    failure.details = json!({"outcome":"not_attempted"});
    failure
}

fn answer_wait(step: &delivery::controls::Step) -> Duration {
    Duration::from_secs(if step.startup_trust && step.move_trust.is_none() {
        delivery::controls::STARTUP_HOLD - 2
    } else {
        3
    })
}

fn answered(
    step: &delivery::controls::Step,
    sent: KeySent,
    blocked: Option<&airship_engine::runtimes::Blocked>,
    seen: &mut Option<Option<String>>,
) -> bool {
    let shown = blocked.map(|blocked| blocked.fingerprint.clone());
    let steady = seen.as_ref() == Some(&shown);
    let startup = step.startup_trust && step.move_trust.is_none();
    let gone = match &shown {
        None => !startup || steady,
        Some(next) => startup && steady && sent == KeySent::Yes && *next != step.fingerprint,
    };
    *seen = Some(shown);
    gone
}

async fn closes_before<T, F: Future<Output = Result<T, ErrorRecord>>>(
    until: tokio::time::Instant,
    mut look: impl FnMut() -> F,
    mut done: impl FnMut(T) -> bool,
) -> Result<bool, ErrorRecord> {
    while tokio::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if done(Box::pin(look()).await?) {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn confirm_control(
    service: &Service,
    step: &delivery::controls::Step,
) -> Result<bool, ErrorRecord> {
    match request(
        service,
        Request::Control(delivery::controls::Request::Confirm {
            id: step.id.clone(),
            fence: step.fence.clone(),
        }),
    )
    .await?
    {
        Reply::Updated(confirmed) => Ok(confirmed),
        _ => Err(error("internal", "control confirmation reply")),
    }
}

pub(super) async fn interrupt_fingerprint(
    service: &Service,
    unit: &Unit,
    projection: &Projection,
) -> Result<String, ErrorRecord> {
    if let Some(id) = projection.data["turn_id"].as_str() {
        return Ok(id.to_owned());
    }
    let Reply::Result(token) = request(service, Request::TurnToken(unit.id.clone())).await? else {
        return Err(error("internal", "interrupt turn token reply"));
    };
    if !token.is_null() {
        return delivery::interrupt_fingerprint(
            &unit.launch_id,
            unit.session_id.as_deref(),
            None,
            &token,
        )
        .map_err(storage_error);
    }
    let airship_engine::observations::Reply::Events(events) =
        airship_engine::observations::request(
            &service.writer,
            airship_engine::observations::Request::Events {
                unit: unit.id.clone(),
                launch: unit.launch_id.clone(),
            },
        )
        .await
        .map_err(storage_error)?
    else {
        return Err(error("internal", "interrupt turn identity reply"));
    };
    let user = events
        .iter()
        .rev()
        .find(|event| event["kind"] == "user")
        .map(|event| &event["id"]);
    delivery::interrupt_fingerprint(
        &unit.launch_id,
        unit.session_id.as_deref(),
        user,
        &projection.data["submitted_at"],
    )
    .map_err(storage_error)
}

async fn new_interrupt_turn(
    service: &Service,
    unit: &Unit,
    prior: &delivery::controls::Step,
) -> Result<bool, ErrorRecord> {
    let Reply::Result(token) = request(service, Request::TurnToken(unit.id.clone())).await? else {
        return Err(error("internal", "interrupt turn token reply"));
    };
    if (prior.turn_token.is_some() || prior.source.is_some())
        && prior.turn_token.as_deref() != token.as_str()
        && token.is_string()
    {
        return Ok(true);
    }
    let projection = observations::projection(service, unit).await?;
    let (Some(saved), Some(current), Some(session)) =
        (&prior.source, source(&projection), unit.session_id.clone())
    else {
        return Ok(false);
    };
    if current.path != saved.path
        || current.device != saved.device
        || current.inode != saved.inode
        || current.offset <= saved.offset
    {
        return Ok(false);
    }
    let adapter = adapter(service, unit)?;
    let baseline = saved.clone();
    let events = tokio::task::spawn_blocking(move || adapter.receipt_events(&baseline, &session))
        .await
        .map_err(|_| error("internal", "interrupt turn evidence reader failed"))?
        .map_err(|_| error("not_running", "interrupt turn source unavailable"))?;
    Ok(events.events.iter().any(|entry| {
        entry.event.kind == "user"
            && !entry.event.truncated
            && entry.source.offset >= saved.offset
            && entry.event.ts > prior.created_at as f64
    }))
}

#[cfg(test)]
#[path = "startup_answer_tests.rs"]
mod startup_answer_tests;
