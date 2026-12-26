//! Runtime task data, immutable snapshots and per-task serialization.

use super::resources;
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask};
use crate::model::tg::download_persistence::{DownloadSnapshot, HistoryScan};
use once_cell::sync::Lazy;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

#[derive(Default, Clone, Copy)]
pub(super) struct ReceiptCounts {
    pub(super) confirmed: usize,
    pub(super) excluded: usize,
    pub(super) videos: usize,
    pub(super) previews: usize,
}

impl ReceiptCounts {
    pub(super) fn read(records: &[TgDownloadRecord]) -> Self {
        let mut counts = Self::default();
        for record in records {
            let video = record.media_type == "video";
            if video {
                counts.videos += 1;
                counts.previews += usize::from(record.preview_published);
            }
            if !video && record.cover_published && !record.cover_image_confirmed {
                // A historical association with the album root is not a photo receipt.
                counts.excluded += 1;
            } else if record.published_message_ids.iter().any(|&id| id > 0) {
                counts.confirmed += 1;
            }
        }
        counts
    }
}

// Record versions are local to this process. A restart invalidates open browser snapshots.
pub(super) struct RecordVersion {
    pub(super) token: u64,
    pub(super) counts: Arc<std::sync::OnceLock<ReceiptCounts>>,
}

impl Default for RecordVersion {
    fn default() -> Self {
        Self {
            token: rand::random(),
            counts: Arc::default(),
        }
    }
}

impl RecordVersion {
    pub(super) fn edit<'a>(
        &mut self,
        records: &'a mut Arc<Vec<TgDownloadRecord>>,
    ) -> &'a mut Vec<TgDownloadRecord> {
        self.token = self.token.wrapping_add(1);
        if let Some(cache) = Arc::get_mut(&mut self.counts) {
            cache.take();
        } else {
            self.counts = Arc::default();
        }
        Arc::make_mut(records)
    }
}

pub(super) struct DownloadTaskState {
    pub(super) record_version: RecordVersion,
    pub(super) created_instant: Option<chrono::DateTime<chrono::FixedOffset>>,
    pub(super) resources: Arc<resources::ResourceCache>,
    pub(super) write_lock: Arc<Mutex<()>>,
    // Only a persisted, explicit pause cancels reads. Network failures still resume.
    pub(super) download_cancel: CancellationToken,
    pub(super) task: TgDownloadTask,
    // Records are append-only. Rebuild this transient index on restore.
    pub(super) record_positions: HashMap<i32, usize>,
    // Only in-flight reads participate in choosing the current file, even with years of history.
    pub(super) active_downloads: BTreeSet<usize>,
    // Immutable snapshots can outlive the registry guard. Copy only on overlapping writes.
    pub(super) records: Arc<Vec<TgDownloadRecord>>,
    pub(super) next_record_id: u64,
    pub(super) running: bool,
    pub(super) pause_requested: bool,
    pub(super) last_scanned_message_id: Option<i32>,
    pub(super) pending_scan_through: Option<i32>,
    pub(super) history_scan: Option<HistoryScan>,
}

impl DownloadTaskState {
    pub(super) fn task_view(&self) -> TgDownloadTask {
        TgDownloadTask {
            record_version: Some(self.record_version.token.to_string()),
            ..self.task.clone()
        }
    }

    pub(super) fn snapshot(&self) -> DownloadSnapshot {
        DownloadSnapshot {
            task: self.task.clone(),
            records: self.records.clone(),
            last_scanned_message_id: self.last_scanned_message_id,
            pending_scan_through: self.pending_scan_through,
            history_scan: self.history_scan,
            pause_requested: self.pause_requested,
        }
    }
}

// Take the per-task lock before reading a snapshot. Never wait for I/O with
// the global task registry locked. A waiter must recheck existence after delete.
pub(super) async fn lock_task(task_id: i64) -> Result<tokio::sync::OwnedMutexGuard<()>> {
    let lock = DOWNLOAD_TASKS
        .lock()
        .await
        .get(&task_id)
        .map(|state| state.write_lock.clone())
        .ok_or_else(|| Error::not_found("下载任务不存在"))?;
    Ok(lock.lock_owned().await)
}

pub(super) async fn task_snapshot(task_id: i64) -> Result<DownloadSnapshot> {
    DOWNLOAD_TASKS
        .lock()
        .await
        .get(&task_id)
        .map(DownloadTaskState::snapshot)
        .ok_or_else(|| Error::not_found("下载任务不存在"))
}

pub(super) static DOWNLOAD_TASKS: Lazy<Arc<Mutex<HashMap<i64, DownloadTaskState>>>> =
    Lazy::new(|| Arc::new(Mutex::new(HashMap::new())));

pub(super) async fn is_running(task_id: i64) -> bool {
    DOWNLOAD_TASKS
        .lock()
        .await
        .get(&task_id)
        .is_some_and(|s| s.running && !s.pause_requested)
}
