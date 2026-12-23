use super::{
    super::{
        process::ProcessIdentity,
        tmux::{self, ManagedServer, OwnedPane},
    },
    invalid,
};
use crate::paths::{FileLock, Paths};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};
use tokio::sync::{Notify, OwnedSemaphorePermit};

const RECORD: &str = "probe";
const RECORD_LIMIT: u64 = 4096;

#[derive(Default)]
pub(in crate::host) struct Cleanup {
    wake: Notify,
    failure: Mutex<Option<String>>,
}
impl Cleanup {
    fn failure(&self) -> Option<String> {
        self.failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    fn finished(&self, failure: Option<String>) {
        *self.failure.lock().unwrap_or_else(PoisonError::into_inner) = failure;
    }
    pub(super) fn retry(&self) {
        if self.failure().is_some() {
            self.wake.notify_one();
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Launch {
    session: String,
    launch: String,
}

struct Record {
    socket: PathBuf,
    file: FileLock,
    launch: Launch,
    process: Option<ProcessIdentity>,
}
impl Record {
    fn create(socket: PathBuf, launch: Launch) -> io::Result<Self> {
        let file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(socket.with_extension(RECORD))?;
        let mut record = Self {
            socket,
            file: FileLock::try_lock(file).map_err(io::Error::from)?,
            launch,
            process: None,
        };
        let line = serde_json::to_vec(&record.launch)?;
        if let Err(error) = record.append(line) {
            record.forget()?;
            return Err(error);
        }
        Ok(record)
    }
    fn append(&mut self, mut line: Vec<u8>) -> io::Result<()> {
        line.push(b'\n');
        (&*self.file).write_all(&line)
    }
    fn identify(&mut self, process: &ProcessIdentity) -> io::Result<()> {
        self.process = Some(process.clone());
        self.append(serde_json::to_vec(process)?)
    }
    fn abandoned(path: &Path) -> io::Result<Option<Self>> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(path)?;
        if file.metadata()?.len() == 0 {
            return Ok(None);
        }
        let file = match FileLock::try_lock(file) {
            Ok(file) => file,
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(error)) => return Err(error),
        };
        let mut text = String::new();
        (&*file).take(RECORD_LIMIT).read_to_string(&mut text)?;
        let mut lines = text.split_inclusive('\n');
        let launch = lines
            .next()
            .and_then(|line| serde_json::from_str(line).ok())
            .ok_or_else(|| io::Error::other("unreadable helper record"))?;
        Ok(Some(Self {
            socket: path.with_extension(""),
            file,
            launch,
            process: lines
                .next()
                .and_then(|line| serde_json::from_str(line).ok()),
        }))
    }
    fn close(&self, server: &ManagedServer) -> tmux::Result<()> {
        server.finish_helper(
            &self.launch.session,
            &self.launch.launch,
            self.process.as_ref(),
        )?;
        Ok(self.forget()?)
    }
    fn recover(&self, server: &ManagedServer) -> tmux::Result<()> {
        if self.process.is_none()
            && server
                .read()
                .panes()?
                .iter()
                .any(|pane| pane.session == self.launch.session && !pane.dead)
        {
            return Err(tmux::Error::Invalid(
                "the helper is running and its process was never recorded",
            ));
        }
        let closed = self.close(server);
        if matches!(closed, Err(tmux::Error::IdentityChanged)) {
            self.forget()?;
        }
        closed
    }
    fn forget(&self) -> io::Result<()> {
        absent(&self.socket)?;
        absent(&self.socket.with_extension(RECORD))
    }
}

fn absent(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

pub(super) struct Session {
    server: ManagedServer,
    record: Option<Record>,
    _permit: OwnedSemaphorePermit,
}
impl Session {
    pub(super) fn prepare(
        server: ManagedServer,
        socket: PathBuf,
        nonce: &str,
        permit: OwnedSemaphorePermit,
    ) -> io::Result<Self> {
        server.helper_cleanup().retry();
        let launch = Launch {
            session: format!("probe-{}", &nonce[..24]),
            launch: nonce.into(),
        };
        Ok(Self {
            record: Some(Record::create(socket, launch)?),
            server,
            _permit: permit,
        })
    }
    pub(super) fn launch(&mut self, argv: &[String]) -> tmux::Result<OwnedPane> {
        let record = self.record.as_mut().ok_or(tmux::Error::IdentityChanged)?;
        let (name, launch) = (record.launch.session.clone(), record.launch.launch.clone());
        self.server
            .scratch_helper(&name, &launch, argv, |process| record.identify(process))
    }
    pub(super) fn close(mut self) -> tmux::Result<()> {
        if let Some(record) = &self.record {
            record.close(&self.server)?;
        }
        self.record = None;
        Ok(())
    }
    pub(super) async fn finish(self) -> io::Result<()> {
        let server = self.server.clone();
        server
            .on_blocking_pool(move |_| self.close())
            .await
            .map_err(|error| {
                io::Error::other(format!("runtime helper session was not removed: {error}"))
            })
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        if let Some(record) = self.record.take() {
            let _ = fs::remove_file(&record.socket);
            drop(record);
            self.server.helper_cleanup().wake.notify_one();
        }
    }
}

pub async fn abandoned(server: &ManagedServer) {
    server.helper_cleanup().wake.notified().await;
}

pub fn cleanup_failure(server: &ManagedServer) -> Option<String> {
    server.helper_cleanup().failure()
}

pub async fn remove_abandoned(server: &ManagedServer, paths: &Paths) {
    let paths = paths.clone();
    let failure = server
        .on_blocking_pool(move |server| Ok(remove(&server, &paths)?))
        .await
        .unwrap_or_else(|error| Some(error.to_string()));
    server.helper_cleanup().finished(failure);
}

fn remove(server: &ManagedServer, paths: &Paths) -> io::Result<Option<String>> {
    paths.validate().map_err(|_| invalid())?;
    let mut failure = None;
    for entry in fs::read_dir(paths.home().join("run"))? {
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != RECORD) {
            continue;
        }
        let result = match Record::abandoned(&path) {
            Ok(Some(record)) => record
                .recover(server)
                .map_err(|error| format!("{}: {error}", record.launch.session)),
            Ok(None) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("{}: {error}", path.display())),
        };
        if let Err(error) = result {
            failure.get_or_insert(error);
        }
    }
    Ok(failure)
}
