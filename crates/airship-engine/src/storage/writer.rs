use super::*;

impl Writer {
    pub fn open(
        paths: Paths,
        host_identity: String,
        clock: Arc<dyn Clock>,
        limits: DecisionLimits,
    ) -> Result<Self> {
        if host_identity.is_empty() || host_identity.len() > 256 {
            return Err(Error::InvalidRequest("host_identity"));
        }
        let owner = paths.acquire_owner()?;
        let uid = std::fs::metadata(paths.home())?.uid();
        let selected = crate::migrate::selector::admission(paths.home(), uid)?;
        if selected.is_some() && !migration_accepted(paths.home(), uid, selected.as_ref())? {
            return Err(Error::MigrationRequired);
        }
        paths.prepare_database()?;
        let (sender, receiver) = mpsc::sync_channel(128);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let completed_revision = Arc::new(Mutex::new(None));
        let published_revision = completed_revision.clone();
        let (changes, _) = tokio::sync::watch::channel(0);
        let changed = changes.clone();
        let (work_changes, _) = tokio::sync::watch::channel(0);
        let work_changed = work_changes.clone();
        let (title_changes, _) = tokio::sync::watch::channel(0);
        let title_changed = title_changes.clone();
        let thread =
            thread::Builder::new().name("storage-writer".into()).spawn(
                move || match Database::open(paths, host_identity, clock, owner, limits) {
                    Ok(mut database) => {
                        if ready_tx.send(Ok(())).is_ok() {
                            database.run(
                                receiver,
                                published_revision,
                                changed,
                                work_changed,
                                title_changed,
                            );
                        }
                    }
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                    }
                },
            )?;
        match ready_rx.recv().map_err(|_| Error::Closed)? {
            Ok(()) => Ok(Self {
                #[cfg(feature = "test-support")]
                submission: Default::default(),
                sender: Some(sender),
                thread: Some(thread),
                pending_bytes: Arc::new(AtomicUsize::new(0)),
                completed_revision,
                changes,
                work_changes,
                title_changes,
                launches: Default::default(),
            }),
            Err(error) => {
                let _ = thread.join();
                Err(error)
            }
        }
    }

    pub fn launches(&self) -> &crate::framework::queue::Queue {
        &self.launches
    }

    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changes.subscribe()
    }

    pub fn title_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.title_changes.subscribe()
    }

    pub fn work_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.work_changes.subscribe()
    }

    pub fn status_watchers(&self) -> usize {
        self.changes.receiver_count()
    }

    pub fn completed_revision(&self) -> Option<Revision> {
        self.completed_revision
            .lock()
            .ok()
            .and_then(|revision| *revision)
    }

    #[cfg(feature = "test-support")]
    pub fn on_submission(&self, probe: Submission) -> Result<()> {
        self.submission
            .set(probe)
            .map_err(|_| Error::InvalidRequest("submission"))
    }

    fn enqueue(&self, request: DbRequest) -> Result<oneshot::Receiver<Response>> {
        #[cfg(feature = "test-support")]
        if let Some(probe) = self.submission.get() {
            probe(&request)?;
        }
        let charge = RequestCharge::reserve(&request, &self.pending_bytes)?;
        let (reply, receiver) = oneshot::channel();
        self.sender
            .as_ref()
            .ok_or(Error::Closed)?
            .try_send(Envelope {
                request,
                reply: Reply(reply),
                charge,
            })
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => Error::StoreBusy,
                mpsc::TrySendError::Disconnected(_) => Error::Closed,
            })?;
        Ok(receiver)
    }

    pub fn submit_blocking(&self, request: DbRequest) -> Result<DbReply> {
        self.enqueue(request)?
            .blocking_recv()
            .map_err(|_| Error::Closed)?
            .result
    }

    pub async fn submit(&self, request: DbRequest) -> Result<DbReply> {
        self.enqueue(request)?
            .await
            .map_err(|_| Error::Closed)?
            .result
    }
}
