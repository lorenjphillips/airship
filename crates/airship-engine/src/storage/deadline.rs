use super::*;

struct State {
    handle: rusqlite::InterruptHandle,
    expires: Option<Instant>,
    cancelled: bool,
}

pub(super) struct Deadline(Mutex<State>);

impl Deadline {
    pub(super) fn new(connection: &Connection) -> Arc<Self> {
        Arc::new(Self(Mutex::new(State {
            handle: connection.get_interrupt_handle(),
            expires: None,
            cancelled: false,
        })))
    }

    pub(super) fn begin(self: &Arc<Self>) -> Result<ReadGuard> {
        let mut state = self.0.lock().map_err(|_| Error::Closed)?;
        state.expires = Some(Instant::now() + Duration::from_secs(5));
        state.cancelled = false;
        Ok(ReadGuard(self.clone()))
    }

    pub(super) fn cancel(&self) {
        if let Ok(mut state) = self.0.lock()
            && state.expires.is_some()
        {
            state.cancelled = true;
            state.handle.interrupt();
        }
    }

    fn tick(&self) {
        if let Ok(mut state) = self.0.lock()
            && state
                .expires
                .is_some_and(|expires| Instant::now() >= expires)
        {
            state.cancelled = true;
            state.handle.interrupt();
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
    }
}

pub(super) struct Watchdog {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}
impl Watchdog {
    pub(super) fn new(deadlines: Vec<Arc<Deadline>>) -> Result<Self> {
        let (stop, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("storage-read-deadlines".into())
            .spawn(move || {
                while matches!(
                    receiver.recv_timeout(Duration::from_millis(5)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    for deadline in &deadlines {
                        deadline.tick();
                    }
                }
            })?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}
impl Drop for Watchdog {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
