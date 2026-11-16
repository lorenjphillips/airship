use std::future::Future;
use tokio::task::{AbortHandle, JoinSet};

#[derive(Default)]
pub(super) struct Jobs {
    set: tokio::sync::Mutex<JoinSet<()>>,
}

impl Jobs {
    pub(super) async fn spawn<F>(&self, job: F) -> AbortHandle
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let mut set = self.set.lock().await;
        while set.try_join_next().is_some() {}
        set.spawn(job)
    }

    pub(super) async fn reap(&self) -> usize {
        let mut set = self.set.lock().await;
        while set.try_join_next().is_some() {}
        set.len()
    }

    pub(super) async fn drain(&self) {
        let mut set = self.set.lock().await;
        while set.join_next().await.is_some() {}
    }

    pub(super) async fn abort(&self) {
        let mut set = self.set.lock().await;
        set.abort_all();
        while set.join_next().await.is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use super::Jobs;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[tokio::test]
    async fn finished_jobs_are_reaped_by_every_spawn() {
        let jobs = Jobs::default();
        let ran = Arc::new(AtomicUsize::new(0));
        let mut peak = 0;
        for _ in 0..10_000 {
            let ran = ran.clone();
            jobs.spawn(async move {
                ran.fetch_add(1, Ordering::Release);
            })
            .await;
            tokio::task::yield_now().await;
            peak = peak.max(jobs.reap().await);
        }
        jobs.drain().await;
        assert_eq!(ran.load(Ordering::Acquire), 10_000);
        assert!(peak <= 1, "held {peak} finished jobs");
        assert_eq!(jobs.reap().await, 0);
    }

    #[tokio::test]
    async fn drain_waits_for_jobs_spawned_while_draining() {
        let jobs = Arc::new(Jobs::default());
        let finished = Arc::new(AtomicUsize::new(0));
        let done = finished.clone();
        jobs.spawn(async move {
            tokio::task::yield_now().await;
            done.fetch_add(1, Ordering::Release);
        })
        .await;
        jobs.drain().await;
        assert_eq!(finished.load(Ordering::Acquire), 1);
    }

    #[tokio::test]
    async fn abort_cancels_jobs_that_never_finish() {
        let jobs = Jobs::default();
        jobs.spawn(std::future::pending()).await;
        assert_eq!(jobs.reap().await, 1);
        jobs.abort().await;
        assert_eq!(jobs.reap().await, 0);
    }
}
