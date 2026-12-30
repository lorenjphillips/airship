use super::*;
use std::sync::Mutex;
use tokio::time::Instant;

const FOLLOW_FLOOR: Duration = Duration::from_millis(40);

#[derive(Clone, Default)]
pub(super) struct Followers(Arc<Mutex<BTreeMap<PathBuf, watch::Sender<()>>>>);

impl Followers {
    fn subscribe(&self, path: &Path) -> Option<watch::Receiver<()>> {
        let mut paths = self.0.lock().ok()?;
        paths.retain(|_, sender| sender.receiver_count() > 0);
        if let Some(sender) = paths.get(path) {
            return Some(sender.subscribe());
        }
        if paths.len() >= 1024 {
            return None;
        }
        let (tx, rx) = watch::channel(());
        paths.insert(path.to_owned(), tx);
        Some(rx)
    }

    pub(super) fn notify(&self, changed: &[PathBuf]) {
        if let Ok(mut paths) = self.0.lock() {
            paths.retain(|path, sender| {
                if sender.receiver_count() == 0 {
                    return false;
                }
                if changed.iter().any(|change| path.starts_with(change)) {
                    let _ = sender.send(());
                }
                true
            });
        }
    }
}

impl Observers {
    pub(in crate::service) fn transcript_change(&self, launch: &str) -> impl Future<Output = ()> {
        let subscription = self.files.lock().ok().and_then(|files| {
            let path = files.transcripts.get(launch)?;
            Some((path.clone(), files.followers.subscribe(path)?))
        });
        let initial = subscription.as_ref().and_then(|(path, _)| file_stamp(path));
        let mut due = Instant::now() + FOLLOW_FLOOR;
        async move {
            if let Some((path, mut changes)) = subscription {
                while changes.changed().await.is_ok() {
                    if Instant::now() < due {
                        tokio::time::sleep_until(due).await;
                    }
                    changes.borrow_and_update();
                    if file_stamp(&path) != initial {
                        return;
                    }
                    due = Instant::now() + FOLLOW_FLOOR;
                }
            }
            std::future::pending().await
        }
    }
}

#[cfg(test)]
#[path = "followers_tests.rs"]
mod tests;
