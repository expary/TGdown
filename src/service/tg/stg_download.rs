use super::delivery_error::DeliveryFailure;
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::*;
use crate::model::tg::args::atg_download_template::TgTemplateRules;
use crate::model::tg::download_persistence::{
    DownloadSnapshot, HistoryScan, TgDownloadPersistence,
};
use crate::model::tg::model::mtg_account::TgAccountModel;
use crate::model::tg::model::mtg_download_template::TgDownloadTemplateModel;
use crate::model::tg::model::mtg_keyword_library::TgKeywordLibraryModel;
use crate::service::prelude::*;
use crate::service::tg::download_scheduler::{DownloadScheduler, Reservation};
use crate::service::tg::media_pipeline;
use crate::service::tg::media_pipeline::{needs_preview, needs_primary, needs_processing, Journal};
use crate::service::tg::transfer::{self, TransferDirection, TransferScope};
use crate::service::tg::{login_pool, task_chat};
use futures::{stream::FuturesUnordered, StreamExt};
use grammers_client::media::Media;
use grammers_mtsender::InvocationError;
use grammers_session::types::{PeerId, PeerKind};
use once_cell::sync::Lazy;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use validator::Validate;

mod forward;
mod queries;
#[cfg(test)]
pub(super) use queries::list_tasks;
pub use queries::task_list;
mod resources;
mod video_cover;
#[cfg(test)]
use super::media_files::video_cover_path;
use super::media_files::{
    cleanup_enabled, complete_metadata, download_temporary_path, file_complete, media_directory,
    owned_paths, record_path, safe_name, source_directory, source_file_name, verified_source,
};
pub use resources::task_resources;

// Record versions are local to this process. A restart invalidates open browser snapshots.
struct RecordVersion {
    token: u64,
    counts: Arc<std::sync::OnceLock<queries::ReceiptCounts>>,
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
    fn edit<'a>(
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

struct DownloadTaskState {
    record_version: RecordVersion,
    created_instant: Option<chrono::DateTime<chrono::FixedOffset>>,
    resources: Arc<resources::ResourceCache>,
    write_lock: Arc<Mutex<()>>,
    // Only a persisted, explicit pause cancels reads. Network failures still resume.
    download_cancel: CancellationToken,
    task: TgDownloadTask,
    // Records are append-only. Rebuild this transient index on restore.
    record_positions: HashMap<i32, usize>,
    // Only in-flight reads participate in choosing the current file, even with years of history.
    active_downloads: BTreeSet<usize>,
    // Immutable snapshots can outlive the registry guard. Copy only on overlapping writes.
    records: Arc<Vec<TgDownloadRecord>>,
    next_record_id: u64,
    running: bool,
    pause_requested: bool,
    last_scanned_message_id: Option<i32>,
    pending_scan_through: Option<i32>,
    history_scan: Option<HistoryScan>,
}

impl DownloadTaskState {
    fn task_view(&self) -> TgDownloadTask {
        TgDownloadTask {
            record_version: Some(self.record_version.token.to_string()),
            ..self.task.clone()
        }
    }

    fn snapshot(&self) -> DownloadSnapshot {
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
async fn lock_task(task_id: i64) -> Result<tokio::sync::OwnedMutexGuard<()>> {
    let lock = DOWNLOAD_TASKS
        .lock()
        .await
        .get(&task_id)
        .map(|state| state.write_lock.clone())
        .ok_or_else(|| Error::not_found("下载任务不存在"))?;
    Ok(lock.lock_owned().await)
}

async fn task_snapshot(task_id: i64) -> Result<DownloadSnapshot> {
    DOWNLOAD_TASKS
        .lock()
        .await
        .get(&task_id)
        .map(DownloadTaskState::snapshot)
        .ok_or_else(|| Error::not_found("下载任务不存在"))
}

async fn persist_task(task_id: i64) -> Result<()> {
    let _guard = lock_task(task_id).await?;
    let snapshot = task_snapshot(task_id).await?;
    TgDownloadPersistence::save_state(&snapshot).await
}

fn needs_monitor_seed(task: &TgDownloadTask, cursor: Option<i32>) -> bool {
    task.monitor && task.rules.download_mode == "monitor" && cursor.is_none()
}

// Telegram IDs start at one. Zero is an initialized empty dialog.
fn seed_cursor(latest: Option<i32>) -> Option<i32> {
    Some(latest.unwrap_or(0))
}

const INCOMPLETE_DELIVERY: &str = "发布回执不完整，保留整组文件，请先核对目标群组";

// Older builds could reject cleanup after a successful manual retry because
// the batch copy still carried the old in-flight marker. Only revise the
// diagnostic when every attempted forward has a distinct durable receipt.
fn confirmed_forward_retry(records: &[TgDownloadRecord]) -> bool {
    let mut receipts = HashSet::new();
    for record in records {
        if record.publish_in_progress || record.error.is_some() {
            return false;
        }
        match (
            record.status.as_str(),
            record.published_message_ids.as_slice(),
        ) {
            ("pending", []) if record.forward_via_upload => (),
            ("downloaded" | "skipped", &[id]) if id > 0 && receipts.insert(id) => (),
            _ => return false,
        }
    }
    !receipts.is_empty()
}

// Cover frames and preview frames can have only a count, without per-message
// receipts. There is no safe way to filter those outputs on the next scan.
fn check_monitor_destinations(task: &TgDownloadTask) -> Result<()> {
    if !task.monitor {
        return Ok(());
    }
    // The signed Bot API dialog ID encodes the peer namespace; "supergroup" and
    // "channel" both identify channel peers. Never compare bare message IDs.
    let same =
        |id: Option<&str>| id.and_then(|v| v.trim().parse::<i64>().ok()) == Some(task.peer_id);
    if !matches!(task.rules.publish_mode.as_str(), "none" | "forward")
        && same(task.target_chat_id.as_deref())
    {
        return Err(Error::bad_request(
            "持续监听不能向来源会话发布媒体或封面，请更换发布目标或使用仅历史任务",
        ));
    }
    if task.rules.preview_enabled && same(task.rules.preview_target_chat_id.as_deref()) {
        return Err(Error::bad_request(
            "持续监听不能向来源会话发送预览视频或预览帧，请更换预览目标或使用仅历史任务",
        ));
    }
    Ok(())
}

fn restore_status(task: &mut TgDownloadTask, pause_requested: bool, records: &[TgDownloadRecord]) {
    task.current_message_id = None;
    task.current_file_name = None;
    let interrupted = matches!(task.status.as_str(), "running" | "pausing");
    let sending = task.rules.publish_mode != "none" || task.rules.preview_enabled;
    let pending = records.iter().any(|record| {
        record.publish_in_progress
            || (matches!(record.status.as_str(), "downloaded" | "skipped")
                && (needs_primary(record, &task.rules) || needs_preview(record, &task.rules)))
    });
    if sending && (interrupted || pending) {
        // Keep the actionable diagnosis on restore. A missing upload part is
        // not a receipt, and the task must remain stopped until manual review.
        let part_detail = task
            .error
            .as_deref()
            .into_iter()
            .chain(records.iter().filter_map(|record| record.error.as_deref()))
            .find(|detail| detail.contains("FILE_PART_MISSING"));
        let missing_part = part_detail.is_some();
        if task.error.is_none() && missing_part {
            task.error = part_detail.map(str::to_owned);
        }
        task.status = "error".into();
        let message = if missing_part {
            "Telegram 合并上传文件时缺少分块（FILE_PART_MISSING），请核对目标群后手动重试。详见消息明细"
        } else if task.rules.publish_mode == "forward" {
            "转发进度未完成，请先核对转发目标，再手动继续"
        } else {
            "发布或预览进度未完成，请先核对目标群组，再手动继续"
        };
        let previous = task.error.take().filter(|old| !old.is_empty());
        task.error = Some(match previous {
            Some(old) if old.contains(message) => old,
            Some(old) => format!("{message}。{old}"),
            None => message.into(),
        });
    } else if pause_requested || task.status == "pausing" {
        task.status = "paused".into();
    } else if task.status == "error"
        && task.rules.publish_mode == "forward"
        && !task.rules.preview_enabled
        && task.error.as_deref() == Some(INCOMPLETE_DELIVERY)
        && confirmed_forward_retry(records)
    {
        task.error = Some("已发送的消息回执已保存，任务在清理文件时停止。点击「重试」会跳过已确认的消息，继续处理剩余任务。".into());
    } else if interrupted {
        task.status = restored_task_status(&task.status, &task.rules.publish_mode).into();
    }
}

fn validate_history_scan(
    history: Option<HistoryScan>,
    cursor: Option<i32>,
    pending: Option<i32>,
    records: &[TgDownloadRecord],
) -> Result<()> {
    if let Some(page) = history {
        if page.before <= 0
            || page.newest < page.before
            || page.selected > records.len()
            || pending.is_some()
            || cursor.is_some()
            || records.iter().rev().take(page.selected).any(|r| {
                r.status != "pending"
                    || r.publish_in_progress
                    || !r.published_message_ids.is_empty()
            })
        {
            return Err(Error::bad_request(
                "历史分页位置与任务记录不符，已停止扫描，请核对任务快照",
            ));
        }
    }
    Ok(())
}

fn restore_snapshot(snapshot: DownloadSnapshot) -> DownloadTaskState {
    let mut task = snapshot.task;
    // Older versions rejected noforwards before scanning any files. Keep the
    // failed task stopped and let its owner explicitly retry with the new route.
    if task.status == "error"
        && task.rules.publish_mode == "forward"
        && snapshot.records.is_empty()
        && task.error.as_deref()
            == Some("来源群或消息已开启内容保护，不能转发或下载。请联系来源管理员确认权限。")
    {
        task.error = Some("上次因来源限制直接转发而停止，尚未发送。点击「重试」可重新扫描并下载媒体，再上传到目标群。".into());
    }
    if task.upload_mode.is_empty() {
        task.upload_mode = if task.bot_id.is_some() {
            "bot".into()
        } else {
            task.rules.upload_mode.clone()
        };
    }
    task.rules.upload_mode = task.upload_mode.clone();
    let mut records = Arc::unwrap_or_clone(snapshot.records);
    if task.rules.group_mode != "message" {
        reconcile_cover_reply_records(&task.rules, &mut records);
    }
    for record in &mut records {
        if record.status == "downloading" {
            record.status = if record.local_path.is_some() {
                "downloaded".into()
            } else {
                "pending".into()
            };
        }
    }
    restore_status(&mut task, snapshot.pause_requested, &records);
    if let Err(err) = validate_history_scan(
        snapshot.history_scan,
        snapshot.last_scanned_message_id,
        snapshot.pending_scan_through,
        &records,
    ) {
        task.status = "error".into();
        task.error = Some(err.to_string());
    }
    if task.status != "completed" {
        if let Err(error) = check_monitor_destinations(&task) {
            task.status = "error".into();
            let reason = error.to_string();
            if !task
                .error
                .as_deref()
                .is_some_and(|old| old.contains(&reason))
            {
                task.error = Some(match task.error.take() {
                    Some(old) => format!("{reason}。{old}"),
                    None => reason,
                });
            }
        }
    }
    let mut last_scanned_message_id = snapshot.last_scanned_message_id;
    if task.monitor
        && task.status == "monitoring"
        && records.is_empty()
        && snapshot.pending_scan_through.is_none()
    {
        // Older versions left a successful empty initial scan uninitialized.
        last_scanned_message_id = seed_cursor(last_scanned_message_id);
    }
    let next_record_id = records
        .iter()
        .map(|record| record.record_id)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    DownloadTaskState {
        resources: Arc::default(),
        write_lock: Arc::default(),
        download_cancel: Default::default(),
        created_instant: chrono::DateTime::parse_from_rfc3339(&task.created_at).ok(),
        task,
        record_version: Default::default(),
        active_downloads: Default::default(),
        record_positions: records
            .iter()
            .enumerate()
            .map(|(position, record)| (record.message_id, position))
            .collect(),
        records: Arc::new(records),
        next_record_id,
        running: false,
        pause_requested: snapshot.pause_requested,
        last_scanned_message_id,
        pending_scan_through: snapshot.pending_scan_through,
        history_scan: snapshot.history_scan,
    }
}

pub async fn restore_tasks() -> Result<()> {
    let snapshots = TgDownloadPersistence::load_all().await?;
    let mut tasks = DOWNLOAD_TASKS.lock().await;
    for snapshot in snapshots {
        let state = restore_snapshot(snapshot);
        tasks.insert(state.task.task_id, state);
    }
    drop(tasks);
    if !DOWNLOAD_TASKS.lock().await.is_empty() {
        ensure_task_worker();
        let task_ids = DOWNLOAD_TASKS
            .lock()
            .await
            .values()
            .filter(|state| should_schedule_task(&state.task.status, state.task.monitor))
            .map(|state| state.task.task_id)
            .collect::<Vec<_>>();
        for task_id in task_ids {
            schedule_task(task_id);
        }
    }
    Ok(())
}

static DOWNLOAD_TASKS: Lazy<Arc<Mutex<HashMap<i64, DownloadTaskState>>>> =
    Lazy::new(|| Arc::new(Mutex::new(HashMap::new())));
static TASK_WORKER_STARTED: AtomicBool = AtomicBool::new(false);
static TASK_SCHEDULER: Lazy<Arc<DownloadScheduler>> =
    Lazy::new(|| DownloadScheduler::new(crate::config::APPCOFIG.workers.tg_max_concurrent_tasks));

fn schedule_task(task_id: i64) {
    TASK_SCHEDULER.schedule(task_id, |id, reservation| {
        transfer::in_task(id, run_task_once(id, reservation))
    });
}

static MEDIA_DOWNLOAD_LOCKS: Lazy<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

async fn media_download_lock(path: &PathBuf) -> Arc<Mutex<()>> {
    let mut locks = MEDIA_DOWNLOAD_LOCKS.lock().await;
    // Remove unused entries to avoid retaining one mutex for every message ever
    // downloaded. A lock held by another caller is retained until its download ends.
    locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    locks
        .entry(path.clone())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn should_schedule_task(status: &str, monitor: bool) -> bool {
    status == "pending" || (monitor && status == "monitoring")
}

fn restored_task_status<'a>(status: &'a str, publish_mode: &str) -> &'a str {
    if !matches!(status, "running" | "pausing") {
        return status;
    }
    if publish_mode == "none" {
        "pending"
    } else {
        "error"
    }
}

fn reconcile_cover_reply_records(rules: &TgTemplateRules, records: &mut [TgDownloadRecord]) {
    if rules.publish_mode != "cover_reply" {
        return;
    }
    // Older snapshots have no explicit branch marker. Infer a rootless send
    // only when the entire group is video and neither cover nor title was possible.
    let legacy_no_cover = rules.cover_source == "none" && rules.caption_replacements.is_empty();
    let possible_root = records
        .iter()
        .filter(|r| {
            let caption = if rules.caption_mode == "template" {
                &rules.caption_template
            } else {
                &r.caption
            };
            r.media_type != "video"
                || r.cover_published
                || r.publish_root_message_id.is_some()
                || r.cover_frames_sent > 0
                || (!r.without_cover && !(legacy_no_cover && caption.trim().is_empty()))
        })
        .filter_map(|r| r.grouped_id)
        .collect::<HashSet<_>>();
    let completed_groups = records
        .iter()
        .filter(|record| {
            record.grouped_id.is_some()
                && record.media_type == "video"
                && !record.published_message_ids.is_empty()
        })
        .filter_map(|record| record.grouped_id)
        .collect::<HashSet<_>>();
    for record in records {
        let group_id = record.grouped_id;
        if group_id.is_some_and(|id| completed_groups.contains(&id) && possible_root.contains(&id))
        {
            record.cover_published = true;
        }
    }
}

// `limit` is the number of media items requested by the UI. Telegram history
// also contains text and service messages, so the iterator must be allowed to
// inspect more messages before deciding that the requested media is unavailable.
const MAX_SCAN_MESSAGES: usize = 5000;
// Allow the rest of the last Telegram album and one lookahead message. The
// lookahead must never be included in the cursor of the completed batch.
const SCAN_ALBUM_LOOKAHEAD: usize = 10;
const MONITOR_SCAN_MEDIA_LIMIT: u16 = 200;

fn monitor_batch_size(configured: Option<std::num::NonZeroU16>) -> u16 {
    configured.map_or(MONITOR_SCAN_MEDIA_LIMIT, |n| {
        n.get().min(MONITOR_SCAN_MEDIA_LIMIT)
    })
}

fn peer_ref(peer_id: i64, chat_type: &str) -> Result<PeerId> {
    let id = PeerId::from_bot_api_dialog_id(peer_id)
        .ok_or_else(|| Error::bad_request("群组编号无效"))?;
    let kind = match chat_type {
        "group" => PeerKind::Chat,
        "supergroup" | "channel" => PeerKind::Channel,
        _ => return Err(Error::bad_request("会话类型无效")),
    };
    if id.kind() != kind {
        return Err(Error::bad_request("群组编号与会话类型不匹配"));
    }
    Ok(id)
}

fn ensure_message_peer(requested: PeerId, actual: PeerId) -> Result<()> {
    if requested == actual {
        return Ok(());
    }
    Err(Error::Message(format!(
        "Telegram 返回了非目标会话消息：请求会话 {}，消息会话 {}",
        requested.bot_api_dialog_id_unchecked(),
        actual.bot_api_dialog_id_unchecked()
    )))
}

fn has_cleanup_receipt(rules: &TgTemplateRules, record: &TgDownloadRecord) -> bool {
    let confirmed = !record.published_message_ids.is_empty()
        && record.published_message_ids.iter().all(|id| *id > 0);
    if !confirmed || record.publish_in_progress {
        return false;
    }
    if rules.publish_mode == "cover_reply" && record.media_type != "video" {
        return record.media_type == "image"
            && record.cover_published
            && record.cover_image_confirmed;
    }
    !rules.preview_enabled
        || record.media_type != "video"
        || (record.preview_published && record.preview_root_message_id.is_some_and(|id| id > 0))
}

fn pending_forward_download(task: &TgDownloadTask, record: &TgDownloadRecord) -> bool {
    task.rules.publish_mode == "forward" && record.forward_via_upload && transfer_pending(record)
}

fn needs_batch(task: &TgDownloadTask, record: &TgDownloadRecord) -> bool {
    if pending_forward_download(task, record) {
        return true;
    }
    let rules = &task.rules;
    matches!(record.status.as_str(), "downloaded" | "skipped")
        && (needs_primary(record, rules)
            || needs_preview(record, rules)
            || needs_processing(record, rules)
            || (cleanup_enabled(rules)
                && (rules.publish_mode != "forward" || record.forward_via_upload)
                && has_cleanup_receipt(rules, record)
                && owned_paths(task, record).next().is_some()))
}

// Record positions are append-only while a worker holds the task. Keep just
// indices here and read fresh metadata after each album finishes downloading.
#[derive(Default)]
struct BatchPlan {
    members: Vec<usize>,
    downloads: Vec<usize>,
}

impl BatchPlan {
    fn records(&self, all: &[TgDownloadRecord]) -> Vec<TgDownloadRecord> {
        self.members.iter().map(|&i| all[i].clone()).collect()
    }
}

fn plan_batches(task: &TgDownloadTask, records: &[TgDownloadRecord]) -> Vec<BatchPlan> {
    selected_plans(task, records, |record| needs_batch(task, record))
}

fn selected_plans(
    task: &TgDownloadTask,
    records: &[TgDownloadRecord],
    select: impl Fn(&TgDownloadRecord) -> bool,
) -> Vec<BatchPlan> {
    let rules = &task.rules;
    // Keep the entire album (and its original position) when only one member
    // remains pending. Do not copy completed albums, captions or file paths.
    let selected_groups: HashSet<_> = if rules.group_mode == "message" {
        HashSet::new()
    } else {
        records
            .iter()
            .filter(|r| r.grouped_id.is_some() && select(r))
            .filter_map(|r| r.grouped_id)
            .collect()
    };
    let mut batches = Vec::<BatchPlan>::new();
    let mut grouped = HashMap::new();
    for (position, record) in records.iter().enumerate() {
        let download = pending_forward_download(task, record);
        if !download && !matches!(record.status.as_str(), "downloaded" | "skipped") {
            continue;
        }
        let index = if let Some(group) = record.grouped_id.filter(|_| rules.group_mode != "message")
        {
            if !selected_groups.contains(&group) {
                continue;
            }
            *grouped.entry(group).or_insert(batches.len())
        } else {
            if !select(record) {
                continue;
            }
            batches.len()
        };
        if index == batches.len() {
            batches.push(BatchPlan::default());
        }
        batches[index].members.push(position);
        if download {
            batches[index].downloads.push(position);
        }
    }
    batches
}

#[cfg(test)]
fn publish_batches(
    task: &TgDownloadTask,
    records: &[TgDownloadRecord],
) -> Vec<Vec<TgDownloadRecord>> {
    plan_batches(task, records)
        .into_iter()
        .map(|plan| plan.records(records))
        .collect()
}

async fn cleanup_batch(
    task: &TgDownloadTask,
    records: &mut [TgDownloadRecord],
    journal: &impl Journal,
) -> Result<()> {
    if !cleanup_enabled(&task.rules)
        || (task.rules.publish_mode == "forward" && !records.iter().any(|r| r.forward_via_upload))
    {
        return Ok(());
    }
    if records.iter().any(|r| {
        r.publish_in_progress || needs_primary(r, &task.rules) || needs_preview(r, &task.rules)
    }) {
        tracing::warn!(
            count = records.len(),
            sending = records.iter().filter(|r| r.publish_in_progress).count(),
            missing = records
                .iter()
                .filter(|r| needs_primary(r, &task.rules))
                .count(),
            preview = records
                .iter()
                .filter(|r| needs_preview(r, &task.rules))
                .count(),
            "发布状态未确认，已保留整组文件"
        );
        return Err(Error::Message(INCOMPLETE_DELIVERY.into()));
    }
    // Also re-checkpoint when resuming after a failed save. In-memory receipts
    // may be newer than the last committed snapshot in that case.
    journal.confirm(records).await?;
    let mut removed = false;
    for record in records.iter_mut() {
        if (task.rules.publish_mode == "forward" && !record.forward_via_upload)
            || !has_cleanup_receipt(&task.rules, record)
        {
            continue;
        }
        for path in owned_paths(task, record) {
            if let Err(error) = tokio::fs::remove_file(&path).await {
                if error.kind() != std::io::ErrorKind::NotFound {
                    return Err(Error::Message(format!("已发布，清理本地文件失败: {error}")));
                }
            }
            for field in [&mut record.local_path, &mut record.processed_path] {
                if field.as_deref().map(std::path::Path::new) == Some(path.as_path()) {
                    *field = None;
                }
            }
            removed = true;
        }
    }
    if removed {
        journal.confirm(records).await?;
    }
    Ok(())
}

struct TaskJournal(i64);

fn record_failure(
    state: &mut DownloadTaskState,
    batch: &[TgDownloadRecord],
    failure: &DeliveryFailure,
) {
    if failure.source.is_none() && failure.clear_intent.is_empty() {
        return;
    }
    let records = state.record_version.edit(&mut state.records);
    for original in batch {
        let id = original.message_id;
        let Some(current) = state
            .record_positions
            .get(&id)
            .and_then(|&index| records.get_mut(index))
        else {
            continue;
        };
        if current.record_id != original.record_id {
            continue;
        }
        if failure.clear_intent.contains(&id) {
            current.publish_in_progress = original.publish_in_progress;
            current.error.clone_from(&original.error);
        }
        if failure.source == Some(id) {
            current.error = Some(failure.to_string());
        }
    }
}

fn merge_batch(
    state: &mut DownloadTaskState,
    batch: &[TgDownloadRecord],
    sending: &[i32],
) -> Result<()> {
    // Check the complete mapping before touching a receipt or making an Arc
    // copy. A mismatch at the end must leave the first record untouched too.
    let mut seen = HashSet::with_capacity(batch.len());
    for record in batch {
        let current = state
            .record_positions
            .get(&record.message_id)
            .and_then(|&position| state.records.get(position))
            .ok_or_else(|| Error::not_found("下载记录不存在"))?;
        if !seen.insert(record.message_id)
            || current.record_id != record.record_id
            || current.message_id != record.message_id
            || current.forward_via_upload != record.forward_via_upload
            || current.source_media != record.source_media
            || current.media_type != record.media_type
            || current.grouped_id != record.grouped_id
        {
            return Err(Error::Message(format!(
                "消息 {} 的发布记录与本批附件不匹配，已保留原回执",
                record.message_id
            )));
        }
    }
    if sending.iter().any(|id| !seen.contains(id)) {
        return Err(Error::Message(
            "发送范围包含未选中的消息，已阻止发送".into(),
        ));
    }
    let records = state.record_version.edit(&mut state.records);
    for record in batch {
        let current = &mut records[state.record_positions[&record.message_id]];
        current.clone_from(record);
        if sending.contains(&record.message_id) {
            current.publish_in_progress = true;
            current.error = None;
        }
    }
    Ok(())
}

impl Journal for TaskJournal {
    async fn begin(&self, batch: &[TgDownloadRecord], ids: &[i32], interval: u16) -> Result<bool> {
        // A long configured interval must not block a pause for up to an hour.
        for _ in 0..interval {
            if !is_running(self.0).await {
                return Ok(false);
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        let _guard = lock_task(self.0).await?;
        let snapshot = {
            let mut tasks = DOWNLOAD_TASKS.lock().await;
            let state = tasks
                .get_mut(&self.0)
                .ok_or_else(|| Error::not_found("下载任务不存在"))?;
            if state.pause_requested || !state.running {
                return Ok(false);
            }
            merge_batch(state, batch, ids)?;
            state.snapshot()
        };
        if let Err(error) = TgDownloadPersistence::save_state(&snapshot).await {
            // The per-task write guard is still held, and no send was permitted.
            if let Some(state) = DOWNLOAD_TASKS.lock().await.get_mut(&self.0) {
                merge_batch(state, batch, &[])?;
            }
            return Err(Error::Message(format!(
                "无法保存发送前状态，已阻止发送: {error}"
            )));
        }
        Ok(true)
    }

    async fn confirm(&self, batch: &[TgDownloadRecord]) -> Result<()> {
        let _guard = lock_task(self.0).await?;
        let snapshot = {
            let mut tasks = DOWNLOAD_TASKS.lock().await;
            let state = tasks
                .get_mut(&self.0)
                .ok_or_else(|| Error::not_found("下载任务不存在"))?;
            merge_batch(state, batch, &[])?;
            state.snapshot()
        };
        TgDownloadPersistence::save_state(&snapshot)
            .await
            .map_err(|e| {
                Error::Message(format!(
                    "保存媒体处理或发送回执失败，已停止，请先核对目标群组: {e}"
                ))
            })
    }
}

async fn is_running(task_id: i64) -> bool {
    DOWNLOAD_TASKS
        .lock()
        .await
        .get(&task_id)
        .is_some_and(|s| s.running && !s.pause_requested)
}

fn pending_copy(snapshot: &DownloadSnapshot, record: &TgDownloadRecord, through: i32) -> bool {
    record.message_id > snapshot.last_scanned_message_id.unwrap_or(0)
        && record.message_id <= through
        && media_pipeline::requires_local_copy(record, &snapshot.task.rules)
}

fn check_copy(
    task: &TgDownloadTask,
    batch: &[TgDownloadRecord],
    record: &TgDownloadRecord,
    check_digest: bool,
) -> Result<bool> {
    let source = verified_source(task, record)?;
    media_pipeline::valid_local_copy(task, record, batch, &source, check_digest).map_err(|e| {
        Error::Message(format!(
            "消息 {} 的处理副本校验失败，已保留进度: {e}",
            record.message_id
        ))
    })
}

// Only invalidate the working copy of this album. The journal replaces saved
// paths after the atomic rebuild without changing delivery receipts.
fn validate_pending_copies(
    task: &TgDownloadTask,
    mut batch: Vec<TgDownloadRecord>,
    previous: i32,
    through: i32,
) -> Result<Vec<TgDownloadRecord>> {
    for index in 0..batch.len() {
        let record = &batch[index];
        if record.message_id > previous
            && record.message_id <= through
            && media_pipeline::requires_local_copy(record, &task.rules)
            && record.processed_path.is_some()
            && !check_copy(task, &batch, record, true)?
        {
            let record = &mut batch[index];
            record.processed_path = None;
            record.checksum = None;
            record.checksum_algorithm = None;
        }
    }
    Ok(batch)
}

async fn publish_pending(task: &TgDownloadTask) -> Result<()> {
    let id = task.task_id;
    let snapshot = task_snapshot(id).await?;
    if snapshot.pause_requested {
        return Ok(());
    }
    let previous = snapshot.last_scanned_message_id.unwrap_or(0);
    let validate_through = snapshot
        .pending_scan_through
        .filter(|_| task.rules.publish_mode == "none");
    let batches = match validate_through {
        Some(through) => selected_plans(task, &snapshot.records, |r| {
            needs_batch(task, r) || pending_copy(&snapshot, r, through)
        }),
        None => plan_batches(task, &snapshot.records),
    };
    drop(snapshot);
    let journal = TaskJournal(id);
    for mut plan in batches {
        if !is_running(id).await {
            break;
        }
        // Forwarded videos can be gigabytes each. Never wait for the entire
        // history window before delivering and cleaning up the first album.
        if !plan.downloads.is_empty() {
            download_positions(task, std::mem::take(&mut plan.downloads)).await?;
        }
        let mut batch = {
            let tasks = DOWNLOAD_TASKS.lock().await;
            let state = tasks
                .get(&id)
                .ok_or_else(|| Error::not_found("下载任务不存在"))?;
            if state.pause_requested || !state.running {
                break;
            }
            plan.records(&state.records)
        };
        if let Some(through) = validate_through {
            let current = task.clone();
            batch = tokio::task::spawn_blocking(move || {
                validate_pending_copies(&current, batch, previous, through)
            })
            .await
            .map_err(|_| Error::Message("本批媒体检查中断，已保留进度".into()))??;
            if !batch.iter().any(|r| needs_batch(task, r)) {
                continue;
            }
        }
        if batch.iter().any(transfer_pending) {
            return Err(Error::Message(
                "本组仍有未下载的媒体，已保留进度并停止发送".into(),
            ));
        }
        let result = async {
            if task.rules.publish_mode == "forward"
                && batch
                    .iter()
                    .any(|r| r.forward_via_upload && needs_primary(r, &task.rules))
            {
                forward::check_batch(task, &batch).await?;
            }
            media_pipeline::process_and_publish(task, &mut batch, &journal).await
        }
        .await;
        match result {
            Ok(false) => break,
            Ok(true) => cleanup_batch(task, &mut batch, &journal).await?,
            Err(error) => {
                if let Some(state) = DOWNLOAD_TASKS.lock().await.get_mut(&id) {
                    record_failure(state, &batch, &error);
                }
                return Err(error.error);
            }
        }
    }
    Ok(())
}

fn media_info(media: &Media) -> Option<(String, String, Option<u64>, TgMediaIdentity)> {
    match media {
        Media::Photo(photo) if photo.raw.photo.is_some() => Some((
            "photo.jpg".into(),
            "image".into(),
            photo.size().map(|value| value as u64),
            TgMediaIdentity::Photo(photo.id()),
        )),
        Media::Document(document) if document.raw.document.is_some() => {
            let name = document.name().unwrap_or("document.bin");
            let mime_type = document
                .mime_type()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let media_type = if mime_type.starts_with("video/") {
                "video"
            } else if mime_type.starts_with("image/") {
                "image"
            } else {
                "file"
            };
            Some((
                safe_name(name),
                media_type.into(),
                document.size().map(|v| v as u64),
                TgMediaIdentity::Document(document.id()),
            ))
        }
        Media::Sticker(sticker) if sticker.document.raw.document.is_some() => Some((
            "sticker.webp".into(),
            "sticker".into(),
            sticker.document.size().map(|v| v as u64),
            TgMediaIdentity::Document(sticker.document.id()),
        )),
        _ => None,
    }
}

fn contains_keyword(text: &str, keywords: &[String]) -> bool {
    keywords.iter().any(|keyword| {
        !keyword.trim().is_empty() && text.to_lowercase().contains(&keyword.trim().to_lowercase())
    })
}

fn media_type_matches(media_types: &[String], item: &TgMediaItem) -> bool {
    media_types.is_empty() || media_types.iter().any(|value| value == &item.media_type)
}

fn size_matches(rules: &TgTemplateRules, item: &TgMediaItem) -> bool {
    let min = u64::from(rules.min_size_mb).saturating_mul(1024 * 1024);
    let max = u64::from(rules.max_size_mb).saturating_mul(1024 * 1024);
    if min == 0 && max == 0 {
        return true;
    }
    let Some(size) = item.size else {
        return false;
    };
    (min == 0 || size >= min) && (max == 0 || size <= max)
}

fn item_excluded(rules: &TgTemplateRules, item: &TgMediaItem) -> bool {
    contains_keyword(&item.caption, &rules.exclude_keywords)
}

fn item_keyword_matches(keywords: &[String], item: &TgMediaItem) -> bool {
    keywords.is_empty() || contains_keyword(&item.caption, keywords)
}

fn task_media_matches(
    task: &TgDownloadTask,
    item: &TgMediaItem,
    _group_caption: &str,
    group_has_keyword: bool,
) -> bool {
    let rules = &task.rules;
    if !media_type_matches(&task.media_types, item) || !size_matches(rules, item) {
        return false;
    }
    if item_excluded(rules, item) {
        return false;
    }
    if task.caption_keywords.is_empty() {
        return true;
    }
    let item_has_keyword = item_keyword_matches(&task.caption_keywords, item);
    let group_matches = match rules.keyword_scope.as_str() {
        "group" => group_has_keyword,
        _ if rules.include_album_siblings => group_has_keyword,
        _ => item_has_keyword,
    };
    group_matches && (rules.include_album_siblings || item_has_keyword)
}

/// Apply task rules to one message or one complete Telegram album.
fn filter_task_group(task: &TgDownloadTask, group: Vec<TgMediaItem>) -> Vec<TgMediaItem> {
    let group_caption = group
        .iter()
        .map(|item| item.caption.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if task.rules.keyword_scope == "group"
        && contains_keyword(&group_caption, &task.rules.exclude_keywords)
    {
        return Vec::new();
    }
    let group_has_keyword = task.caption_keywords.is_empty()
        || if task.rules.keyword_scope == "group" {
            contains_keyword(&group_caption, &task.caption_keywords)
        } else {
            group
                .iter()
                .any(|item| item_keyword_matches(&task.caption_keywords, item))
        };
    group
        .into_iter()
        .filter(|item| task_media_matches(task, item, &group_caption, group_has_keyword))
        .collect()
}

/// Resolve the requested scan order while keeping old requests newest-first.
/// The reverse field is retained as a compatibility alias where true means oldest-first.
fn scan_ascending(arg: &TgMediaScan) -> Result<bool> {
    match arg.order.as_deref() {
        Some("asc") => Ok(true),
        Some("desc") => Ok(false),
        Some(_) => Err(Error::bad_request("下载顺序必须为 asc 或 desc")),
        None => Ok(arg.reverse.unwrap_or(false)),
    }
}

fn normalized_order(order: Option<&str>, reverse: Option<bool>) -> Result<String> {
    match order {
        Some("asc") => Ok("asc".into()),
        Some("desc") => Ok("desc".into()),
        Some(_) => Err(Error::bad_request("下载顺序必须为 asc 或 desc")),
        None if reverse.unwrap_or(false) => Ok("asc".into()),
        None => Ok("desc".into()),
    }
}

fn task_order(
    requested_order: Option<&str>,
    requested_reverse: Option<bool>,
    template_order: Option<&str>,
) -> Result<String> {
    if requested_order.is_some() || requested_reverse.is_some() {
        return normalized_order(requested_order, requested_reverse);
    }
    match template_order {
        Some(value @ ("asc" | "desc")) => Ok(value.into()),
        Some(_) => Err(Error::bad_request("下载顺序必须为 asc 或 desc")),
        None => Ok("desc".into()),
    }
}

pub async fn scan(VJson(arg): VJson<TgMediaScan>) -> impl IntoResponse {
    ApiResponse::from_result(scan_impl(arg).await)
}

async fn scan_impl(arg: TgMediaScan) -> Result<Vec<TgMediaItem>> {
    scan_batch(arg, None, None, None)
        .await
        .map(|page| page.items)
}

fn backfill_timestamp(rules: &TgTemplateRules) -> Result<Option<i64>> {
    if rules.backfill_mode != "date" || rules.download_mode == "monitor" {
        return Ok(None);
    }
    let value = rules.backfill_date.as_deref().unwrap_or_default().trim();
    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .ok()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .map(|date| Some(date.and_utc().timestamp()))
        .ok_or_else(|| Error::bad_request("回溯起始日期格式无效"))
}

// A truncated initial result would advance the monitor past undownloaded history.
// Reject the whole scan before it can return a cursor or a partial album.
fn append_scan_group(
    task: &TgDownloadTask,
    selected: &mut Vec<TgMediaItem>,
    group: Vec<TgMediaItem>,
    backfill_limit: Option<std::num::NonZeroU16>,
) -> Result<()> {
    let mut matched = filter_task_group(task, group);
    if task.rules.publish_mode == "forward" {
        forward::group_transport(&mut matched);
    }
    if let Some(limit) = backfill_limit {
        if selected.len() + matched.len() > usize::from(limit.get()) {
            return Err(Error::bad_request(format!(
                "首次回溯匹配超过 {limit} 条，本轮未下载。请缩小回溯范围或调整首次回溯上限。"
            )));
        }
    }
    selected.extend(matched);
    Ok(())
}

fn within_scan_window(
    scanned: usize,
    pending_group_id: Option<i64>,
    next_group_id: Option<i64>,
) -> Result<bool> {
    if scanned < MAX_SCAN_MESSAGES {
        return Ok(true);
    }
    if pending_group_id.is_none() || pending_group_id != next_group_id {
        return Ok(false);
    }
    if scanned >= MAX_SCAN_MESSAGES + SCAN_ALBUM_LOOKAHEAD - 1 {
        return Err(Error::bad_request("相册超出预期大小，已保留本轮扫描游标"));
    }
    Ok(true)
}

struct ScanPage {
    items: Vec<TgMediaItem>,
    through: Option<i32>,
    before: Option<i32>,
}

impl ScanPage {
    fn empty(through: Option<i32>) -> Self {
        Self {
            items: Vec::new(),
            through,
            before: None,
        }
    }
}

/// One source window. A boundary lookahead is never consumed as a new page's
/// first item; the next request uses the last consumed ID as an exclusive offset.
struct ScanWindow<'a> {
    task: Option<&'a TgDownloadTask>,
    after: Option<i32>,
    previous: Option<HistoryScan>,
    requested: usize,
    backfill_limit: Option<std::num::NonZeroU16>,
    date: Option<i64>,
    unlimited: bool,
    scanned: usize,
    last: Option<i32>,
    highest: Option<i32>,
    selected: Vec<TgMediaItem>,
    group: Vec<TgMediaItem>,
    group_id: Option<i64>,
}

impl<'a> ScanWindow<'a> {
    fn new(
        task: Option<&'a TgDownloadTask>,
        after: Option<i32>,
        previous: Option<HistoryScan>,
        limit: u16,
        backfill_limit: Option<std::num::NonZeroU16>,
    ) -> Result<Self> {
        let unlimited = task
            .is_some_and(|t| matches!(t.rules.backfill_mode.as_str(), "all" | "date"))
            && after.is_none();
        let date = task
            .map(|t| backfill_timestamp(&t.rules))
            .transpose()?
            .flatten();
        Ok(Self {
            task,
            after,
            previous,
            date,
            unlimited,
            backfill_limit,
            requested: if unlimited {
                usize::MAX
            } else {
                usize::from(limit)
            },
            scanned: 0,
            last: None,
            highest: previous.map(|page| page.newest),
            selected: Vec::new(),
            group: Vec::new(),
            group_id: None,
        })
    }

    fn matched(&self) -> usize {
        self.previous.map_or(0, |page| page.selected) + self.selected.len()
    }

    fn flush(&mut self) -> Result<()> {
        if let Some(task) = self.task.filter(|_| !self.group.is_empty()) {
            append_scan_group(
                task,
                &mut self.selected,
                std::mem::take(&mut self.group),
                self.backfill_limit,
            )?;
            self.group_id = None;
            if let Some(limit) = self.backfill_limit {
                if self.matched() > usize::from(limit.get()) {
                    return Err(Error::bad_request(format!("首次回溯匹配超过 {limit} 条，本轮未下载。请缩小回溯范围或调整首次回溯上限。")));
                }
            }
        }
        Ok(())
    }

    fn wants_more(&self) -> bool {
        self.matched() < self.requested
            && (self.unlimited || self.scanned < MAX_SCAN_MESSAGES || self.group_id.is_some())
    }

    fn push(
        &mut self,
        id: i32,
        date: i64,
        group: Option<i64>,
        item: Option<TgMediaItem>,
    ) -> Result<bool> {
        if !self.unlimited && !within_scan_window(self.scanned, self.group_id, group)? {
            return Ok(false);
        }
        if self.previous.is_some_and(|previous| id >= previous.before) {
            return Err(Error::Message(
                "历史分页返回了重复消息，已保留上次位置".into(),
            ));
        }
        if self.date.is_some_and(|start| date < start) {
            if self.after.is_none() {
                self.highest.get_or_insert(id);
                return Ok(false);
            }
            self.scanned += 1;
            self.last = Some(id);
            return Ok(true);
        }
        if !self.group.is_empty() && self.group_id != group {
            self.flush()?;
            if self.matched() >= self.requested {
                return Ok(false);
            }
        }
        self.scanned += 1;
        self.last = Some(id);
        self.highest = Some(self.highest.map_or(id, |current| current.max(id)));
        let Some(item) = item else {
            return Ok(true);
        };
        if let Some(task) = self.task {
            self.group.push(item);
            if matches!(task.rules.group_mode.as_str(), "album" | "auto") && group.is_some() {
                self.group_id = group;
            } else {
                self.flush()?;
            }
        } else {
            self.selected.push(item);
        }
        Ok(true)
    }

    fn finish(mut self, ascending: bool, exhausted: bool) -> Result<ScanPage> {
        self.flush()?;
        let incremental = self.after.is_some();
        let before = if !exhausted
            && self.task.is_some()
            && !incremental
            && !self.unlimited
            && self.scanned >= MAX_SCAN_MESSAGES
            && self.matched() < self.requested
        {
            self.last.filter(|&id| id > 1)
        } else {
            None
        };
        if self.previous.is_none() && before.is_none() && incremental != ascending {
            self.selected.reverse();
        }
        Ok(ScanPage {
            items: self.selected,
            through: if incremental { self.last } else { self.highest },
            before,
        })
    }
}

async fn scan_batch(
    arg: TgMediaScan,
    after_message_id: Option<i32>,
    task: Option<&TgDownloadTask>,
    previous: Option<HistoryScan>,
) -> Result<ScanPage> {
    arg.validate()
        .map_err(|e| Error::bad_request(format!("参数校验失败: {e}")))?;
    let ascending = scan_ascending(&arg)?;
    let cfg = TgAccountModel::get_login_config(arg.account_id).await?;
    let entry = login_pool::get_or_create(arg.account_id, cfg.api_id, &cfg.session_path).await?;
    let (client, session) = {
        let sess = entry.lock().await;
        if !sess
            .client
            .is_authorized()
            .await
            .map_err(|e| Error::Message(format!("检查登录状态失败: {e}")))?
        {
            return Err(Error::bad_request("该账号尚未登录"));
        }
        (sess.client.clone(), sess.session.clone())
    };
    let peer_id = peer_ref(arg.peer_id, &arg.chat_type)?;
    let peer = task_chat::resolve(&client, &session, peer_id)
        .await
        .map_err(|e| Error::Message(format!("解析群组失败: {e}")))?;
    // noforwards concerns the direct forward RPC. The reader still needs an
    // accessible attachment and a successful file read for each upload.
    let forwarding = task.is_some_and(|t| t.rules.publish_mode == "forward");
    let source_restricted = forwarding
        && task_chat::Access::from_peer(&peer)
            .map_err(|e| Error::Message(e.into()))?
            .protected;
    let peer_ref = peer
        .to_ref()
        .await
        .map_err(|e| Error::Message(format!("读取群组失败: {e}")))?
        .ok_or_else(|| Error::Message("群组引用不可用".into()))?;
    if task.is_some_and(|task| needs_monitor_seed(task, after_message_id)) {
        // Only the newest message ID matters, even in a text-only group.
        let newest = client
            .iter_messages(peer_ref)
            .limit(1)
            .next()
            .await
            .map_err(|e| Error::Message(format!("读取最新消息失败: {e}")))?;
        if let Some(message) = &newest {
            ensure_message_peer(peer_id, message.peer_id())?;
        }
        return Ok(ScanPage::empty(seed_cursor(
            newest.map(|message| message.id()),
        )));
    }
    let backfill_limit = if task.is_some() && after_message_id.is_none() {
        crate::config::APPCOFIG.workers.tg_max_backfill_items
    } else {
        None
    };
    let mut window = ScanWindow::new(
        task,
        after_message_id,
        previous,
        arg.limit.unwrap_or(50),
        backfill_limit,
    )?;
    let mut iter = client.iter_messages(peer_ref);
    if let Some(after_message_id) = after_message_id {
        iter = iter.offset_id(after_message_id).reverse(true);
    } else if let Some(previous) = previous {
        iter = iter.offset_id(previous.before);
    }
    let mut iter = if window.unlimited {
        iter
    } else {
        iter.limit(MAX_SCAN_MESSAGES + SCAN_ALBUM_LOOKAHEAD)
    };
    let mut exhausted = false;
    while window.wants_more() {
        if let Some(task) = task {
            if window.scanned % 32 == 0 && !is_running(task.task_id).await {
                // A paused scan keeps the last completed page, never a partial album.
                return Ok(ScanPage::empty(None));
            }
        }
        let Some(message) = iter
            .next()
            .await
            .map_err(|e| Error::Message(format!("读取消息失败: {e}")))?
        else {
            exhausted = true;
            break;
        };
        ensure_message_peer(peer_id, message.peer_id())?;
        let message_group_id = message.grouped_id();
        let item = (|| {
            let (file_name, media_type, size, source_media) =
                match message.media().as_ref().and_then(media_info) {
                    Some((name, kind, size, identity)) => (name, kind, size, Some(identity)),
                    None if task.is_some_and(|task| task.rules.publish_mode == "forward")
                        && !message.text().is_empty() =>
                    {
                        ("message.txt".into(), "message".into(), None, None)
                    }
                    None => return None,
                };
            Some(TgMediaItem {
                direct_forward_restricted: source_restricted
                    || (forwarding && task_chat::message_protected(&message.raw)),
                message_id: message.id(),
                source_media,
                file_name,
                media_type,
                size,
                grouped_id: message_group_id,
                reply_to_message_id: message.reply_to_message_id(),
                caption: message.text().to_string(),
                date: message.date().to_string(),
                downloaded: false,
            })
        })();
        if !window.push(
            message.id(),
            message.date().as_second(),
            message_group_id,
            item,
        )? {
            break;
        }
    }
    window.finish(ascending, exhausted)
}

pub async fn download(VJson(arg): VJson<TgMediaDownload>) -> impl IntoResponse {
    ApiResponse::from_result(
        download_impl(arg, None, CancellationToken::new())
            .await
            .and_then(|item| item.ok_or_else(|| Error::Message("下载已暂停".into()))),
    )
}

async fn write_media_chunks(
    mut file: impl tokio::io::AsyncWrite + Unpin,
    chunks: impl futures::Stream<Item = std::result::Result<Vec<u8>, InvocationError>>,
) -> std::result::Result<(), InvocationError> {
    use futures::TryStreamExt;
    use tokio::io::AsyncWriteExt;
    tokio::pin!(chunks);
    while let Some(chunk) = chunks.try_next().await? {
        file.write_all(&chunk).await?;
        // Tokio files can acknowledge a write before the blocking operation
        // finishes. Observe errors here, before fetching another chunk.
        file.flush().await?;
    }
    Ok(())
}

async fn download_to_temp(
    client: &grammers_client::Client,
    media: &Media,
    tmp: &std::path::Path,
    progress: Option<transfer::ProgressHandle>,
    cancel: &CancellationToken,
) -> std::result::Result<(), InvocationError> {
    use futures::TryStreamExt;
    // grammers 0.12's concurrent downloader queues completed chunks without
    // a bound. A slow disk should slow the producer instead of filling RAM.
    let download = client.iter_download(media).chunk_size(512 * 1024);
    let chunks = futures::stream::try_unfold(download, |mut download| async move {
        Ok(download.next().await?.map(|chunk| (chunk, download)))
    });
    let mut file = tokio::fs::File::create(tmp).await?;
    let chunks = chunks.inspect_ok(|chunk| {
        if let Some(handle) = &progress {
            handle.add(chunk.len() as u64);
        }
    });
    // Cancel only the next Telegram read. Never abandon a filesystem operation.
    write_media_chunks(&mut file, chunks.take_until(cancel.cancelled())).await?;
    file.sync_all().await?;
    Ok(())
}

fn transient_transfer_error(error: &InvocationError) -> bool {
    use std::io::ErrorKind;
    match error {
        InvocationError::Rpc(error) => (500..600).contains(&error.code),
        InvocationError::Io(error) => {
            // grammers wraps small-file download failures inside io::Error::other.
            matches!(
                error.kind(),
                ErrorKind::TimedOut
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::Interrupted
                    | ErrorKind::UnexpectedEof
            ) || error
                .get_ref()
                .and_then(|cause| cause.downcast_ref::<InvocationError>())
                .is_some_and(transient_transfer_error)
        }
        _ => false,
    }
}

/// Only the idempotent transfer to a temporary file may be retried. A false
/// result means a pause was requested, so the cursor must not move forward.
async fn transfer_media<F, Fut>(
    task: Option<&TgDownloadTask>,
    tmp: &std::path::Path,
    mut attempt: F,
) -> Result<bool>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<(), InvocationError>>,
{
    let limit = task.map_or(0, |task| task.rules.retry_limit.min(20));
    let mut retries = 0;
    loop {
        if let Some(task) = task {
            if !is_running(task.task_id).await {
                return Ok(false);
            }
        }
        let error = match attempt().await {
            Ok(()) => return Ok(true),
            Err(error) => error,
        };
        if let Err(cleanup) = tokio::fs::remove_file(tmp).await {
            if cleanup.kind() != std::io::ErrorKind::NotFound {
                return Err(Error::Message(format!("清理未完成下载文件失败: {cleanup}")));
            }
        }
        if retries >= limit || !transient_transfer_error(&error) {
            return Err(Error::Message(format!(
                "下载媒体失败（已重试 {retries} 次）: {error}"
            )));
        }
        if let Some(task) = task {
            for _ in 0..(1 << retries.min(3)) {
                if !is_running(task.task_id).await {
                    return Ok(false);
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
        retries += 1;
    }
}

// A re-fetch by message ID returns the latest edit. Check it before consulting
// the cache or writing any bytes for the frozen record. Legacy snapshots have
// no stable media ID, so keep checking their known metadata.
fn check_download_source(
    record: &TgDownloadRecord,
    message_id: i32,
    grouped_id: Option<i64>,
    identity: TgMediaIdentity,
    kind: &str,
    size: Option<u64>,
) -> Result<()> {
    if record.message_id != message_id
        || record.grouped_id != grouped_id
        || record
            .source_media
            .is_some_and(|expected| expected != identity)
        || record.media_type != kind
        || (record.size.is_some() && record.size != size)
    {
        return Err(Error::Message(format!(
            "消息 {} 的附件与扫描记录不符，已停止下载并保留原进度，请核对来源消息",
            record.message_id
        )));
    }
    Ok(())
}

async fn commit_download(
    tmp: &std::path::Path,
    path: &std::path::Path,
    size: Option<u64>,
    result: Result<bool>,
    cancel: &CancellationToken,
) -> Result<bool> {
    if cancel.is_cancelled() || !result? {
        transfer::discard_download(tmp).await?;
        return Ok(false);
    }
    if !file_complete(tmp, size) {
        let _ = tokio::fs::remove_file(tmp).await;
        return Err(Error::Message(
            "下载文件缺失或长度与 Telegram 不符，已保留旧文件".into(),
        ));
    }
    tokio::fs::rename(tmp, path)
        .await
        .map_err(|error| Error::Message(format!("保存媒体失败: {error}")))?;
    transfer::finish_download(tmp).await;
    Ok(true)
}

async fn download_impl(
    arg: TgMediaDownload,
    scheduled: Option<(&TgDownloadTask, &TgDownloadRecord)>,
    cancel: CancellationToken,
) -> Result<Option<TgMediaItem>> {
    arg.validate()
        .map_err(|e| Error::bad_request(format!("参数校验失败: {e}")))?;
    normalized_order(arg.order.as_deref(), arg.reverse)?;
    let Some(source) = cancel
        .run_until_cancelled(async {
            let cfg = TgAccountModel::get_login_config(arg.account_id).await?;
            let entry =
                login_pool::get_or_create(arg.account_id, cfg.api_id, &cfg.session_path).await?;
            let (client, session) = {
                let sess = entry.lock().await;
                if !sess
                    .client
                    .is_authorized()
                    .await
                    .map_err(|e| Error::Message(format!("检查登录状态失败: {e}")))?
                {
                    return Err(Error::bad_request("该账号尚未登录"));
                }
                (sess.client.clone(), sess.session.clone())
            };
            let peer_id = peer_ref(arg.peer_id, &arg.chat_type)?;
            let requested_peer = peer_id;
            let peer = task_chat::resolve(&client, &session, peer_id)
                .await
                .map_err(|e| Error::Message(format!("解析群组失败: {e}")))?;
            let peer_ref = peer
                .to_ref()
                .await
                .map_err(|e| Error::Message(format!("读取群组失败: {e}")))?
                .ok_or_else(|| Error::Message("群组引用不可用".into()))?;
            let message = client
                .get_messages_by_id(peer_ref, &[arg.message_id])
                .await
                .map_err(|e| Error::Message(format!("读取指定消息失败: {e}")))?
                .into_iter()
                .next()
                .flatten()
                .ok_or_else(|| Error::not_found("未找到指定消息或消息已不可用"))?;
            ensure_message_peer(requested_peer, message.peer_id())?;
            Ok::<_, Error>((client, message))
        })
        .await
    else {
        return Ok(None);
    };
    let (client, message) = source?;
    let media = message
        .media()
        .ok_or_else(|| Error::bad_request("媒体已不可用"))?;
    let Some((default_name, media_type, size, identity)) = media_info(&media) else {
        return Err(Error::bad_request("该消息不包含可下载媒体"));
    };
    if let Some((_, record)) = scheduled {
        check_download_source(
            record,
            message.id(),
            message.grouped_id(),
            identity,
            &media_type,
            size,
        )?;
    }
    let task = scheduled.map(|(task, _)| task);
    let name = scheduled
        .map(|(_, record)| record.original_file_name.as_str())
        .or(arg.file_name.as_deref())
        .unwrap_or(&default_name);
    let owner = task
        .filter(|task| cleanup_enabled(&task.rules))
        .map(|task| task.task_id);
    let base = source_directory(arg.account_id, arg.peer_id, owner);
    let dir = media_directory(&base, Some(identity));
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| Error::Message(format!("创建下载目录失败: {e}")))?;
    let path = dir.join(source_file_name(arg.message_id, name));
    let sequential = crate::config::APPCOFIG.workers.tg_sequential_downloads;
    let tmp = download_temporary_path(&path, arg.message_id, sequential);
    let download_lock = media_download_lock(&tmp).await;
    let Some(_download_guard) = cancel.run_until_cancelled(download_lock.lock()).await else {
        return Ok(None);
    };
    if !file_complete(&path, size) {
        let scope = transfer::current_scope(TransferDirection::Download, size);
        let Some(permit) = cancel
            .run_until_cancelled(transfer::acquire(arg.account_id))
            .await
        else {
            return Ok(None);
        };
        let _permit = permit?;
        if let Some(task) = task {
            if !is_running(task.task_id).await {
                return Ok(None);
            }
        }
        if let Some(scope) = &scope {
            scope.start();
        }
        let progress = scope.as_ref().map(TransferScope::handle);
        let result = if sequential {
            transfer_media(task, &tmp, || {
                if let Some(handle) = &progress {
                    handle.reset();
                }
                download_to_temp(&client, &media, &tmp, progress.clone(), &cancel)
            })
            .await
        } else {
            let retries = task.map_or(0, |task| task.rules.retry_limit);
            transfer::download_media(&client, &media, &tmp, progress, retries, &cancel)
                .await
                .map(|()| true)
        };
        // Serialize the final rename with change_pause. We still own the media
        // lock, so a different task cannot reuse these bytes during cleanup.
        let _commit = match task {
            Some(task) => Some(lock_task(task.task_id).await?),
            None => None,
        };
        if !commit_download(&tmp, &path, size, result, &cancel).await? {
            return Ok(None);
        }
    }
    if let Some((task, record)) = scheduled {
        if media_type == "video"
            && record.source_media.is_some()
            && task.rules.publish_mode != "none"
            && task.rules.video_send_mode == "video"
            && is_running(task.task_id).await
        {
            video_cover::cache(
                &client,
                &media,
                &path,
                task.task_id,
                arg.message_id,
                arg.account_id,
            )
            .await;
        }
    }
    Ok(Some(TgMediaItem {
        direct_forward_restricted: false,
        message_id: message.id(),
        source_media: Some(identity),
        file_name: path.to_string_lossy().into(),
        media_type,
        size,
        grouped_id: message.grouped_id(),
        reply_to_message_id: message.reply_to_message_id(),
        caption: message.text().to_string(),
        date: message.date().to_string(),
        downloaded: true,
    }))
}

pub async fn create_task(VJson(arg): VJson<TgDownloadTaskCreate>) -> impl IntoResponse {
    ApiResponse::from_result(create_task_impl(arg).await)
}

async fn create_task_impl(arg: TgDownloadTaskCreate) -> Result<TgDownloadTask> {
    arg.validate()
        .map_err(|e| Error::bad_request(format!("参数校验失败: {e}")))?;
    let template = match arg.template_id {
        Some(id) => Some(
            TgDownloadTemplateModel::get(id)
                .await?
                .ok_or_else(|| Error::not_found("任务模板不存在"))?,
        ),
        None => None,
    };
    if let Some(template) = &template {
        template
            .rules
            .validate_rules()
            .map_err(Error::bad_request)?;
    }
    TgAccountModel::get_login_config(arg.account_id).await?;
    let media_types = template
        .as_ref()
        .map(|item| item.media_types.clone())
        .unwrap_or_default();
    let caption_keywords = template
        .as_ref()
        .map(|item| item.caption_keywords.clone())
        .unwrap_or_default();
    let mut rules = template
        .as_ref()
        .map(|item| item.rules.clone())
        .unwrap_or_default();
    if let Some(library_id) = template
        .as_ref()
        .and_then(|item| item.rules.keyword_library_id)
    {
        let library_keywords = TgKeywordLibraryModel::get_keywords(library_id).await?;
        for keyword in library_keywords {
            if !rules.exclude_keywords.iter().any(|item| item == &keyword) {
                rules.exclude_keywords.push(keyword);
            }
        }
    }
    let initial_limit = arg
        .limit
        .or_else(|| template.as_ref().map(|item| item.initial_limit))
        .unwrap_or(50);
    let order = task_order(
        arg.order.as_deref(),
        arg.reverse,
        template.as_ref().map(|item| item.order.as_str()),
    )?;
    peer_ref(arg.peer_id, &arg.chat_type)?;
    let upload_mode = template
        .as_ref()
        .map(|item| item.rules.upload_mode.as_str())
        .or(arg.upload_mode.as_deref())
        .unwrap_or("account");
    if !matches!(upload_mode, "account" | "bot") {
        return Err(Error::bad_request(
            "上传方式无效，请选择已登录账号或 Bot API",
        ));
    }
    if rules.publish_mode == "forward" && upload_mode != "account" {
        return Err(Error::bad_request(
            "原样转发必须使用已登录 TG 账号，Bot API 不支持保留原消息转发",
        ));
    }
    if rules.publish_mode != "none" {
        if arg
            .target_chat_id
            .as_deref()
            .unwrap_or("")
            .trim()
            .is_empty()
            || arg
                .target_chat_type
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
        {
            return Err(Error::bad_request("启用发布时必须选择发布目标群组或频道"));
        }
        let target_chat_type = arg.target_chat_type.as_deref().unwrap_or_default();
        peer_ref(
            arg.target_chat_id
                .as_deref()
                .unwrap_or_default()
                .parse::<i64>()
                .map_err(|_| Error::bad_request("发布目标群组编号无效"))?,
            target_chat_type,
        )?;
        if upload_mode == "bot" && arg.bot_id.is_none() {
            return Err(Error::bad_request("Bot API 上传模式下必须选择上传机器人"));
        }
    }
    if rules.preview_enabled && upload_mode == "bot" && arg.bot_id.is_none() {
        return Err(Error::bad_request("预览使用 Bot API 时必须选择上传机器人"));
    }
    if upload_mode == "bot" && (rules.publish_mode != "none" || rules.preview_enabled) {
        TgAccountModel::get_bot_token(
            arg.bot_id
                .ok_or_else(|| Error::bad_request("请选择机器人"))?,
        )
        .await?;
    }
    if rules.preview_enabled {
        if let Some(preview_account_id) = rules.preview_account_id {
            if upload_mode == "account" {
                TgAccountModel::ensure_logged_in_personal(preview_account_id).await?;
            }
        }
        let preview_id = rules
            .preview_target_chat_id
            .as_deref()
            .unwrap_or_default()
            .trim();
        let preview_type = rules
            .preview_target_chat_type
            .as_deref()
            .unwrap_or_default();
        if preview_id.is_empty() || !matches!(preview_type, "group" | "supergroup" | "channel") {
            return Err(Error::bad_request(
                "启用预览发布时必须选择有效的预览目标群组或频道",
            ));
        }
        peer_ref(
            preview_id
                .parse::<i64>()
                .map_err(|_| Error::bad_request("预览目标群组编号无效"))?,
            preview_type,
        )?;
    }
    if upload_mode == "account" && arg.bot_id.is_some() {
        tracing::debug!("忽略账号上传任务传入的 bot_id");
    }
    let upload_account_id =
        if (rules.publish_mode != "none" || rules.preview_enabled) && upload_mode == "account" {
            Some(arg.upload_account_id.unwrap_or(arg.account_id))
        } else {
            None
        };
    if let Some(upload_account_id) = upload_account_id {
        TgAccountModel::ensure_logged_in_personal(upload_account_id).await?;
    }
    rules.upload_mode = upload_mode.to_string();
    let task = TgDownloadTask {
        task_id: crate::db::GID().await,
        account_id: arg.account_id,
        upload_account_id,
        peer_id: arg.peer_id,
        chat_type: arg.chat_type,
        limit: initial_limit,
        order,
        monitor: template
            .as_ref()
            .map(|item| item.rules.download_mode != "history")
            .unwrap_or_else(|| arg.monitor),
        template_id: template.as_ref().map(|item| item.id),
        template_name: template.as_ref().map(|item| item.name.clone()),
        rules,
        bot_id: if upload_mode == "bot" {
            arg.bot_id
        } else {
            None
        },
        target_chat_id: arg.target_chat_id,
        target_chat_type: arg.target_chat_type,
        upload_mode: upload_mode.to_string(),
        media_types,
        caption_keywords,
        target_count: 0,
        downloaded_count: 0,
        deduplicated_count: 0,
        status: "pending".into(),
        error: None,
        current_message_id: None,
        current_file_name: None,
        transfer_progress: None,
        record_version: None,
        created_at: chrono::Local::now().to_rfc3339(),
    };
    check_monitor_destinations(&task)?;
    let task_id = task.task_id;
    TgDownloadPersistence::save_state(&DownloadSnapshot {
        task: task.clone(),
        records: Arc::default(),
        last_scanned_message_id: None,
        pending_scan_through: None,
        history_scan: None,
        pause_requested: false,
    })
    .await?;
    DOWNLOAD_TASKS.lock().await.insert(
        task_id,
        DownloadTaskState {
            resources: Arc::default(),
            write_lock: Arc::default(),
            download_cancel: Default::default(),
            task: task.clone(),
            created_instant: chrono::DateTime::parse_from_rfc3339(&task.created_at).ok(),
            record_version: Default::default(),
            active_downloads: Default::default(),
            record_positions: HashMap::new(),
            records: Arc::default(),
            next_record_id: 1,
            running: false,
            pause_requested: false,
            last_scanned_message_id: None,
            pending_scan_through: None,
            history_scan: None,
        },
    );
    ensure_task_worker();
    schedule_task(task_id);
    Ok(task)
}

pub async fn delete_task(VQuery(arg): VQuery<TgDownloadTaskId>) -> impl IntoResponse {
    ApiResponse::from_result(delete_task_impl(arg.task_id).await)
}

async fn delete_task_impl(task_id: i64) -> Result<()> {
    let _guard = lock_task(task_id).await?;
    {
        let tasks = DOWNLOAD_TASKS.lock().await;
        let state = tasks
            .get(&task_id)
            .ok_or_else(|| Error::not_found("下载任务不存在"))?;
        if state.running {
            return Err(Error::bad_request(
                "任务正在运行，请先暂停并等待任务停止后再删除",
            ));
        }
    }
    // Admission takes this same lock, so the worker cannot start while the
    // delete is pending. A failed delete leaves the in-memory task intact.
    TgDownloadPersistence::delete_state(task_id).await?;
    DOWNLOAD_TASKS.lock().await.remove(&task_id);
    Ok(())
}

fn pause_transition(state: &DownloadTaskState, pause: bool) -> Result<DownloadSnapshot> {
    let status = state.task.status.as_str();
    if pause
        && !matches!(
            status,
            "pending" | "running" | "monitoring" | "pausing" | "paused"
        )
    {
        return Err(Error::bad_request("任务当前不能暂停"));
    }
    if !pause && (state.running || !matches!(status, "paused" | "error")) {
        return Err(Error::bad_request("任务当前不能继续"));
    }
    if !pause {
        check_monitor_destinations(&state.task)?;
        validate_history_scan(
            state.history_scan,
            state.last_scanned_message_id,
            state.pending_scan_through,
            &state.records,
        )?;
    }
    let mut snapshot = state.snapshot();
    snapshot.task.status = match (pause, state.running) {
        (true, true) => "pausing",
        (true, false) => "paused",
        (false, _) => "pending",
    }
    .into();
    snapshot.pause_requested = pause;
    snapshot.task.error = None;
    Ok(snapshot)
}

async fn change_pause(task_id: i64, pause: bool) -> Result<TgDownloadTask> {
    let _guard = lock_task(task_id).await?;
    let snapshot = {
        let tasks = DOWNLOAD_TASKS.lock().await;
        let state = tasks
            .get(&task_id)
            .ok_or_else(|| Error::not_found("下载任务不存在"))?;
        pause_transition(state, pause)?
    };
    // A failed resume must never expose pending to the periodic worker. Only
    // merge the control fields, since an in-flight download may have finished.
    TgDownloadPersistence::save_state(&snapshot).await?;
    let mut tasks = DOWNLOAD_TASKS.lock().await;
    let state = tasks
        .get_mut(&task_id)
        .ok_or_else(|| Error::not_found("下载任务不存在"))?;
    state.pause_requested = pause;
    if pause {
        state.download_cancel.cancel();
    } else {
        state.download_cancel = CancellationToken::new();
    }
    state.task.status = snapshot.task.status;
    state.task.error = None;
    Ok(state.task.clone())
}

pub async fn pause_task(VJson(arg): VJson<TgDownloadTaskId>) -> impl IntoResponse {
    ApiResponse::from_result(change_pause(arg.task_id, true).await)
}

pub async fn resume_task(VJson(arg): VJson<TgDownloadTaskId>) -> impl IntoResponse {
    let result = change_pause(arg.task_id, false).await;
    if result.is_ok() {
        schedule_task(arg.task_id);
    }
    ApiResponse::from_result(result)
}

pub async fn task_detail(VQuery(arg): VQuery<TgDownloadTaskId>) -> impl IntoResponse {
    let result = DOWNLOAD_TASKS
        .lock()
        .await
        .get(&arg.task_id)
        .map(|state| TgDownloadTaskDetail {
            task: TgDownloadTask {
                transfer_progress: transfer::progress(arg.task_id),
                ..state.task_view()
            },
            records: state.records.clone(),
        })
        .ok_or_else(|| Error::not_found("下载任务不存在"));
    // Encode after dropping the registry guard, away from the single HTTP worker.
    tokio::task::spawn_blocking(move || ApiResponse::from_result(result))
        .await
        .unwrap_or_else(|_| ApiResponse::internal_server_error("下载任务详情编码中断"))
}

fn ensure_task_worker() {
    if TASK_WORKER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        interval.tick().await; // Creation and restore already schedule the initial run.
        loop {
            interval.tick().await;
            let task_ids = DOWNLOAD_TASKS
                .lock()
                .await
                .values()
                .filter(|state| should_schedule_task(&state.task.status, state.task.monitor))
                .map(|state| state.task.task_id)
                .collect::<Vec<_>>();
            for task_id in task_ids {
                schedule_task(task_id);
            }
        }
    });
}

fn transfer_pending(record: &TgDownloadRecord) -> bool {
    matches!(record.status.as_str(), "pending" | "downloading" | "failed")
}

// 同一会话内转发时，下一次增量扫描会再次读到本任务发出的消息。
// 回执只在目标会话内有效。用本批 ID 做索引，额外内存不随监听历史增长。
fn skip_own_forwards(state: &DownloadTaskState, items: &mut Vec<TgMediaItem>) {
    let task = &state.task;
    if items.is_empty()
        || !task.monitor
        || task.rules.publish_mode != "forward"
        || task
            .target_chat_id
            .as_deref()
            .and_then(|id| id.parse().ok())
            != Some(task.peer_id)
    {
        return;
    }
    let mut pending: HashSet<_> = items.iter().map(|item| item.message_id).collect();
    for record in state.records.iter() {
        for id in &record.published_message_ids {
            pending.remove(id);
        }
    }
    items.retain(|item| pending.contains(&item.message_id));
}

// Freeze the whole selection before starting transfers. A fresh newest-first
// query on resume could displace an unfinished item or split its album.
fn stage_downloads(
    state: &mut DownloadTaskState,
    items: Vec<TgMediaItem>,
    scanned_through: Option<i32>,
    via_upload: bool,
) -> Result<Vec<usize>> {
    stage_page(state, items, scanned_through, via_upload, None)
}

fn stage_page(
    state: &mut DownloadTaskState,
    mut items: Vec<TgMediaItem>,
    scanned_through: Option<i32>,
    via_upload: bool,
    before: Option<i32>,
) -> Result<Vec<usize>> {
    let old = state.history_scan;
    let start = state
        .records
        .len()
        .checked_sub(old.map_or(0, |h| h.selected))
        .ok_or_else(|| Error::Message("历史分页记录不完整，已停止扫描".into()))?;
    if let Some(offset) = before {
        if offset <= 0
            || scanned_through.is_none_or(|id| id < offset)
            || old.is_some_and(|h| offset >= h.before)
        {
            return Err(Error::Message("历史分页未取得进展，已保留原游标".into()));
        }
    }
    if state.pending_scan_through.is_some() && !items.is_empty() {
        return Err(Error::Message("上一批下载尚未完成，已保留原进度".into()));
    }
    check_monitor_destinations(&state.task)?;
    skip_own_forwards(state, &mut items);
    if !items.is_empty() {
        let through =
            scanned_through.ok_or_else(|| Error::Message("扫描结果缺少消息游标".into()))?;
        state.pending_scan_through = Some(through);
        let created_at = chrono::Local::now().to_rfc3339();
        let records = state.record_version.edit(&mut state.records);
        records.reserve(items.len());
        for item in items {
            if state.record_positions.contains_key(&item.message_id) {
                continue;
            }
            let record_id = state.next_record_id;
            state.next_record_id += 1;
            state.task.target_count += 1;
            state
                .record_positions
                .insert(item.message_id, records.len());
            records.push(TgDownloadRecord {
                record_id,
                forward_via_upload: (via_upload || item.direct_forward_restricted)
                    && item.media_type != "message",
                message_id: item.message_id,
                source_media: item.source_media,
                file_name: item.file_name.clone(),
                original_file_name: item.file_name,
                local_path: None,
                processed_path: None,
                checksum: None,
                checksum_algorithm: None,
                published_message_ids: Vec::new(),
                publish_root_message_id: None,
                cover_published: false,
                without_cover: false,
                cover_image_confirmed: false,
                cover_frames_sent: 0,
                publish_in_progress: false,
                preview_published: false,
                preview_root_message_id: None,
                preview_frames_sent: 0,
                media_type: item.media_type,
                caption: item.caption,
                size: item.size,
                grouped_id: item.grouped_id,
                reply_to_message_id: item.reply_to_message_id,
                date: item.date,
                status: "pending".into(),
                error: None,
                deduplicated: false,
                created_at: created_at.clone(),
            });
        }
    }
    if let Some(before) = before {
        state.history_scan = Some(HistoryScan {
            before,
            newest: scanned_through.expect("validated scan page"),
            selected: state.records.len() - start,
        });
        state.pending_scan_through = None;
        return Ok(Vec::new());
    }
    if let Some(page) = state.history_scan.take() {
        // Keep pages newest-first until the last page. Reverse once, across
        // the entire initial selection, before handing it to the downloader.
        if state.task.order == "asc" {
            let records = state.record_version.edit(&mut state.records);
            records[start..].reverse();
            for (position, record) in records.iter().enumerate().skip(start) {
                state.record_positions.insert(record.message_id, position);
            }
        }
        if state.records.len() > start {
            state.pending_scan_through = Some(page.newest);
        }
    }
    // Legacy snapshots may contain failed transfers outside the latest scan.
    let mut positions = state
        .records
        .iter()
        .enumerate()
        .filter(|(_, record)| transfer_pending(record))
        .map(|(position, _)| position)
        .collect::<Vec<_>>();
    if state.task.rules.publish_mode == "forward" && !positions.is_empty() {
        let records = state.record_version.edit(&mut state.records);
        positions.retain(|&position| {
            let record = &mut records[position];
            if record.forward_via_upload {
                return true;
            }
            // Preserve the legacy direct-forward staging marker. The dashboard
            // uses the per-record route and confirmed receipts, never this marker.
            record.status = "downloaded".into();
            record.error = None;
            state.task.downloaded_count += 1;
            false
        });
    }
    Ok(positions)
}

fn finish_current_download(state: &mut DownloadTaskState, position: usize) {
    state.active_downloads.remove(&position);
    let active = state
        .active_downloads
        .last()
        .and_then(|&pos| state.records.get(pos));
    state.task.current_message_id = active.map(|record| record.message_id);
    state.task.current_file_name = active.map(|record| record.original_file_name.clone());
}

/// Keep in-flight operations alive after the first failure. Their completed
/// files and checkpoints must be recorded before the task can pause or retry.
async fn run_bounded_operations<T, Check, CheckFuture, Run, RunFuture>(
    items: Vec<T>,
    concurrency: usize,
    mut accepts_work: Check,
    mut run: Run,
) -> Result<()>
where
    Check: FnMut() -> CheckFuture,
    CheckFuture: Future<Output = Result<bool>>,
    Run: FnMut(T) -> RunFuture,
    RunFuture: Future<Output = Result<()>>,
{
    let mut items = items.into_iter();
    let mut active = FuturesUnordered::new();
    let mut exhausted = false;
    let mut first_error = None;
    loop {
        while !exhausted && first_error.is_none() && active.len() < concurrency.max(1) {
            match accepts_work().await {
                Ok(true) => {}
                Ok(false) => {
                    exhausted = true;
                    break;
                }
                Err(error) => {
                    first_error = Some(error);
                    break;
                }
            }
            let Some(item) = items.next() else {
                exhausted = true;
                break;
            };
            active.push(run(item));
        }
        let Some(result) = active.next().await else {
            break;
        };
        if let Err(error) = result {
            if first_error.is_none() {
                first_error = Some(error);
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

async fn download_positions(task: &TgDownloadTask, positions: Vec<usize>) -> Result<()> {
    let task_id = task.task_id;
    let owner = cleanup_enabled(&task.rules).then_some(task_id);
    let base = source_directory(task.account_id, task.peer_id, owner);
    let concurrency = if crate::config::APPCOFIG.workers.tg_sequential_downloads {
        1
    } else {
        transfer::download_concurrency()
    };
    run_bounded_operations(
        positions,
        concurrency,
        || async { Ok(is_running(task_id).await) },
        |position| download_task_item(task, &base, position),
    )
    .await
}

async fn download_task_item(
    task: &TgDownloadTask,
    base: &std::path::Path,
    position: usize,
) -> Result<()> {
    let task_id = task.task_id;
    let (expected, cancel) = {
        let mut tasks = DOWNLOAD_TASKS.lock().await;
        let state = tasks
            .get_mut(&task_id)
            .ok_or_else(|| Error::not_found("下载任务不存在"))?;
        if state.pause_requested {
            return Ok(());
        }
        let record = &mut state.record_version.edit(&mut state.records)[position];
        state.active_downloads.insert(position);
        record.status = "downloading".into();
        record.error = None;
        state.task.current_message_id = Some(record.message_id);
        state.task.current_file_name = Some(record.original_file_name.clone());
        (record.clone(), state.download_cancel.clone())
    };
    let output_path = record_path(base, &expected);
    let cached = if expected.forward_via_upload {
        None
    } else {
        tokio::fs::symlink_metadata(&output_path)
            .await
            .ok()
            .filter(|meta| complete_metadata(meta, expected.size))
    };
    if let Some(cached) = cached {
        {
            let mut tasks = DOWNLOAD_TASKS.lock().await;
            if let Some(state) = tasks.get_mut(&task_id) {
                if let Some(record) = state
                    .record_version
                    .edit(&mut state.records)
                    .get_mut(position)
                {
                    record.status = "skipped".into();
                    record.deduplicated = true;
                    record.size = Some(cached.len());
                    record.local_path = Some(output_path.to_string_lossy().into_owned());
                }
                state.task.deduplicated_count += 1;
                finish_current_download(state, position);
            }
        }
        persist_task(task_id).await?;
        return Ok(());
    }
    let download_result = download_impl(
        TgMediaDownload {
            account_id: task.account_id,
            peer_id: task.peer_id,
            chat_type: task.chat_type.clone(),
            message_id: expected.message_id,
            // Use the frozen record name, independent of the API's optional rename.
            file_name: None,
            order: Some(task.order.clone()),
            reverse: None,
        },
        Some((task, &expected)),
        cancel,
    )
    .await;
    let actual_size = match &download_result {
        Ok(Some(result)) => tokio::fs::metadata(&result.file_name)
            .await
            .ok()
            .map(|m| m.len())
            .or(result.size),
        _ => None,
    };
    {
        let mut tasks = DOWNLOAD_TASKS.lock().await;
        if let Some(state) = tasks.get_mut(&task_id) {
            if let Some(record) = state
                .record_version
                .edit(&mut state.records)
                .get_mut(position)
            {
                match &download_result {
                    Ok(Some(result)) => {
                        record.status = "downloaded".into();
                        record.source_media = result.source_media;
                        record.local_path = Some(result.file_name.clone());
                        record.file_name = PathBuf::from(&result.file_name)
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| result.file_name.clone());
                        record.size = actual_size;
                    }
                    Ok(None) => record.status = "pending".into(),
                    Err(error) => {
                        record.status = "failed".into();
                        record.error = Some(error.to_string());
                    }
                }
            }
            finish_current_download(state, position);
            if matches!(download_result, Ok(Some(_))) {
                state.task.downloaded_count += 1;
            }
        }
    }
    persist_task(task_id).await?;
    download_result?;
    Ok(())
}

async fn run_task_once(task_id: i64, reservation: Reservation) {
    let (
        task,
        pending_scan_through,
        history_scan,
        after_message_id,
        seed_monitor_cursor,
        was_monitoring,
    ) = {
        let Ok(_guard) = lock_task(task_id).await else {
            return;
        };
        let mut tasks = DOWNLOAD_TASKS.lock().await;
        // From here the registry lock and running flag protect the start. A resume
        // after completion must be able to schedule even before this future drops.
        drop(reservation);
        let Some(state) = tasks.get_mut(&task_id) else {
            return;
        };
        if !can_start(state) {
            return;
        }
        let seed_monitor_cursor = state.pending_scan_through.is_none()
            && needs_monitor_seed(&state.task, state.last_scanned_message_id);
        let monitoring_cycle = state.task.monitor && state.last_scanned_message_id.is_some();
        let was_monitoring = monitoring_cycle && state.task.status == "monitoring";
        let after_message_id = if monitoring_cycle {
            state.last_scanned_message_id
        } else {
            None
        };
        state.running = true;
        state.task.status = "running".into();
        state.task.error = None;
        (
            state.task.clone(),
            state.pending_scan_through,
            state.history_scan,
            after_message_id,
            seed_monitor_cursor,
            was_monitoring,
        )
    };

    let mut idle = false;
    let result = async {
        let ScanPage {
            items,
            through: scanned_through_message_id,
            before,
        } = if let Some(through) = pending_scan_through {
            ScanPage::empty(Some(through))
        } else {
            let scan = TgMediaScan {
                account_id: task.account_id,
                peer_id: task.peer_id,
                chat_type: task.chat_type.clone(),
                limit: Some(if after_message_id.is_some() {
                    monitor_batch_size(crate::config::APPCOFIG.workers.tg_monitor_batch_size)
                } else {
                    task.limit
                }),
                order: Some(task.order.clone()),
                reverse: None,
            };
            scan_batch(scan, after_message_id, Some(&task), history_scan).await?
        };
        if seed_monitor_cursor {
            return Ok(scanned_through_message_id);
        }
        if was_monitoring && items.is_empty() && scanned_through_message_id.is_none() {
            // A pause can arrive during network I/O. Serialize the decision with
            // control changes just like a normal completion, without a snapshot.
            let _guard = lock_task(task_id).await?;
            let mut tasks = DOWNLOAD_TASKS.lock().await;
            if let Some(state) = tasks.get_mut(&task_id) {
                if finish_idle_monitor(state) {
                    idle = true;
                    return Ok(None);
                }
            }
        }
        // Resolve permissions outside all registry and persistence locks. A
        // resumed batch keeps its recorded transport, even after a settings change.
        let via_upload = forward::plan(&task, &items).await?;
        let positions = {
            let _guard = lock_task(task_id).await?;
            let (positions, checkpoint) = {
                let mut tasks = DOWNLOAD_TASKS.lock().await;
                let state = tasks
                    .get_mut(&task_id)
                    .ok_or_else(|| Error::not_found("下载任务不存在"))?;
                if state.pause_requested {
                    return Ok(None);
                }
                let new_selection = !items.is_empty() || state.history_scan.is_some();
                if before.is_some() {
                    stage_page(state, items, scanned_through_message_id, via_upload, before)?;
                    // finish_cycle durably checkpoints this selection as pending and
                    // releases the scheduler slot until the next worker tick.
                    return Ok(None);
                }
                let positions =
                    stage_downloads(state, items, scanned_through_message_id, via_upload)?;
                let checkpoint = (new_selection || !positions.is_empty()).then(|| state.snapshot());
                (positions, checkpoint)
            };
            if let Some(checkpoint) = checkpoint {
                TgDownloadPersistence::save_state(&checkpoint).await?;
            }
            positions
        };
        if task.rules.publish_mode != "forward" {
            download_positions(&task, positions).await?;
        }
        publish_pending(&task).await?;
        Ok::<Option<i32>, Error>(scanned_through_message_id)
    }
    .await;
    if !idle {
        finish_cycle(task_id, result, seed_monitor_cursor).await;
    }
}

fn finish_idle_monitor(state: &mut DownloadTaskState) -> bool {
    if !state.running
        || state.pause_requested
        || state.pending_scan_through.is_some()
        || state.task.status != "running"
        || state
            .records
            .iter()
            .any(|r| transfer_pending(r) || r.publish_in_progress || needs_batch(&state.task, r))
    {
        return false;
    }
    state.running = false;
    state.task.status = "monitoring".into();
    true
}

fn can_start(state: &DownloadTaskState) -> bool {
    !state.running
        && !state.pause_requested
        && should_schedule_task(&state.task.status, state.task.monitor)
}

fn end_snapshot(
    mut snapshot: DownloadSnapshot,
    result: Result<Option<i32>>,
    seeding: bool,
) -> DownloadSnapshot {
    let task = &mut snapshot.task;
    task.current_file_name = None;
    task.current_message_id = None;
    match result {
        Err(error) => {
            task.status = "error".into();
            task.error = Some(format!("{error}"));
        }
        Ok(_) if snapshot.history_scan.is_some() => {
            task.status = if snapshot.pause_requested {
                "paused"
            } else {
                "pending"
            }
            .into();
        }
        Ok(_) if !snapshot.pause_requested && snapshot.records.iter().any(transfer_pending) => {
            task.status = "error".into();
            task.error = Some("本批仍有未完成的下载，已保留进度，请检查后继续".into());
        }
        Ok(cursor) => {
            if !snapshot.pause_requested || seeding {
                snapshot.last_scanned_message_id = snapshot
                    .pending_scan_through
                    .take()
                    .or(cursor)
                    .or(snapshot.last_scanned_message_id)
                    .or(task.monitor.then_some(0));
            }
            task.status = if snapshot.pause_requested {
                "paused"
            } else if task.monitor {
                "monitoring"
            } else {
                "completed"
            }
            .into();
        }
    }
    snapshot
}

fn apply_completion(state: &mut DownloadTaskState, snapshot: DownloadSnapshot, saved: Result<()>) {
    state.running = false;
    match saved {
        Ok(()) => {
            state.task = snapshot.task;
            state.last_scanned_message_id = snapshot.last_scanned_message_id;
            state.pending_scan_through = snapshot.pending_scan_through;
            state.history_scan = snapshot.history_scan;
        }
        Err(error) => {
            state.task.status = "error".into();
            state.task.current_file_name = None;
            state.task.current_message_id = None;
            state.task.error = Some(format!(
                "保存任务进度失败，已停止自动执行。请核对发送结果后手动继续。{error}"
            ));
        }
    }
}

// A saved transfer status may outlive the file. Only inspect the uncommitted
// window, including the initial history scan, never the older monitor history.
fn verify_batch_files(snapshot: &DownloadSnapshot, through: i32) -> Result<()> {
    let task = &snapshot.task;
    let previous = snapshot.last_scanned_message_id.unwrap_or(0);
    if task.rules.publish_mode == "forward" {
        // Direct forwarding never has local files. Keep the cursor pinned if a
        // temporary upload has no final receipt, even after local cleanup.
        if let Some(record) = snapshot.records.iter().find(|r| {
            r.forward_via_upload
                && r.message_id > previous
                && r.message_id <= through
                && !has_cleanup_receipt(&task.rules, r)
        }) {
            return Err(Error::Message(format!(
                "消息 {} 尚未收到上传回执，已保留进度",
                record.message_id
            )));
        }
        return Ok(());
    }
    let cleanup = cleanup_enabled(&task.rules);
    for record in snapshot.records.iter() {
        if record.message_id <= previous
            || record.message_id > through
            || !matches!(record.status.as_str(), "downloaded" | "skipped")
            || (cleanup && has_cleanup_receipt(&task.rules, record))
        {
            continue;
        }
        if !media_pipeline::requires_local_copy(record, &task.rules) {
            verified_source(task, record)?;
        }
    }
    if task.rules.publish_mode == "none" {
        for plan in selected_plans(task, &snapshot.records, |record| {
            pending_copy(snapshot, record, through)
        }) {
            let batch = plan.records(&snapshot.records);
            for record in &batch {
                if pending_copy(snapshot, record, through)
                    && !check_copy(task, &batch, record, false)?
                {
                    return Err(Error::Message(format!(
                        "消息 {} 的处理副本缺失或不完整，已保留进度，请继续任务以重建",
                        record.message_id
                    )));
                }
            }
        }
    }
    Ok(())
}

async fn finish_cycle(task_id: i64, result: Result<Option<i32>>, seeding: bool) {
    let Ok(_guard) = lock_task(task_id).await else {
        return;
    };
    let Ok(snapshot) = task_snapshot(task_id).await else {
        return;
    };
    let result = match (result, snapshot.pending_scan_through) {
        (Ok(cursor), Some(through)) if !snapshot.pause_requested => {
            let check = snapshot.clone();
            tokio::task::spawn_blocking(move || verify_batch_files(&check, through))
                .await
                .unwrap_or_else(|_| Err(Error::Message("本批下载文件校验中断，已保留进度".into())))
                .map(|()| cursor)
        }
        (result, _) => result,
    };
    let snapshot = end_snapshot(snapshot, result, seeding);
    let saved = TgDownloadPersistence::save_state(&snapshot).await;
    if let Err(error) = &saved {
        tracing::error!(task_id, "无法保存 TG 任务进度: {error}");
    }
    if let Some(state) = DOWNLOAD_TASKS.lock().await.get_mut(&task_id) {
        apply_completion(state, snapshot, saved);
    }
}

#[cfg(test)]
pub(super) mod tests;
