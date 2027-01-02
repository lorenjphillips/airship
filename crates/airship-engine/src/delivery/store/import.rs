use super::*;

fn operation(tx: &Transaction<'_>, id: &str, action: &Action, created: u64) -> Result<()> {
    let payload = serde_json::to_vec(action)?;
    tx.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) SELECT generation,?1,?1,?2,'migration',?3,?4,'migration_import','succeeded','confirmed',1,'{}',?2,?2,policy_revision FROM meta WHERE singleton=1",params![id,integer(created)?,hash(&payload),payload])?;
    tx.execute(
        "INSERT INTO delivery_jobs VALUES(?1,?2,1)",
        params![id, serde_json::to_string(action)?],
    )?;
    Ok(())
}

pub(crate) fn arm_answer(
    tx: &Transaction<'_>,
    operation_id: &str,
    id: String,
    text: Option<String>,
    created: u64,
) -> Result<()> {
    operation(
        tx,
        operation_id,
        &Action::Answer {
            id,
            text,
            accept: false,
            choose: None,
        },
        created,
    )
}

pub(crate) fn import(tx: &Transaction<'_>, queues: &[Queue], decisions: &[Decision]) -> Result<()> {
    for queue in queues {
        require_unit(tx, &queue.unit)?;
        for message in &queue.messages {
            if !matches!(message.status.as_str(), "pending" | "delivered") {
                return Err(Error::MigrationRequired);
            }
            operation(
                tx,
                &message.operation,
                &Action::Send {
                    unit: queue.unit.clone(),
                    launch: None,
                    conversation_revision: None,
                    text: message.text.clone(),
                    attachments: message.attachments.clone(),
                    draft: message.draft,
                },
                message.created_at,
            )?;
        }
        tx.execute(
            "INSERT INTO delivery_queues VALUES(?1,?2,?3)",
            params![
                queue.unit,
                integer(queue.revision)?,
                serde_json::to_string(queue)?
            ],
        )?;
    }
    let mut ordered: Vec<_> = decisions.iter().collect();
    ordered.sort_by_key(|decision| (decision.answered_at, decision.created_at, &decision.id));
    for decision in ordered {
        decision.input.validate()?;
        if !matches!(decision.status.as_str(), "open" | "answered" | "resolved") {
            return Err(Error::MigrationRequired);
        }
        let (kind, key) = match &decision.input.asker {
            crate::decisions::Asker::Unit { unit } => {
                require_unit(tx, unit)?;
                ("unit", format!("unit:{unit}"))
            }
            crate::decisions::Asker::External { label, .. } => {
                ("external", format!("label:{label}"))
            }
            crate::decisions::Asker::Core { label } => (
                "core",
                label
                    .as_ref()
                    .map_or_else(|| "core".into(), |label| format!("core:{label}")),
            ),
        };
        tx.execute("INSERT INTO decisions VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",params![decision.id,decision.host,key,kind,serde_json::to_string(&decision.input.asker)?,decision.input.question,decision.input.recommendation,serde_json::to_string(&decision.input.options)?,decision.input.context,decision.status,integer(decision.revision)?,integer(decision.created_at)?,integer(decision.updated_at)?,decision.answer,decision.answered_at.map(integer).transpose()?,decision.answered_by,decision.delivery,decision.delivered,decision.delivered_at.map(integer).transpose()?,decision.delivered_via,decision.moving_from_status,decision.moving_to])?;
        if let Some(action) = &decision.input.action {
            tx.execute(
                "INSERT INTO decision_actions(decision,content) VALUES(?1,?2)",
                params![decision.id, action.to_string()],
            )?;
        }
        if decision.status == "answered" {
            event(
                tx,
                "decision.answered",
                &decision.id,
                decision.revision,
                decision.answered_at.ok_or(Error::MigrationRequired)?,
            )?;
            if !decision.delivered && decision.delivery != "poll" {
                let operation_id = format!("migration-answer-{}", hash(decision.id.as_bytes()));
                arm_answer(
                    tx,
                    &operation_id,
                    decision.id.clone(),
                    decision.answer.clone(),
                    decision.answered_at.ok_or(Error::MigrationRequired)?,
                )?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decisions::{Asker, DecisionInput};

    #[test]
    fn imported_pending_answers_and_queue_order_use_native_consumers() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        storage::initialize_schema(&connection)?;
        connection.execute(
            "INSERT INTO meta VALUES(1,2,'box-a','generation',1,0,0,0,0)",
            [],
        )?;
        connection.execute("INSERT INTO units VALUES('sample','sample','box-a','{}','launch','session',NULL,'stopped',NULL,1,1,NULL,'unit-operation')",[])?;
        let messages = ["first", "second"]
            .iter()
            .map(|id| Message {
                id: (*id).into(),
                text: format!("{id}\nbody"),
                attachments: vec![],
                status: "pending".into(),
                created_at: 1,
                error: None,
                delivered_at: None,
                session_id: None,
                conversation_revision: None,
                native_event_id: None,
                control_receipt: None,
                nudge: None,
                tick: None,
                operation: format!("message-{id}"),
                draft: false,
            })
            .collect();
        let imported_queue = Queue {
            unit: "sample".into(),
            revision: 8,
            messages,
        };
        let decision = Decision {
            id: "d-fixture".into(),
            host: "box-a".into(),
            input: DecisionInput {
                action: None,
                asker: Asker::Unit {
                    unit: "sample".into(),
                },
                question: "Keep?".into(),
                recommendation: "Yes".into(),
                context: "fixture".into(),
                options: vec![],
            },
            status: "answered".into(),
            revision: 2,
            created_at: 1,
            updated_at: 2,
            answer: Some("Yes\nverbatim".into()),
            answered_at: Some(2),
            answered_by: None,
            delivery: "pane".into(),
            delivered: false,
            delivered_at: None,
            delivered_via: None,
            moving_from_status: None,
            moving_to: None,
        };
        let tx = connection.transaction()?;
        import(&tx, &[imported_queue], std::slice::from_ref(&decision))?;
        tx.commit()?;
        let saved = queue(&connection, "sample")?;
        assert_eq!(saved.revision, 8);
        assert_eq!(
            saved
                .messages
                .iter()
                .map(|message| message.id.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "second"]
        );
        assert_eq!(pending(&connection, "sample")?, vec![decision]);
        let attempts: i64 =
            connection.query_row("SELECT count(*) FROM delivery_attempts", [], |row| {
                row.get(0)
            })?;
        assert_eq!(attempts, 0);
        Ok(())
    }
}
