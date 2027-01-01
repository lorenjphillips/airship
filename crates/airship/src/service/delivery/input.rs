use super::*;

const TYPING: usize = 4;

pub(in crate::service) struct Inputs(tokio::sync::Semaphore);

impl Default for Inputs {
    fn default() -> Self {
        Self(tokio::sync::Semaphore::new(TYPING))
    }
}

impl Inputs {
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, ErrorRecord> {
        let stopped = || error("internal", "input worker stopped");
        let _permit = self.0.acquire().await.map_err(|_| stopped())?;
        tokio::task::spawn_blocking(work)
            .await
            .map_err(|_| stopped())
    }
}

pub(in crate::service) async fn input(
    service: &Service,
    unit: &Unit,
    projection: &Projection,
    attempt: &Attempt,
) -> Result<Option<String>, ErrorRecord> {
    input_from(service, unit, projection, attempt, false).await
}

pub(super) async fn submit_leftover(
    service: &Service,
    unit: &Unit,
    projection: &Projection,
    during_turn: bool,
) -> Result<(), ErrorRecord> {
    let queue = queue(service, &unit.id).await?;
    let Some(attempt) = attempts(service, &unit.id)
        .await?
        .into_iter()
        .rfind(|attempt| {
            attempt.pasted_only()
                && (!during_turn || attempt.turn.is_some())
                && queue.messages.iter().any(|message| {
                    Some(&message.id) == attempt.message.as_ref()
                        && message.status == "delivery_unknown"
                })
        })
    else {
        return Ok(());
    };
    input_from(service, unit, projection, &attempt, true)
        .await
        .map(|_| ())
}

async fn input_from(
    service: &Service,
    unit: &Unit,
    projection: &Projection,
    attempt: &Attempt,
    resume: bool,
) -> Result<Option<String>, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let prerequisites = async {
        Ok::<_, ErrorRecord>((
            super::super::session_cmds::server(service, unit).await?,
            adapter(service, unit)?,
        ))
    }
    .await;
    let (server, adapter) = match prerequisites {
        Ok(ready) => ready,
        Err(failure) => {
            request(
                service,
                Request::NoInputEffect {
                    attempt: attempt.id.clone(),
                    reason: "Native input server or adapter unavailable".into(),
                },
            )
            .await?;
            return Err(failure);
        }
    };
    let saved = unit.clone();
    let proof = attempt.clone();
    let draft = attempt.channel == "draft";
    let writer = service.writer.clone();
    let admitted_projection = projection.clone();
    let effect_gate = context.gate.clone();
    let inspection_retry = context.observers.retrying.clone();
    let fault_home = service.home.clone();
    let result = context.inputs.run(move || -> Result<bool, ErrorRecord> {
        use airship_engine::host::tmux::Error::GateClosed;
        use airship_engine::observations::{Reply as ObservationReply, Request as ObservationRequest};
        let refused = |reason: &str| error("not_submitted", reason);
        let process = proof.process.managed().map_err(storage_error)?.process;
        let owned = server.own(&proof.pane, &saved.name, &proof.fence.launch, process.clone())
            .map_err(|_| refused("Input pane or process ownership changed"))?;
        let during_turn = std::cell::Cell::new(false);
        let check = |pasted: bool| -> Result<RenderProbe, ErrorRecord> {
            server.verify(&owned).map_err(|_| refused("Input pane or process ownership changed"))?;
            let storage::DbReply::Delivery(Reply::Attempt(Some(active))) = writer.submit_blocking(
                storage::DbRequest::Delivery(Request::InputAttempt(proof.id.clone())))
                .map_err(|_| refused("Input attempt authority could not be revalidated"))? else {
                    return Err(refused("Input attempt, policy or conversation ownership changed"));
                };
            if active.pane != proof.pane || active.runtime != proof.runtime
                || active.socket != proof.socket || active.text != proof.text
                || active.process.managed().map_err(storage_error)?.process != process {
                return Err(refused("Input attempt identity changed"));
            }
            if let Some(source) = &active.source
                && !std::fs::metadata(&source.path).is_ok_and(|metadata| metadata.is_file() && metadata.dev() == source.device && metadata.ino() == source.inode && metadata.len() >= source.offset) {
                return Err(refused("Native input source changed or became unavailable"));
            }
            if proof.message.is_some() && proof.turn != Some(delivery::Turn::Open) {
                let storage::DbReply::Delivery(Reply::Decisions(decisions)) = writer.submit_blocking(
                    storage::DbRequest::Delivery(Request::Decisions)).map_err(|_| refused("Input decision ownership could not be revalidated"))? else {
                        return Err(refused("Input decision ownership unavailable"));
                    };
                if decisions.iter().any(|decision| decision.status == "answered" && !decision.delivered
                    && matches!(&decision.input.asker, Asker::Unit { unit } if unit == &proof.fence.unit)) {
                    return Err(refused("A pending decision superseded this input"));
                }
            }
            let storage::DbReply::Observations(ObservationReply::Projection(Some(mut latest))) = writer.submit_blocking(
                storage::DbRequest::Observations(ObservationRequest::Read(proof.fence.unit.clone()))).map_err(|_| refused("Input observation could not be revalidated"))? else {
                    return Err(refused("Input observation unavailable"));
                };
            if latest.fence.launch != active.fence.launch { return Err(refused("Input observation launch changed")); }
            let observation_pending = latest.data["input_unavailable"] == true
                || inspection_retry.lock().map_err(|_| refused("Input inspection state unavailable"))?
                    .contains(&active.fence.launch);
            let mut source_pending = None;
            if active.first_input && admitted_projection.data["first_input_ready"] == true {
                if latest.data["input_error"].is_string() {
                    return Err(refused("Native input source validation failed"));
                }
                if latest.data["history_seen"] == true {
                    return Err(refused("Native input source acquired history before submit"));
                }
                source_pending = if latest.data["continuation"] == true {
                    Some("native source discovery is continuing")
                } else if latest.data["source_present"] == true && latest.data["reconciliation"] == true {
                    Some("current native source requires reconciliation")
                } else if latest.data["source_present"] == true && latest.data["complete"] != true {
                    Some("current native source observation is incomplete")
                } else { None };
                let native_state = latest.data["state"].as_str().unwrap_or_default().to_owned();
                let live_observation = latest.data["observation"].clone();
                latest = admitted_projection.clone();
                if matches!(native_state.as_str(), "working" | "compacting" | "ended" | "waiting") {
                    latest.data["observation"] = live_observation;
                    latest.data["first_input_ready"] = json!(false);
                }
                latest.fence.session = active.fence.session.clone();
                latest.data["observation"]["session_id"] = json!(active.fence.session);
            } else if latest.fence.session != active.fence.session {
                return Err(refused("Input observation session changed"));
            }
            let mut current = saved.clone();
            current.session_id = active.fence.session.clone();
            let mut frame = server.read().capture_screen(&proof.pane, true)
                .map_err(|_| refused("Native input screen capture failed"))?;
            let mut observed: Observation = serde_json::from_value(latest.data["observation"].clone())
                .map_err(|_| refused("Input observation is invalid"))?;
            adapter.delivery_screen(&frame, &mut observed, now() as i64);
            if observed.blocked.is_some() { return Err(refused("Input stopped because a native dialog opened")); }
            let mut rendered = !pasted;
            if pasted {
                if resume && !adapter.composer_holds_only(&frame, &proof.text) {
                    return Err(refused("Input box text is not provably this message"));
                }
                if resume && !active.source.as_ref()
                    .is_some_and(|source| adapter.proves_no_user_input(source).unwrap_or(false)) {
                    return Err(refused("The transcript does not prove this message is still unsent"));
                }
                match adapter.input_render(&frame, &proof.text) {
                    airship_engine::runtimes::InputRender::Ready(clean) => { frame = clean; rendered = true; }
                    airship_engine::runtimes::InputRender::Pending(clean) => { frame = clean; }
                    airship_engine::runtimes::InputRender::Mismatch => {
                        return Ok(RenderProbe::Mismatch(adapter.input_render_mismatch(&frame, &proof.text)));
                    }
                }
                adapter.delivery_screen(&frame, &mut observed, now() as i64);
                observed.draft.clear();
            }
            if observation_pending {
                super::super::observations::fault::checked(&fault_home, &saved.id)?;
                return Ok(RenderProbe::ObservationPending);
            }
            if let Some(reason) = source_pending {
                return Ok(RenderProbe::Pending(reason.into()));
            }
            let gate = input_gate(adapter, &current, latest, &observed, &frame, true);
            during_turn.set(gate.open_during_turn() && proof.turn.is_some());
            if !gate.reason.is_empty() && !during_turn.get() {
                if pasted && matches!(gate.reason.as_str(), "busy" | "starting") {
                    Ok(RenderProbe::Pending(gate.detail.into()))
                } else {
                    Err(refused(gate.detail))
                }
            } else if rendered {
                Ok(RenderProbe::Ready)
            } else {
                Ok(RenderProbe::Pending("waiting for complete composer text".into()))
            }
        };
        let failure = std::cell::RefCell::new(None);
        let remember = |result: Result<(), ErrorRecord>| result.map_err(|reason| {
            *failure.borrow_mut() = Some(reason);
            GateClosed
        });
        let until = std::time::Instant::now() + std::time::Duration::from_secs(if resume { 2 } else { 30 });
        super::super::observations::fault::wait(&fault_home, &saved.id, "before")?;
        let before_paste = || check(false).and_then(|probe| match probe {
            RenderProbe::Pending(reason) => Err(refused(&format!("Native input is waiting before paste: {reason}"))),
            RenderProbe::Mismatch(_) => Err(refused("Native composer changed before paste")),
            probe => Ok(probe),
        });
        loop {
            if resume { break; }
            wait_for_paste_render(until.saturating_duration_since(std::time::Instant::now()), before_paste)?;
            let _effect = effect_gate.blocking_lock();
            let retry = std::cell::Cell::new(false);
            let pasted = server.send_literal_attempt(&owned, &proof.text, || remember(before_paste().and_then(|probe| {
                if std::time::Instant::now() >= until {
                    return Err(refused("Input render deadline expired before paste"));
                }
                match probe {
                    RenderProbe::Ready => Ok(()),
                    RenderProbe::ObservationPending => {
                        retry.set(true);
                        Err(refused("Native input source observation is pending"))
                    }
                    RenderProbe::Pending(reason) => Err(refused(&format!("Native input is waiting before paste: {reason}"))),
                    RenderProbe::Mismatch(_) => Err(refused("Native composer changed before paste")),
                }
            })), || remember(match writer.submit_blocking(storage::DbRequest::Delivery(Request::PasteIntent(proof.id.clone()))) {
                Ok(storage::DbReply::Delivery(Reply::Updated(true))) => Ok(()),
                _ => Err(refused("Paste intent refused changed input ownership")),
            }));
            if retry.get() {
                failure.borrow_mut().take();
                continue;
            }
            pasted.map_err(|_| failure.borrow_mut().take().unwrap_or_else(|| refused("Native paste outcome is unknown")))?;
            break;
        }
        let pasted_at = std::time::Instant::now();
        super::super::observations::fault::wait(&fault_home, &saved.id, "after")?;
        loop {
            wait_for_paste_render(until.saturating_duration_since(std::time::Instant::now()), || check(true))?;
            if !draft {
                let pause = std::time::Duration::from_millis(50).saturating_sub(pasted_at.elapsed());
                if !pause.is_zero() { std::thread::sleep(pause); }
            }
            let _effect = effect_gate.blocking_lock();
            if std::time::Instant::now() >= until {
                return Err(refused("Input render deadline expired while waiting for final ownership check"));
            }
            if !matches!(check(true)?, RenderProbe::Ready) { continue; }
            let held = during_turn.get();
            if !draft {
                let key = adapter.turn_input().filter(|_| held).map_or("Enter", |input| input.key);
                let submit = if held { Request::HoldIntent } else { Request::SubmitIntent };
                server.send_key_attempt(&owned, key, || remember(
                    if std::time::Instant::now() < until { Ok(()) }
                    else { Err(refused("Input render deadline expired before Enter")) }
                ), || remember(match writer.submit_blocking(storage::DbRequest::Delivery(submit(proof.id.clone()))) {
                    Ok(storage::DbReply::Delivery(Reply::Updated(true))) => Ok(()),
                    _ => Err(refused("Submit intent refused changed input ownership")),
                })).map_err(|_| failure.borrow_mut().take().unwrap_or_else(|| refused("Native Enter outcome is unknown")))?;
                if proof.message.is_some() {
                    writer.submit_blocking(storage::DbRequest::Delivery(Request::Submitted(proof.id.clone())))
                        .map_err(storage_error)?;
                }
            }
            return Ok(held);
        }
    }).await;
    let failed = !matches!(result, Ok(Ok(_)));
    if matches!(result, Ok(Ok(true))) || failed && resume {
        return Ok(None);
    }
    if failed {
        let reason = match &result {
            Ok(Err(failure)) if failure.code == "not_submitted" => failure.message.clone(),
            _ => "Input worker stopped before any native paste request".into(),
        };
        let release = Request::NoInputEffect {
            attempt: attempt.id.clone(),
            reason: reason.clone(),
        };
        if matches!(request(service, release).await?, Reply::Updated(true)) {
            return Ok(Some(reason));
        }
    }
    if failed
        && let Some(active) = attempts(service, &unit.id)
            .await?
            .into_iter()
            .find(|active| active.id == attempt.id)
        && !active.submit_intended
    {
        request(
            service,
            Request::ReceiptIssue {
                attempt: attempt.id.clone(),
                reason: match &result {
                    Ok(Err(failure)) => format!("{}; native receipt attribution is closed", failure.message),
                    _ => "Input worker stopped before the submit boundary; native receipt attribution is closed".into(),
                },
                terminal: true,
            },
        )
        .await?;
    }
    if draft
        && matches!(result, Ok(Ok(_)))
        && let Reply::Attempt(Some(active)) =
            request(service, Request::InputAttempt(attempt.id.clone())).await?
    {
        request(
            service,
            Request::ConfirmDraft {
                attempt: attempt.id.clone(),
                fence: active.fence,
                text: active.text,
            },
        )
        .await?;
    }
    if !draft && attempt.message.is_some() {
        let reason = if failed {
            match &result {
                Ok(Err(failure)) => failure.message.clone(),
                _ => "Input worker stopped before native receipt confirmation".into(),
            }
        } else {
            match await_receipt(service, unit, attempt).await {
                Ok(()) => "Native receipt observation deadline expired".into(),
                Err(failure) => failure.message,
            }
        };
        request(
            service,
            Request::InputUncertain {
                attempt: attempt.id.clone(),
                reason,
            },
        )
        .await?;
    }
    Ok(None)
}

async fn await_receipt(
    service: &Service,
    unit: &Unit,
    attempt: &Attempt,
) -> Result<(), ErrorRecord> {
    let until = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let current = find_unit(service, &unit.id).await?;
        if current.closed.is_some()
            || current.launch_id != unit.launch_id
            || current.conversation_revision != unit.conversation_revision
        {
            return Err(error(
                "not_submitted",
                "Input conversation changed before receipt confirmation",
            ));
        }
        observations::request_input_observation(service, &current)?;
        reconcile(service, &current).await?;
        if attempts(service, &unit.id)
            .await?
            .iter()
            .all(|active| active.id != attempt.id || active.receipt_closed)
            || tokio::time::Instant::now() >= until
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_waiting_for_the_unit_lock_leave_threads_for_its_holder()
    -> Result<(), Box<dyn std::error::Error>> {
        let runtime = crate::client::runtime().map_err(|failure| failure.message)?;
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let inputs = Arc::new(Inputs::default());
        let outcome = runtime.block_on(async {
            let held = gate.clone().lock_owned().await;
            let (started, mut running) = tokio::sync::mpsc::unbounded_channel();
            let waiting: Vec<_> = (0..32)
                .map(|_| {
                    let (gate, inputs, started) = (gate.clone(), inputs.clone(), started.clone());
                    tokio::spawn(async move {
                        inputs
                            .run(move || {
                                let _ = started.send(());
                                drop(gate.blocking_lock());
                            })
                            .await
                    })
                })
                .collect();
            drop(started);
            for _ in 0..TYPING {
                running.recv().await.ok_or("input worker stopped")?;
            }
            let holder = tokio::time::timeout(
                crate::service::tests::HANG_GUARD,
                tokio::task::spawn_blocking(|| ()),
            )
            .await;
            drop(held);
            for message in waiting {
                message.await?.map_err(|failure| failure.message)?;
            }
            holder??;
            Ok::<_, Box<dyn std::error::Error>>(())
        });
        runtime.shutdown_background();
        outcome
    }
}
