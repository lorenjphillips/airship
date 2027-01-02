use super::*;

impl Reader {
    pub(super) fn open(paths: &Paths) -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let path = paths.database();
        let thread = thread::Builder::new()
            .name("storage-reader".into())
            .spawn(move || {
                let connection = open_connection(
                    path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )
                .map_err(Error::from)
                .and_then(|connection| {
                    configure(&connection, false)?;
                    Ok(connection)
                });
                match connection {
                    Ok(mut connection) => {
                        let deadline = Deadline::new(&connection);
                        if ready_tx.send(Ok(deadline.clone())).is_err() {
                            return;
                        }
                        let mut unit_view = None;
                        while let Ok(job) = receiver.recv() {
                            match job {
                                #[cfg(test)]
                                ReadJob::Stall { empty, pinned, reply } => {
                                    let result = (|| {
                                        let guard = deadline.begin()?;
                                        let transaction = connection.transaction()?;
                                        cursor(&transaction)?;
                                        pinned.send(()).map_err(|_| Error::Closed)?;
                                        let query = if empty {
                                            "WITH RECURSIVE work(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM work WHERE n<1000000000) SELECT n FROM work WHERE n<0"
                                        } else {
                                            "WITH RECURSIVE work(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM work WHERE n<1000000000) SELECT sum(n) FROM work"
                                        };
                                        let result = transaction.query_row(query, [], |row| row.get::<_, i64>(0)).optional().map_err(Error::from);
                                        guard.finish(result)?;
                                        Ok(DbReply::Maintained)
                                    })();
                                    reply.send(result);
                                }
                                ReadJob::Status {
                                    now,
                                    materialization,
                                    initial_bytes,
                                    reply,
                                } => {
                                    if !reply.0.is_closed() {
                                        reply.status((|| {
                                            let _guard =
                                                MaterializationGuard::acquire(materialization)?;
                                            let deadline = deadline.begin()?;
                                            let mut charge = ByteCharge::remaining(initial_bytes)?;
                                            let status = deadline.finish(read_status_bounded(
                                                &mut connection,
                                                now,
                                                charge.bytes,
                                            ))?;
                                            let bytes = serde_json::to_vec(&status)?.len();
                                            if bytes > charge.bytes {
                                                return Err(Error::StoreBusy);
                                            }
                                            charge.shrink(bytes);
                                            Ok((status, charge))
                                        })());
                                    }
                                }
                                ReadJob::Lookup {
                                    authorization,
                                    id,
                                    reply,
                                } => {
                                    reply.send(
                                        lookup_operation(&connection, &authorization, &id)
                                            .map(DbReply::Operation),
                                    );
                                }
                                ReadJob::Subscribe {
                                    request,
                                    pinned,
                                    registered,
                                    reply,
                                } => {
                                    let result = (|| {
                                        let guard = deadline.begin()?;
                                        guard.finish(subscribe(
                                            &mut connection,
                                            request,
                                            &pinned,
                                            registered,
                                            &mut unit_view,
                                        ))
                                    })();
                                    reply.send(result.map(DbReply::Subscription));
                                }
                            }
                        }
                    }
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                    }
                }
            })?;
        match ready_rx.recv().map_err(|_| Error::Closed)? {
            Ok(deadline) => Ok(Self {
                deadline,
                sender: Some(sender),
                thread: Some(thread),
            }),
            Err(error) => {
                let _ = thread.join();
                Err(error)
            }
        }
    }

    pub(super) fn submit(&self, job: ReadJob) {
        if let Some(sender) = &self.sender
            && let Err(error) = sender.try_send(job)
        {
            let job = match error {
                mpsc::TrySendError::Full(job) | mpsc::TrySendError::Disconnected(job) => job,
            };
            match job {
                #[cfg(test)]
                ReadJob::Stall { reply, .. } => {
                    reply.send(Err(Error::StoreBusy));
                }
                ReadJob::Status { reply, .. }
                | ReadJob::Lookup { reply, .. }
                | ReadJob::Subscribe { reply, .. } => {
                    reply.send(Err(Error::StoreBusy));
                }
            }
        }
    }
}
pub(super) fn cursor(connection: &Connection) -> Result<(Cursor, u64)> {
    let (generation, oldest): (String, u64) = connection.query_row(
        "SELECT generation,oldest_retained_seq FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?)),
    )?;
    let seq: u64 = connection.query_row(
        "SELECT coalesce((SELECT seq FROM sqlite_sequence WHERE name='events'),0)",
        [],
        |row| unsigned(row, 0),
    )?;
    Ok((Cursor { generation, seq }, oldest))
}

#[cfg(test)]
pub(super) fn read_status(connection: &mut Connection, now: u64) -> Result<Status> {
    read_status_bounded(connection, now, 16 * 1024 * 1024)
}

fn read_status_bounded(connection: &mut Connection, now: u64, limit: usize) -> Result<Status> {
    let transaction = connection.transaction()?;
    let (host_identity, clock_floor): (String, u64) = transaction.query_row(
        "SELECT host_identity,clock_floor FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?)),
    )?;
    let (cursor, _) = cursor(&transaction)?;
    let decisions = read_decisions(&transaction, Instant::now(), limit.saturating_sub(1024))?;
    transaction.commit()?;
    Ok(Status {
        host_identity,
        cursor,
        clock_floor,
        clock_lag: now.saturating_add(300) < clock_floor,
        decisions,
    })
}

const DECISIONS: &str = "SELECT id,host,asker,question,recommendation,options,context,status,revision,created_at,updated_at,answer,answered_at,answered_by,delivery,delivered,delivered_at,delivered_via,moving_from_status,moving_to FROM decisions";

pub(crate) fn moving_decisions(
    connection: &Connection,
    binding: &crate::moves::Binding,
) -> Result<Vec<Decision>> {
    let start = Instant::now();
    let mut statement = connection.prepare(&format!(
        "{DECISIONS} WHERE id IN (SELECT decision FROM move_decision_exports WHERE unit=?1 AND move_id=?2)
         AND status='moving' AND moving_to=?3 AND moving_from_status IN ('open','answered') AND delivered=0
         ORDER BY created_at,id LIMIT 1001"
    ))?;
    let rows = statement.query(params![binding.unit, binding.id, binding.destination])?;
    let decisions = decision_rows(connection, rows, start, 1024 * 1024)?;
    if decisions.len() > 1000 {
        return Err(Error::StoreBusy);
    }
    for decision in &decisions {
        crate::units::move_hooks::require_transferable(decision)?;
    }
    Ok(decisions)
}

pub(crate) fn read_decisions(
    connection: &Connection,
    start: Instant,
    limit: usize,
) -> Result<Vec<Decision>> {
    let mut statement = connection.prepare(&format!("{DECISIONS} ORDER BY created_at,id"))?;
    decision_rows(connection, statement.query([])?, start, limit)
}

fn decision_rows(
    connection: &Connection,
    mut rows: rusqlite::Rows<'_>,
    start: Instant,
    limit: usize,
) -> Result<Vec<Decision>> {
    let mut decisions = Vec::new();
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let decision = Decision {
            id: row.get(0)?,
            host: row.get(1)?,
            input: DecisionInput {
                action: connection
                    .query_row(
                        "SELECT content FROM decision_actions WHERE decision=?1",
                        [row.get::<_, String>(0)?],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                    .map(|content| serde_json::from_str(&content))
                    .transpose()?,
                asker: serde_json::from_str(&row.get::<_, String>(2)?)?,
                question: row.get(3)?,
                recommendation: row.get(4)?,
                options: serde_json::from_str(&row.get::<_, String>(5)?)?,
                context: row.get(6)?,
            },
            status: row.get(7)?,
            revision: unsigned(row, 8)?,
            created_at: unsigned(row, 9)?,
            updated_at: unsigned(row, 10)?,
            answer: row.get(11)?,
            answered_at: optional_unsigned(row, 12)?,
            answered_by: row.get(13)?,
            delivery: row.get(14)?,
            delivered: row.get(15)?,
            delivered_at: optional_unsigned(row, 16)?,
            delivered_via: row.get(17)?,
            moving_from_status: row.get(18)?,
            moving_to: row.get(19)?,
        };
        bytes += serde_json::to_vec(&decision)?.len();
        if bytes > limit || start.elapsed() > Duration::from_secs(5) {
            return Err(Error::StoreBusy);
        }
        decisions.push(decision);
    }
    Ok(decisions)
}

pub(super) fn lookup_operation(
    connection: &Connection,
    authorization: &Authorization,
    id: &str,
) -> Result<Operation> {
    let operation = connection.query_row("SELECT id,principal_key,phase,outcome,revision,result,created_at,updated_at,policy_revision FROM operations WHERE id=?1", [id], |row| Ok(Operation { id: row.get(0)?, principal_key: row.get(1)?, phase: row.get(2)?, outcome: row.get(3)?, revision: unsigned(row,4)?, result: row.get(5)?, created_at: unsigned(row,6)?, updated_at: unsigned(row,7)?, policy_revision:unsigned(row,8)? })).optional()?.ok_or(Error::NotFound)?;
    if !authorization.may_inspect(&operation.principal_key) {
        return Err(Error::Refused);
    }
    Ok(operation)
}

fn subscribe(
    connection: &mut Connection,
    request: SnapshotRequest,
    pinned: &mpsc::SyncSender<Result<(u64, Weak<Subscriber>)>>,
    registered: mpsc::Receiver<()>,
    unit_view: &mut Option<(i64, crate::units::view::SharedSnapshot)>,
) -> Result<Subscription> {
    let SnapshotRequest {
        cursor: requested,
        principal,
        global_bytes,
        materialization,
        initial_bytes,
        #[cfg(test)]
        seam,
    } = request;
    let start = Instant::now();
    let _guard = MaterializationGuard::acquire(materialization)?;
    #[cfg(test)]
    if let Some(hook) = &seam {
        hook(SnapshotSeam::BeforePin);
    }
    let version: i64 = connection.pragma_query_value(None, "data_version", |row| row.get(0))?;
    let transaction = connection.transaction()?;
    let (head, oldest) = cursor(&transaction)?;
    let pinned_version: i64 =
        transaction.pragma_query_value(None, "data_version", |row| row.get(0))?;
    if version != pinned_version {
        *unit_view = None;
    }
    let mut subscription =
        Subscription::new(principal.clone(), head.seq, global_bytes, initial_bytes);
    pinned
        .send(Ok((head.seq, subscription.weak())))
        .map_err(|_| Error::Closed)?;
    #[cfg(test)]
    if let Some(hook) = &seam {
        hook(SnapshotSeam::AfterPin);
    }
    registered
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| Error::Closed)?;
    #[cfg(test)]
    if let Some(hook) = &seam {
        hook(SnapshotSeam::Registered);
    }
    if let Some(cursor) = requested {
        if cursor.generation != head.generation || cursor.seq > head.seq || cursor.seq < oldest {
            subscription.resync();
            return Ok(subscription);
        }
        let mut statement = transaction.prepare("SELECT seq,transaction_id,kind,entity_id,revision,visibility,payload,created_at FROM events WHERE seq>?1 AND seq<=?2 ORDER BY seq")?;
        let mut rows = statement.query(params![db(cursor.seq)?, db(head.seq)?])?;
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let event = Event {
                cursor: Cursor {
                    generation: head.generation.clone(),
                    seq: unsigned(row, 0)?,
                },
                transaction_id: row.get(1)?,
                kind: row.get(2)?,
                entity_id: row.get(3)?,
                revision: unsigned(row, 4)?,
                visibility: row.get(5)?,
                payload: row.get(6)?,
                created_at: unsigned(row, 7)?,
            };
            bytes += serde_json::to_vec(&event)?.len();
            if bytes > 16 * 1024 * 1024 || start.elapsed() > Duration::from_secs(5) {
                subscription.resync();
                return Ok(subscription);
            }
            if !subscription.push_initial(
                if event.visibility == "public" || event.visibility == principal {
                    Frame::Event(Arc::new(event))
                } else {
                    Frame::Checkpoint(event.cursor)
                },
            )? {
                return Ok(subscription);
            }
        }
        subscription.push_initial(Frame::CaughtUp(head))?;
    } else {
        if !subscription.push_initial(Frame::SnapshotBegin(head.clone()))? {
            return Ok(subscription);
        }
        match read_decisions(&transaction, start, subscription.remaining_initial()) {
            Ok(decisions) => {
                let mut chunk = Vec::new();
                let mut bytes = 0;
                for decision in decisions {
                    let size = serde_json::to_vec(&decision)?.len();
                    if bytes + size > 256 * 1024 && !chunk.is_empty() {
                        if !subscription
                            .push_initial(Frame::SnapshotChunk(std::mem::take(&mut chunk)))?
                        {
                            return Ok(subscription);
                        }
                        bytes = 0;
                    }
                    bytes += size;
                    chunk.push(decision);
                }
                if !chunk.is_empty() && !subscription.push_initial(Frame::SnapshotChunk(chunk))? {
                    return Ok(subscription);
                }
                let units = if let Some((_, units)) = unit_view
                    .as_ref()
                    .filter(|(saved, _)| version == pinned_version && *saved == pinned_version)
                {
                    Ok(units.clone())
                } else {
                    crate::units::view::read(&transaction)
                        .and_then(crate::units::view::SharedSnapshot::new)
                        .inspect(|units| {
                            if version == pinned_version {
                                *unit_view = Some((pinned_version, units.clone()));
                            }
                        })
                };
                match units {
                    Ok(units) => {
                        if start.elapsed() > Duration::from_secs(5) {
                            subscription.resync();
                            return Ok(subscription);
                        }
                        if (!units.view().units.is_empty() || !units.view().history.is_empty())
                            && !subscription.push_initial(Frame::SnapshotUnits(units))?
                        {
                            return Ok(subscription);
                        }
                    }
                    Err(Error::StoreBusy) => {
                        subscription.resync();
                        return Ok(subscription);
                    }
                    Err(error) => return Err(error),
                }
                subscription.push_initial(Frame::SnapshotEnd(head))?;
            }
            Err(Error::StoreBusy) => subscription.resync(),
            Err(error) => return Err(error),
        }
    }
    #[cfg(test)]
    if let Some(hook) = &seam {
        hook(SnapshotSeam::Materialized);
    }
    transaction.commit()?;
    #[cfg(test)]
    if let Some(hook) = &seam {
        hook(SnapshotSeam::Released);
    }
    Ok(subscription)
}
