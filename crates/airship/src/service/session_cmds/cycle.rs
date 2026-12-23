use super::*;
use airship_engine::{delivery as queued, framework::Framework};
use session_ops::Transition;

const CLEAR_CONFIRM_SECONDS: u64 = 60;
const ADMISSION_SECONDS: u64 = 30;
const REMOVED: &str = "The refresh message was removed from the queue, so Airship stopped.";
const REPLACED: &str = "The conversation changed during the refresh, so Airship stopped and sent nothing more. The handoff file is unchanged.";
const UNCONFIRMED: &str = "Airship sent the clear but could not confirm the new conversation, so it did not send the resume text. Check Terminal, then ask the session to continue from its handoff file.";

pub(super) async fn transition(
    service: &Service,
    unit: &engine_units::Unit,
    current: &session_ops::Cycle,
    next: Transition,
) -> Result<(), ErrorRecord> {
    let next = Transition {
        unit: unit.id.clone(),
        launch: unit.launch_id.clone(),
        expected: Some(format!("{}:{}", current.id, current.phase)),
        ..next
    };
    session_ops::request(&service.writer, Request::Refresh(Box::new(next)))
        .await
        .map_err(failure)?;
    Ok(())
}

pub(super) async fn refresh_pass(
    service: &Service,
    unit: &engine_units::Unit,
) -> Result<(), ErrorRecord> {
    let mut unit = unit.clone();
    for _ in 0..4 {
        let Some(cycle) = state(service, &unit.id).await?.refresh else {
            return Ok(());
        };
        let step = Step {
            framework: framework_for(service, &unit)?,
            service,
            unit: &unit,
            cycle,
        };
        if !boxed(|| step.run()).await? {
            return Ok(());
        }
        unit = super::unit(service, &unit.id).await?;
    }
    Ok(())
}

struct Step<'a> {
    service: &'a Service,
    unit: &'a engine_units::Unit,
    framework: Framework,
    cycle: session_ops::Cycle,
}

impl Step<'_> {
    async fn run(&self) -> Result<bool, ErrorRecord> {
        let cycle = &self.cycle;
        if cycle.launch != self.unit.launch_id {
            return self
                .stop("The session restarted before the refresh finished.")
                .await;
        }
        let expired = now()
            > cycle
                .started
                .max(cycle.sent_at)
                .saturating_add(self.setting("clear_timeout_s", 900));
        if let Some(phase) = cycle.phase.strip_suffix("_intent") {
            return match self.recover(phase).await {
                Err(_) if expired => self.expire(phase).await,
                recovered => recovered,
            };
        }
        let queue = self.queue().await?;
        let message = cycle.operation.as_ref().and_then(|operation| {
            queue
                .messages
                .iter()
                .find(|message| &message.operation == operation)
        });
        if cycle.phase == "clearing" {
            return self.cleared(message).await;
        }
        if self.replaced() {
            return self.stop(REPLACED).await;
        }
        let delivered = match message {
            Some(message) => message.status == "delivered",
            None if cycle.operation.is_some() => return self.stop(REMOVED).await,
            None => true,
        };
        if delivered && cycle.phase == "resuming" {
            return self.finish(None, self.setting("cooldown_s", 600)).await;
        }
        if expired {
            return self.expire(&cycle.phase).await;
        }
        if delivered {
            return self.clear_when_ready(&queue).await;
        }
        if let Some(message) = message.filter(|message| message.status == "pending") {
            delivery::run_job(self.service, &message.operation).await?;
        }
        Ok(false)
    }

    async fn clear_when_ready(&self, queue: &queued::Queue) -> Result<bool, ErrorRecord> {
        let (reason, projection) = delivery::gate(self.service, self.unit).await?;
        if !reason.is_empty()
            || queue
                .next_message(self.unit.conversation_revision)
                .is_some()
        {
            return Ok(false);
        }
        let path = Path::new(&self.cycle.handoff);
        let written = std::fs::metadata(path)
            .ok()
            .filter(|metadata| {
                metadata.is_file() && handoff_stamp(path) != self.cycle.handoff_before
            })
            .and_then(|metadata| u64::try_from(metadata.mtime()).ok())
            .filter(|written| *written >= self.cycle.started);
        let taken = queue
            .messages
            .iter()
            .filter(|message| {
                Some(&message.operation) != self.cycle.operation.as_ref()
                    && message.session_id == self.unit.session_id
            })
            .filter_map(|message| message.delivered_at);
        let submitted = projection.data["submitted_at"]
            .as_u64()
            .into_iter()
            .chain(taken)
            .max()
            .unwrap_or(0);
        if written.is_none_or(|written| written < submitted) {
            if self.cycle.asks >= self.setting("max_asks", 2) {
                return self
                    .stop(if written.is_some() {
                        "New input kept arriving after the handoff was written, so Airship did not clear the conversation."
                    } else {
                        "The handoff file was not written, so Airship did not clear the conversation."
                    })
                    .await;
            }
            return self.send("handoff").await;
        }
        if refresh_busy(self.service, self.unit, &self.framework).await? {
            return Ok(false);
        }
        self.send("clearing").await
    }

    async fn cleared(&self, message: Option<&queued::Message>) -> Result<bool, ErrorRecord> {
        let Some(message) = message else {
            return self.stop(REMOVED).await;
        };
        if self.replaced() {
            let confirmed = message
                .control_receipt
                .as_ref()
                .is_some_and(|receipt| self.unit.session_id.as_ref() == Some(&receipt.session_id));
            return if confirmed {
                self.send("resuming").await
            } else {
                self.stop(UNCONFIRMED).await
            };
        }
        match message.status.as_str() {
            "pending" => self.recheck_handoff().await,
            "delivery_unknown"
                if now() > self.cycle.sent_at.saturating_add(CLEAR_CONFIRM_SECONDS) =>
            {
                self.stop(UNCONFIRMED).await
            }
            _ => Ok(false),
        }
    }

    async fn recheck_handoff(&self) -> Result<bool, ErrorRecord> {
        let next = session_ops::Cycle {
            phase: "handoff".into(),
            operation: None,
            sent_at: 0,
            ..self.cycle.clone()
        };
        self.record(&self.cycle, next).await?;
        Ok(false)
    }

    async fn recover(&self, phase: &str) -> Result<bool, ErrorRecord> {
        if self.cycle.sends == 0 && now() < self.cycle.started.saturating_add(ADMISSION_SECONDS) {
            return Ok(false);
        }
        let submitted = session_ops::request(
            &self.service.writer,
            Request::Submitted(send_key(&self.cycle, phase)),
        )
        .await
        .map_err(failure)?;
        let Reply::Submitted(submitted) = submitted else {
            return Err(error("internal", "refresh submission unavailable"));
        };
        if submitted.is_some() {
            let next = session_ops::Cycle {
                phase: phase.into(),
                operation: submitted,
                ..self.cycle.clone()
            };
            self.record(&self.cycle, next).await?;
            return Ok(true);
        }
        if phase == "clearing" {
            return self.recheck_handoff().await;
        }
        if self.replaced() {
            return self.stop(REPLACED).await;
        }
        self.submit(phase, &self.cycle).await
    }

    async fn send(&self, phase: &str) -> Result<bool, ErrorRecord> {
        let mut intent = session_ops::Cycle {
            phase: format!("{phase}_intent"),
            session: self.unit.session_id.clone(),
            operation: None,
            sends: self.cycle.sends + 1,
            sent_at: now(),
            ..self.cycle.clone()
        };
        if phase == "handoff" {
            intent.asks += 1;
            intent.started = intent.sent_at;
            intent.handoff_before = handoff_stamp(Path::new(&intent.handoff));
        }
        self.record(&self.cycle, intent.clone()).await?;
        self.submit(phase, &intent).await
    }

    async fn submit(&self, phase: &str, intent: &session_ops::Cycle) -> Result<bool, ErrorRecord> {
        let text = |kind| {
            refresh_text(
                self.service,
                self.unit,
                &self.framework,
                kind,
                &intent.handoff,
            )
        };
        let text = match phase {
            "clearing" => self
                .service
                .units
                .as_ref()
                .and_then(|context| context.read_adapters.get(&self.unit.spec.runtime))
                .and_then(|adapter| adapter.clear_input())
                .ok_or_else(|| error("no_refresh_cap", "runtime has no clear operation"))?
                .to_owned(),
            "resuming" => text("resume").await?,
            _ => text("request").await?,
        };
        let mut send = send_invocation(self.unit, &text, true);
        send.arguments
            .insert("launch_id".into(), json!(self.unit.launch_id));
        send.arguments.insert(
            "conversation_revision".into(),
            json!(self.unit.conversation_revision.to_string()),
        );
        let key = airship_protocol::ipc::RequestKey {
            random: send_key(intent, phase),
            issued_at: now(),
        };
        let mut caller = service_caller(self.service)?;
        let (_, receipt) = delivery::dispatch(self.service, &mut caller, &send, Some(key)).await?;
        let operation = receipt
            .and_then(|receipt| receipt.delivery)
            .ok_or_else(|| error("internal", "refresh delivery receipt unavailable"))?;
        let next = session_ops::Cycle {
            phase: phase.into(),
            operation: Some(operation.clone()),
            ..intent.clone()
        };
        self.record(intent, next).await?;
        delivery::run_job(self.service, &operation).await?;
        Ok(phase != "handoff")
    }

    async fn record(
        &self,
        current: &session_ops::Cycle,
        next: session_ops::Cycle,
    ) -> Result<(), ErrorRecord> {
        let next = Transition {
            cycle: Some(next),
            ..Default::default()
        };
        transition(self.service, self.unit, current, next).await
    }

    async fn stop(&self, reason: &str) -> Result<bool, ErrorRecord> {
        self.finish(Some(reason), self.setting("giveup_cooldown_s", 1800))
            .await
    }

    async fn expire(&self, phase: &str) -> Result<bool, ErrorRecord> {
        self.stop(if phase == "resuming" {
            "The conversation was cleared, but Airship could not confirm that the resume text arrived. Check Terminal, then ask the session to continue from its handoff file."
        } else {
            "The handoff was not finished in time, so Airship did not clear the conversation."
        })
        .await
    }

    async fn finish(&self, reason: Option<&str>, cooldown: u64) -> Result<bool, ErrorRecord> {
        let next = Transition {
            cooldown_until: now().saturating_add(cooldown),
            failure: reason.map(String::from),
            ..Default::default()
        };
        transition(self.service, self.unit, &self.cycle, next).await?;
        Ok(false)
    }

    async fn queue(&self) -> Result<queued::Queue, ErrorRecord> {
        let read = queued::Request::Queue(self.unit.id.clone());
        match queued::request(&self.service.writer, read)
            .await
            .map_err(storage_error)?
        {
            queued::Reply::Queue(queue) => Ok(queue),
            _ => Err(error("internal", "refresh queue unavailable")),
        }
    }

    fn replaced(&self) -> bool {
        self.cycle.session.is_some() && self.unit.session_id != self.cycle.session
    }

    fn setting(&self, key: &str, fallback: u64) -> u64 {
        self.framework.document["refresh"][key]
            .as_u64()
            .unwrap_or(fallback)
    }
}

fn send_key(cycle: &session_ops::Cycle, phase: &str) -> String {
    let step = match cycle.sends {
        0 => phase.to_owned(),
        sends => format!("{phase}:{sends}"),
    };
    session_key(&cycle.id, &step)
}
