//! Runtime task data, immutable snapshots and per-task serialization.

use super::resources;
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDeliveryWindow, TgDownloadTask, TgTemplateUpdate};
use crate::model::tg::args::atg_download_template::TgDownloadTemplate;
use crate::model::tg::download_persistence::{DownloadSnapshot, HistoryScan};
use crate::model::tg::record_history::RecordHistory;
use crate::service::tg::receipts;
use once_cell::sync::Lazy;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct ReceiptCounts {
    pub(super) confirmed: usize,
    pub(super) excluded: usize,
    pub(super) videos: usize,
    pub(super) previews: usize,
}

impl ReceiptCounts {
    pub(super) fn read(records: &RecordHistory, task: &TgDownloadTask) -> Self {
        Self::by_window(
            records,
            &TgDeliveryWindow::new(&task.rules, i32::MAX),
            &task.template_history,
        )
    }

    pub(super) fn by_window(
        records: &RecordHistory,
        current: &TgDeliveryWindow,
        history: &[TgDeliveryWindow],
    ) -> Self {
        let mut counts = Self::default();
        let mut primary = std::collections::HashSet::new();
        let mut previews = std::collections::HashSet::new();
        for record in records.iter() {
            let past = TgDeliveryWindow::find(history, record.message_id);
            let policy = past.unwrap_or(current);
            let video = record.media_type == "video";
            if video && past.is_none_or(|old| old.preview_enabled) {
                counts.videos += 1;
                counts.previews += usize::from(
                    receipts::preview_confirmed(record)
                        && previews.insert((
                            policy
                                .preview_target_chat_id
                                .as_deref()
                                .and_then(|v| v.trim().parse::<i64>().ok()),
                            record.preview_root_message_id,
                        )),
                );
            }
            if past.is_some_and(|old| old.publish_mode == "none")
                || receipts::associated(record, policy.publish_mode == "cover_reply")
            {
                // A historical association with the album root is not a photo receipt.
                counts.excluded += 1;
            } else if receipts::confirmed(&record.published_message_ids)
                && record
                    .published_message_ids
                    .iter()
                    .all(|id| primary.insert(*id))
            {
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
        records: &'a mut Arc<RecordHistory>,
    ) -> &'a mut RecordHistory {
        self.token = self.token.wrapping_add(1);
        if let Some(cache) = Arc::get_mut(&mut self.counts) {
            cache.take();
        } else {
            self.counts = Arc::default();
        }
        Arc::make_mut(records)
    }
}

type RetiredHistory = (
    Arc<RecordHistory>,
    HashMap<i32, usize>,
    std::result::Result<receipts::Index, String>,
);

// Only needed if a failed control write cannot be read back either. Keep
// the candidate separate from live progress and out of serialized snapshots.
#[derive(Clone)]
pub(super) enum PendingControl {
    Create,
    Change(Arc<DownloadSnapshot>),
    Delete,
}

impl PendingControl {
    pub(super) fn message(&self) -> &'static str {
        match self {
            Self::Create => "创建结果待核对，已停止调度，请勿重复创建",
            Self::Change(_) => "暂停或继续结果待核对，已停止调度",
            Self::Delete => "删除结果待核对，已停止调度",
        }
    }
}

pub(super) struct DownloadTaskState {
    // A durable terminal or idle stopped task has no writable records until reloaded.
    pub(super) archived: Option<super::archive::Summary>,
    pub(super) pending_control: Option<PendingControl>,
    pub(super) pending_template: Option<Arc<TgDownloadTemplate>>,
    pub(super) template_error: Option<String>,
    pub(super) record_version: RecordVersion,
    pub(super) created_instant: Option<chrono::DateTime<chrono::FixedOffset>>,
    pub(super) resources: Arc<resources::ResourceCache>,
    write_lock: Arc<Mutex<()>>,
    // Only a persisted, explicit pause cancels reads. Network failures still resume.
    pub(super) download_cancel: CancellationToken,
    pub(super) task: TgDownloadTask,
    // Records are append-only. Rebuild this transient index on restore.
    pub(super) receipt_index: std::result::Result<receipts::Index, String>,
    pub(super) record_positions: HashMap<i32, usize>,
    // Only in-flight reads participate in choosing the current file, even with years of history.
    pub(super) active_downloads: BTreeSet<usize>,
    // A hint for an uninterrupted rotation only, never persisted or restored.
    pub(super) next_turn: Option<super::state::NextTurn>,
    // Immutable snapshots can outlive the registry guard. Copy only on overlapping writes.
    pub(super) records: Arc<RecordHistory>,
    pub(super) next_record_id: u64,
    pub(super) running: bool,
    pub(super) pause_requested: bool,
    pub(super) last_scanned_message_id: Option<i32>,
    pub(super) pending_scan_through: Option<i32>,
    pub(super) history_scan: Option<HistoryScan>,
    // Older releases could leave an interrupted batch without a frozen range.
    pub(super) legacy_batch: bool,
}

impl DownloadTaskState {
    pub(super) fn new(task: TgDownloadTask) -> Self {
        Self::from_snapshot(DownloadSnapshot {
            task,
            records: Arc::default(),
            last_scanned_message_id: None,
            pending_scan_through: None,
            history_scan: None,
            pause_requested: false,
        })
    }

    pub(super) fn from_snapshot(snapshot: DownloadSnapshot) -> Self {
        let DownloadSnapshot {
            task,
            records,
            last_scanned_message_id,
            pending_scan_through,
            history_scan,
            pause_requested,
        } = snapshot;
        let mut record_positions = HashMap::with_capacity(records.len());
        let mut next_record_id = 1;
        let mut legacy_batch = false;
        let check_legacy = history_scan.is_none()
            && pending_scan_through.is_none()
            && super::daily::cursor(&task).is_none()
            && !matches!(task.status.as_str(), "completed" | "monitoring");
        for (position, record) in records.iter().enumerate() {
            if check_legacy && !legacy_batch {
                legacy_batch = record.publish_in_progress
                    || super::records::transfer_pending(record)
                    || record.message_id > last_scanned_message_id.unwrap_or(0);
            }
            record_positions.insert(record.message_id, position);
            next_record_id = next_record_id.max(record.record_id.saturating_add(1));
        }
        Self {
            archived: None,
            pending_control: None,
            legacy_batch,
            pending_template: None,
            template_error: None,
            resources: Arc::default(),
            write_lock: Arc::default(),
            download_cancel: Default::default(),
            created_instant: chrono::DateTime::parse_from_rfc3339(&task.created_at).ok(),
            receipt_index: receipts::Index::build(&task, records.iter()).map_err(|e| e.to_string()),
            task,
            record_version: Default::default(),
            active_downloads: Default::default(),
            next_turn: None,
            record_positions,
            records,
            next_record_id,
            running: false,
            pause_requested,
            last_scanned_message_id,
            pending_scan_through,
            history_scan,
        }
    }

    pub(super) fn queue_template(&mut self, template: &Arc<TgDownloadTemplate>) -> bool {
        if self.task.template_id != Some(template.id)
            || (self.pending_template.is_none()
                && self.template_error.is_none()
                && super::template_sync::matches(&self.task, template))
        {
            return false;
        }
        self.pending_template = Some(template.clone());
        self.template_error = None;
        true
    }

    pub(super) fn template_update(&self) -> Option<TgTemplateUpdate> {
        if let Some(error) = &self.template_error {
            return Some(TgTemplateUpdate {
                blocked: true,
                message: error.clone(),
            });
        }
        self.pending_template.as_ref().map(|_| TgTemplateUpdate {
            blocked: false,
            message: if self.running || self.batch_in_progress() {
                "模板已更新，当前批次结束后自动切换".to_owned()
            } else {
                "正在同步模板".to_owned()
            },
        })
    }

    pub(super) fn visible_status(&self) -> &str {
        if self.pending_control.is_some() {
            "error"
        } else {
            &self.task.status
        }
    }

    pub(super) fn visible_error(&self) -> Option<String> {
        self.pending_control
            .as_ref()
            .map(|p| p.message().to_owned())
            .or_else(|| self.task.error.clone())
    }

    pub(super) fn accepting_work(&self) -> bool {
        self.running && !self.pause_requested && self.pending_control.is_none()
    }

    pub(super) fn summary_status(&self) -> &str {
        if self.template_error.is_some() || self.pending_control.is_some() {
            "error"
        } else {
            &self.task.status
        }
    }

    pub(super) fn batch_in_progress(&self) -> bool {
        self.legacy_batch || self.pending_scan_through.is_some() || self.history_scan.is_some()
    }

    pub(super) fn task_view(&self) -> TgDownloadTask {
        TgDownloadTask {
            daily: super::daily::view(&self.task, super::daily::today()),
            status: self.visible_status().to_owned(),
            error: self.visible_error(),
            template_update: self.template_update(),
            record_version: Some(self.record_version.token.to_string()),
            ..self.task.clone()
        }
    }

    /// Retire the large allocations outside the registry guard after a successful save.
    pub(super) fn archive(&mut self, summary: super::archive::Summary) -> RetiredHistory {
        self.archived = Some(summary);
        self.record_version.counts = Arc::new(std::sync::OnceLock::from(summary.receipts));
        (
            std::mem::take(&mut self.records),
            std::mem::take(&mut self.record_positions),
            std::mem::replace(&mut self.receipt_index, Ok(Default::default())),
        )
    }

    // Install only the hydrated history. The registry identity, resource cache,
    // version and task writer belong to the original entry and must survive.
    pub(super) fn hydrate(&mut self, loaded: Self) {
        self.archived = None;
        self.records = loaded.records;
        self.receipt_index = loaded.receipt_index;
        self.record_positions = loaded.record_positions;
        self.next_record_id = loaded.next_record_id;
    }

    #[cfg(test)]
    pub(super) fn snapshot(&self) -> DownloadSnapshot {
        self.writable_snapshot().unwrap()
    }

    pub(super) fn writable_snapshot(&self) -> Result<DownloadSnapshot> {
        if let Some(pending) = &self.pending_control {
            return Err(Error::conflict(pending.message()));
        }
        if self.archived.is_some() {
            return Err(Error::Message("任务仅保留摘要，不能覆盖历史记录".into()));
        }
        Ok(DownloadSnapshot {
            task: self.task.clone(),
            records: self.records.clone(),
            last_scanned_message_id: self.last_scanned_message_id,
            pending_scan_through: self.pending_scan_through,
            history_scan: self.history_scan,
            pause_requested: self.pause_requested,
        })
    }
}

type Tasks = HashMap<i64, DownloadTaskState>;
static TASKS: Lazy<Mutex<Tasks>> = Lazy::new(Mutex::default);

fn missing_task() -> Error {
    Error::not_found("下载任务不存在")
}

// Only synchronous closures see registry entries. All I/O happens after they
// return, using values or shared immutable snapshots, never a registry guard.
pub(super) async fn read_all<T>(select: impl FnOnce(&Tasks) -> T) -> T {
    let tasks = TASKS.lock().await;
    select(&tasks)
}

pub(super) async fn read<T>(id: i64, select: impl FnOnce(&DownloadTaskState) -> T) -> Result<T> {
    read_all(|tasks| tasks.get(&id).map(select).ok_or_else(missing_task)).await
}

pub(super) async fn update<T>(
    id: i64,
    change: impl FnOnce(&mut DownloadTaskState) -> Result<T>,
) -> Result<T> {
    let mut tasks = TASKS.lock().await;
    change(tasks.get_mut(&id).ok_or_else(missing_task)?)
}

/// Publish one shared revision to all subscribers before admitting new cycles.
/// A task writer may still be committing the previous revision. It may only
/// remove the pending pointer it actually consumed.
pub(super) async fn queue_template(template: Arc<TgDownloadTemplate>) -> Vec<i64> {
    let mut tasks = TASKS.lock().await;
    let mut ids = Vec::new();
    for state in tasks.values_mut() {
        if state.queue_template(&template) {
            ids.push(state.task.task_id);
        }
    }
    ids
}

pub(super) async fn register(state: DownloadTaskState) -> Result<()> {
    let mut tasks = TASKS.lock().await;
    match tasks.entry(state.task.task_id) {
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(state);
            Ok(())
        }
        std::collections::hash_map::Entry::Occupied(_) => {
            Err(Error::Message("下载任务已注册".into()))
        }
    }
}

pub(super) async fn task_snapshot(id: i64) -> Result<DownloadSnapshot> {
    read(id, DownloadTaskState::writable_snapshot).await?
}

pub(super) async fn is_running(id: i64) -> bool {
    read(id, DownloadTaskState::accepting_work)
        .await
        .unwrap_or(false)
}

/// A writer serializes only this task. A queued waiter must not operate on a
/// replacement after the old entry was deleted while it was waiting.
pub(super) struct TaskWrite {
    id: i64,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}

pub(super) async fn lock_task(id: i64) -> Result<TaskWrite> {
    let lock = read(id, |s| s.write_lock.clone()).await?;
    let guard = lock.lock_owned().await;
    let same = read(id, |s| {
        Arc::ptr_eq(&s.write_lock, tokio::sync::OwnedMutexGuard::mutex(&guard))
    })
    .await?;
    if !same {
        return Err(missing_task());
    }
    Ok(TaskWrite { id, _guard: guard })
}

impl TaskWrite {
    pub(super) async fn snapshot(&self) -> Result<DownloadSnapshot> {
        task_snapshot(self.id).await
    }

    pub(super) async fn update<T>(
        &self,
        change: impl FnOnce(&mut DownloadTaskState) -> Result<T>,
    ) -> Result<T> {
        update(self.id, change).await
    }

    pub(super) async fn remove(self) -> Result<DownloadTaskState> {
        TASKS.lock().await.remove(&self.id).ok_or_else(missing_task)
    }
}

#[cfg(test)]
pub(super) async fn test_tasks() -> tokio::sync::MutexGuard<'static, Tasks> {
    TASKS.lock().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::tg::test_fixtures::filter_task;

    #[tokio::test]
    async fn queued_writer_cannot_target_a_replacement_with_the_same_id() {
        let mut task = filter_task();
        task.task_id = -9123441;
        let id = task.task_id;
        register(DownloadTaskState::new(task.clone()))
            .await
            .unwrap();
        let owner = lock_task(id).await.unwrap();
        let mut queued = Box::pin(lock_task(id));
        assert!(futures::poll!(&mut queued).is_pending());
        owner.remove().await.unwrap();
        task.status = "paused".into();
        register(DownloadTaskState::new(task)).await.unwrap();
        assert!(queued.await.is_err());
        let replacement = lock_task(id).await.unwrap().remove().await.unwrap();
        assert_eq!(replacement.task.status, "paused");
    }
}
