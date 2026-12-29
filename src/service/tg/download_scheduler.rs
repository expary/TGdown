use std::collections::HashSet;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};
use tokio::sync::Semaphore;

/// A task may be discovered by startup, a user action and the periodic scan.
/// Keep at most one small waiter per id, without holding the task registry.
pub(super) struct DownloadScheduler {
    slots: Option<Semaphore>,
    queued: Mutex<HashSet<i64>>,
}

pub(super) struct Reservation {
    scheduler: Arc<DownloadScheduler>,
    task_id: i64,
}

impl Reservation {
    pub(super) fn scheduler(&self) -> Arc<DownloadScheduler> {
        self.scheduler.clone()
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.scheduler.queued.lock().unwrap().remove(&self.task_id);
    }
}

impl DownloadScheduler {
    pub(super) fn new(limit: Option<NonZeroU16>) -> Arc<Self> {
        Arc::new(Self {
            slots: limit.map(|n| Semaphore::new(usize::from(n.get()))),
            queued: Mutex::default(),
        })
    }

    pub(super) fn contended(&self) -> bool {
        self.slots
            .as_ref()
            .is_some_and(|slots| slots.available_permits() == 0)
            && !self.queued.lock().unwrap().is_empty()
    }

    pub(super) fn schedule<F, Fut>(
        self: &Arc<Self>,
        task_id: i64,
        run: F,
    ) -> Option<tokio::task::JoinHandle<()>>
    where
        F: FnOnce(i64, Reservation) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        if !self.queued.lock().unwrap().insert(task_id) {
            return None;
        }
        // Construct outside the future: aborting before its first poll must release the id too.
        let scheduler = Arc::clone(self);
        let reservation = Reservation {
            scheduler: Arc::clone(self),
            task_id,
        };
        Some(tokio::spawn(async move {
            let _permit = match &scheduler.slots {
                Some(slots) => Some(slots.acquire().await.expect("TG semaphore is never closed")),
                None => None,
            };
            // Do not allocate the large download future for each queued task.
            Box::pin(run(task_id, reservation)).await;
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::time::{timeout, Duration};

    #[test]
    fn old_worker_config_is_unlimited_and_zero_is_invalid() {
        use crate::config::appconfig::Workers;
        let old: Workers = serde_yaml::from_str("num_workers: 2").unwrap();
        assert_eq!(old.tg_max_concurrent_tasks, None);
        assert!(!old.tg_ffmpeg_low_priority);
        assert!(!old.tg_sequential_downloads);
        assert!(
            serde_yaml::from_str::<Workers>("num_workers: 1\ntg_max_concurrent_tasks: 0").is_err()
        );
    }

    #[tokio::test]
    async fn caps_simultaneous_cycles_and_coalesces_waiters() {
        for (limit, expected) in [(Some(1), 1), (Some(3), 3), (None, 16)] {
            let scheduler = DownloadScheduler::new(limit.and_then(NonZeroU16::new));
            let active = Arc::new(AtomicUsize::new(0));
            let peak = Arc::new(AtomicUsize::new(0));
            let mut jobs = Vec::new();
            for id in 0..16 {
                let (active, peak) = (active.clone(), peak.clone());
                jobs.push(
                    scheduler
                        .schedule(id, move |_, _reservation| async move {
                            let n = active.fetch_add(1, Ordering::SeqCst) + 1;
                            peak.fetch_max(n, Ordering::SeqCst);
                            tokio::task::yield_now().await;
                            active.fetch_sub(1, Ordering::SeqCst);
                        })
                        .unwrap(),
                );
                assert!(scheduler.schedule(id, |_, _| async {}).is_none());
            }
            for job in jobs {
                job.await.unwrap();
            }
            assert_eq!(peak.load(Ordering::SeqCst), expected);
        }
    }

    #[tokio::test]
    async fn abort_releases_waiting_id_and_active_permit() {
        let scheduler = DownloadScheduler::new(NonZeroU16::new(1));
        let (started, ready) = tokio::sync::oneshot::channel();
        let running = scheduler
            .schedule(1, |_, _| async move {
                started.send(()).unwrap();
                std::future::pending::<()>().await;
            })
            .unwrap();
        ready.await.unwrap();
        let waiting = scheduler
            .schedule(2, |_, _| async { panic!("slot occupied") })
            .unwrap();
        waiting.abort();
        assert!(waiting.await.unwrap_err().is_cancelled());
        let replacement = scheduler.schedule(2, |_, _| async {}).unwrap();
        running.abort();
        assert!(running.await.unwrap_err().is_cancelled());
        timeout(Duration::from_secs(2), replacement)
            .await
            .unwrap()
            .unwrap();
    }
}
