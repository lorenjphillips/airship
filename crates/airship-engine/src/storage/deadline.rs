use super::*;

struct State {
    handle: rusqlite::InterruptHandle,
    expires: Option<Instant>,
    cancelled: bool,
}

enum Signal {
    Changed,
    Stop,
}

pub(super) struct Deadline(Mutex<State>, Mutex<Option<mpsc::SyncSender<Signal>>>);

impl Deadline {
    pub(super) fn new(connection: &Connection) -> Arc<Self> {
        Arc::new(Self(
            Mutex::new(State {
                handle: connection.get_interrupt_handle(),
                expires: None,
                cancelled: false,
            }),
            Mutex::new(None),
        ))
    }

    pub(super) fn begin(self: &Arc<Self>) -> Result<ReadGuard> {
        let mut state = self.0.lock().map_err(|_| Error::Closed)?;
        state.expires = Some(Instant::now() + Duration::from_secs(5));
        state.cancelled = false;
        drop(state);
        self.changed();
        Ok(ReadGuard(self.clone()))
    }

    fn changed(&self) {
        if let Ok(wake) = self.1.lock()
            && let Some(wake) = wake.as_ref()
        {
            let _ = wake.try_send(Signal::Changed);
        }
    }

    pub(super) fn cancel(&self) {
        if let Ok(mut state) = self.0.lock()
            && state.expires.is_some()
        {
            state.cancelled = true;
            state.handle.interrupt();
        }
    }

    fn tick(&self) -> Option<Instant> {
        let mut state = self.0.lock().ok()?;
        let expires = state.expires?;
        let now = Instant::now();
        if now >= expires {
            state.cancelled = true;
            state.handle.interrupt();
            Some(now + Duration::from_millis(5))
        } else {
            Some(expires)
        }
    }
}

pub(super) struct ReadGuard(Arc<Deadline>);
impl ReadGuard {
    pub(super) fn finish<T>(&self, result: Result<T>) -> Result<T> {
        let state = self.0.0.lock().map_err(|_| Error::Closed)?;
        if state.cancelled
            || state
                .expires
                .is_some_and(|expires| Instant::now() >= expires)
        {
            Err(Error::StoreBusy)
        } else {
            result
        }
    }
}
impl Drop for ReadGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.0.lock() {
            state.expires = None;
        }
        self.0.changed();
    }
}

pub(super) struct Watchdog {
    stop: Option<mpsc::SyncSender<Signal>>,
    thread: Option<JoinHandle<()>>,
    #[cfg(test)]
    polls: Arc<std::sync::atomic::AtomicUsize>,
}
impl Watchdog {
    pub(super) fn new(deadlines: Vec<Arc<Deadline>>) -> Result<Self> {
        let (stop, receiver) = mpsc::sync_channel(1);
        for deadline in &deadlines {
            *deadline.1.lock().map_err(|_| Error::Closed)? = Some(stop.clone());
        }
        #[cfg(test)]
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        #[cfg(test)]
        let observed = polls.clone();
        let thread = thread::Builder::new()
            .name("storage-read-deadlines".into())
            .spawn(move || {
                loop {
                    let next = deadlines
                        .iter()
                        .filter_map(|deadline| deadline.tick())
                        .min();
                    #[cfg(test)]
                    observed.fetch_add(1, Ordering::Relaxed);
                    let signal = match next {
                        Some(next) => {
                            receiver.recv_timeout(next.saturating_duration_since(Instant::now()))
                        }
                        None => receiver
                            .recv()
                            .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                    };
                    match signal {
                        Ok(Signal::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Ok(Signal::Changed) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
            })?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
            #[cfg(test)]
            polls,
        })
    }
}
impl Drop for Watchdog {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(Signal::Stop);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for(mut ready: impl FnMut() -> bool) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(1);
        while !ready() {
            if Instant::now() >= end {
                return Err(Error::Closed);
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    #[test]
    fn idle_watchdog_sleeps_and_new_reads_wake_it() -> Result<()> {
        let connection = Connection::open_in_memory()?;
        let deadline = Deadline::new(&connection);
        let watchdog = Watchdog::new(vec![deadline.clone()])?;
        wait_for(|| watchdog.polls.load(Ordering::Relaxed) > 0)?;
        let idle = watchdog.polls.load(Ordering::Relaxed);
        thread::sleep(Duration::from_millis(30));
        assert_eq!(watchdog.polls.load(Ordering::Relaxed), idle);
        let guard = deadline.begin()?;
        wait_for(|| watchdog.polls.load(Ordering::Relaxed) > idle)?;
        drop(guard);
        Ok(())
    }

    #[test]
    fn shortened_active_deadline_interrupts_a_query_after_idle() -> Result<()> {
        let connection = Connection::open_in_memory()?;
        let deadline = Deadline::new(&connection);
        let _watchdog = Watchdog::new(vec![deadline.clone()])?;
        thread::sleep(Duration::from_millis(20));
        let guard = deadline.begin()?;
        deadline.0.lock().map_err(|_| Error::Closed)?.expires =
            Some(Instant::now() + Duration::from_millis(20));
        deadline.changed();
        let began = Instant::now();
        let result = connection.query_row("WITH RECURSIVE work(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM work WHERE n<1000000000) SELECT sum(n) FROM work", [], |row| row.get::<_,i64>(0)).map_err(Error::from);
        assert!(matches!(guard.finish(result), Err(Error::StoreBusy)));
        assert!(began.elapsed() < Duration::from_secs(1));
        Ok(())
    }
}
