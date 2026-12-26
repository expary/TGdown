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
pub use resources::task_resources;
pub(super) use video_cover::video_cover_path;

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

fn download_temporary_path(path: &std::path::Path, message_id: i32, sequential: bool) -> PathBuf {
    // The public name can change for a manual download of this same message.
    // All such requests share one lock and a reserved, short temporary name.
    // Keep resumable files stable across restarts. A sequential retry truncates
    // its output, so it must never overwrite bytes covered by a checkpoint.
    let mode = if sequential { "sequential" } else { "chunks" };
    path.with_file_name(format!(".tgdown-download-{message_id}-{mode}.part"))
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

fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            _ => c,
        })
        .collect();
    let value = cleaned.trim();
    if value.is_empty() {
        "media.bin".into()
    } else {
        value.into()
    }
}

fn source_directory(account_id: i64, peer_id: i64, owner: Option<i64>) -> PathBuf {
    let dir = PathBuf::from("data/tg_downloads")
        .join(format!("{account_id}"))
        .join(format!("{peer_id}"));
    match owner {
        Some(id) => dir.join("tasks").join(format!("{id}")),
        None => dir,
    }
}

// Retain the original name and the paths of pre-identity snapshots. New files
// from an edited message must never overwrite the frozen version of another task.
fn media_directory(base: &std::path::Path, identity: Option<TgMediaIdentity>) -> PathBuf {
    match identity {
        Some(TgMediaIdentity::Photo(id)) => base.join("media").join(format!("photo-{id}")),
        Some(TgMediaIdentity::Document(id)) => base.join("media").join(format!("document-{id}")),
        None => base.to_owned(),
    }
}

fn cleanup_enabled(rules: &TgTemplateRules) -> bool {
    // A forwarding task owns only its temporary re-upload files. Never
    // remove another task's cached source, even if that file is identical.
    rules.publish_mode == "forward" || (rules.cleanup_local_files && rules.publish_mode != "none")
}

pub(super) fn file_complete(path: &std::path::Path, size: Option<u64>) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| complete_metadata(&m, size))
}

fn complete_metadata(m: &std::fs::Metadata, size: Option<u64>) -> bool {
    m.is_file() && m.len() > 0 && size.is_none_or(|size| m.len() == size)
}

fn source_file_name(message_id: i32, name: &str) -> String {
    media_pipeline::bounded_file_name(format!("{message_id}-{}", safe_name(name)))
}

fn record_path(base: &std::path::Path, record: &TgDownloadRecord) -> PathBuf {
    media_directory(base, record.source_media).join(source_file_name(
        record.message_id,
        &record.original_file_name,
    ))
}

// Check the attachment before preparing an upload as well as before advancing
// the cursor. Old snapshots may still reference their original shared paths.
pub(super) fn verified_source(task: &TgDownloadTask, record: &TgDownloadRecord) -> Result<PathBuf> {
    let path = record
        .local_path
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Error::Message(format!("消息 {} 尚未下载", record.message_id)))?;
    if record.source_media.is_some() {
        let owner = cleanup_enabled(&task.rules).then_some(task.task_id);
        let base = source_directory(task.account_id, task.peer_id, owner);
        if path != record_path(&base, record) {
            return Err(Error::Message(format!(
                "消息 {} 的原件路径与扫描记录不符，请核对附件",
                record.message_id
            )));
        }
    }
    if !file_complete(&path, record.size) {
        return Err(Error::Message(format!(
            "消息 {} 的本地原件缺失或长度不符，已保留进度，请恢复原件后继续",
            record.message_id
        )));
    }
    Ok(path)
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

fn owned_paths(task: &TgDownloadTask, record: &TgDownloadRecord) -> impl Iterator<Item = PathBuf> {
    // Legacy downloads and manual downloads can be shared by several tasks.
    // Do not delete those paths even when a newer task asks for cleanup.
    let base = source_directory(task.account_id, task.peer_id, Some(task.task_id));
    let dir = media_directory(&base, record.source_media);
    let processed_dir = dir
        .join("processed")
        .join(format!("{}", task.task_id))
        .join(format!("{}", record.message_id));
    let source = record_path(&base, record);
    let original = record
        .local_path
        .as_ref()
        .map(PathBuf::from)
        .filter(|p| *p == source);
    let processed = record
        .processed_path
        .as_ref()
        .map(PathBuf::from)
        .filter(|p| p.parent() == Some(processed_dir.as_path()));
    let cover = original
        .as_ref()
        .filter(|_| record.media_type == "video" && record.source_media.is_some())
        .map(|path| video_cover_path(path, task.task_id, record.message_id));
    original.into_iter().chain(processed).chain(cover)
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
pub(super) mod tests {
    use super::{
        download_temporary_path, ensure_message_peer, filter_task_group, media_download_lock,
        normalized_order, reconcile_cover_reply_records, restored_task_status, scan_ascending,
        should_schedule_task, task_media_matches,
    };
    use crate::model::tg::args::atg_download::{
        TgDownloadRecord, TgDownloadTask, TgMediaItem, TgMediaScan,
    };
    use grammers_session::types::PeerId;
    use std::sync::Arc;

    use super::run_bounded_operations;
    use crate::common::error::Error;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    #[tokio::test]
    async fn bounded_downloads_limit_concurrency_and_finish_every_file() {
        let active = AtomicUsize::new(0);
        let maximum = AtomicUsize::new(0);
        let completed = AtomicUsize::new(0);
        run_bounded_operations(
            vec![0, 1, 2, 3, 4],
            2,
            || async { Ok(true) },
            |index| {
                let active = &active;
                let maximum = &maximum;
                let completed = &completed;
                async move {
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    maximum.fetch_max(current, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(5 + index)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    completed.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(maximum.load(Ordering::SeqCst), 2);
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert_eq!(completed.load(Ordering::SeqCst), 5);
    }

    #[tokio::test]
    async fn failed_download_stops_admission_and_drains_active_work() {
        let started = AtomicUsize::new(0);
        let completed = AtomicUsize::new(0);
        let result = run_bounded_operations(
            vec![0, 1, 2, 3],
            2,
            || async { Ok(true) },
            |index| {
                let started = &started;
                let completed = &completed;
                async move {
                    started.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(if index == 0 { 5 } else { 20 }))
                        .await;
                    completed.fetch_add(1, Ordering::SeqCst);
                    if index == 0 {
                        Err(Error::Message("simulated transfer failure".into()))
                    } else {
                        Ok(())
                    }
                }
            },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(started.load(Ordering::SeqCst), 2);
        assert_eq!(completed.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn pause_stops_new_downloads_and_waits_for_active_files() {
        let accepting = AtomicBool::new(true);
        let started = AtomicUsize::new(0);
        let completed = AtomicUsize::new(0);
        run_bounded_operations(
            vec![0, 1, 2, 3],
            2,
            || async { Ok(accepting.load(Ordering::SeqCst)) },
            |index| {
                let accepting = &accepting;
                let started = &started;
                let completed = &completed;
                async move {
                    started.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(if index == 0 { 5 } else { 20 }))
                        .await;
                    accepting.store(false, Ordering::SeqCst);
                    completed.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(started.load(Ordering::SeqCst), 2);
        assert_eq!(completed.load(Ordering::SeqCst), 2);
    }

    fn scan(order: Option<&str>, reverse: Option<bool>) -> TgMediaScan {
        TgMediaScan {
            account_id: 1,
            peer_id: -1000000000001,
            chat_type: "channel".into(),
            limit: Some(10),
            order: order.map(str::to_owned),
            reverse,
        }
    }

    #[test]
    fn defaults_to_desc_and_accepts_reverse_alias() {
        assert_eq!(scan_ascending(&scan(None, None)).unwrap(), false);
        assert_eq!(scan_ascending(&scan(None, Some(true))).unwrap(), true);
        assert_eq!(normalized_order(None, None).unwrap(), "desc");
        assert_eq!(normalized_order(None, Some(true)).unwrap(), "asc");
    }

    #[test]
    fn smaller_incremental_batches_never_raise_the_previous_ceiling() {
        use std::num::NonZeroU16;
        assert_eq!(super::monitor_batch_size(None), 200);
        assert_eq!(super::monitor_batch_size(NonZeroU16::new(20)), 20);
        assert_eq!(super::monitor_batch_size(NonZeroU16::new(5000)), 200);
    }

    #[test]
    fn failed_monitor_tasks_are_not_retried_without_confirmation() {
        assert!(should_schedule_task("pending", true));
        assert!(should_schedule_task("monitoring", true));
        assert!(!should_schedule_task("error", true));
        assert!(!should_schedule_task("paused", true));
    }

    #[test]
    fn long_source_names_use_the_same_utf8_path_after_snapshot_restore() {
        let prefix = "影".repeat(84);
        let mut record = download_record(7, None, "video", vec![]);
        record.original_file_name = format!("{prefix}.mp4");
        record.source_media = Some(super::TgMediaIdentity::Document(73));
        let base = std::env::temp_dir().join(format!("tgdown-names-{}", std::process::id()));
        let dir = base.join("media/document-73");
        let file = super::source_file_name(7, &record.original_file_name);
        assert!(file.len() <= 255 && file.starts_with("7-影") && file.ends_with(".mp4"));
        assert_ne!(file, super::source_file_name(7, &format!("{prefix}2.mp4")));
        assert_eq!(super::source_file_name(7, "短片.mp4"), "7-短片.mp4");
        let path = dir.join(&file);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, b"video").unwrap();
        record.local_path = Some(format!("{}", path.display()));
        let restored: TgDownloadRecord =
            serde_json::from_slice(&serde_json::to_vec(&record).unwrap()).unwrap();
        assert_eq!(restored.original_file_name, record.original_file_name);
        let recovered = super::record_path(&base, &restored);
        assert_eq!(recovered, path);
        assert!(super::file_complete(&recovered, Some(5)));
        std::fs::remove_file(path).unwrap();
        for part in dir.ancestors().take(3) {
            let _ = std::fs::remove_dir(part);
        }
    }

    #[test]
    fn media_download_part_path_is_stable_per_message_and_mode() {
        let target = std::path::Path::new("media/55-video.mp4");
        assert_eq!(
            download_temporary_path(target, 55, false),
            std::path::PathBuf::from("media/.tgdown-download-55-chunks.part")
        );
        assert_eq!(
            download_temporary_path(target, 55, false),
            download_temporary_path(std::path::Path::new("media/55-renamed.mov"), 55, false)
        );
        assert_ne!(
            download_temporary_path(target, 55, false),
            download_temporary_path(target, 56, false)
        );
        assert_ne!(
            download_temporary_path(target, 55, false),
            download_temporary_path(target, 55, true)
        );
    }

    #[tokio::test]
    async fn concurrent_downloads_for_one_path_share_a_lock() {
        let path = std::path::PathBuf::from("tg-download-lock-test");
        let first = media_download_lock(&path).await;
        let second = media_download_lock(&path).await;
        assert!(Arc::ptr_eq(&first, &second));
        drop(first);
        drop(second);
        let replacement = media_download_lock(&path).await;
        assert_eq!(Arc::strong_count(&replacement), 2);
    }

    #[test]
    fn publish_tasks_require_confirmation_after_restart() {
        assert_eq!(restored_task_status("running", "cover_reply"), "error");
        assert_eq!(restored_task_status("pausing", "album"), "error");
        assert_eq!(restored_task_status("running", "none"), "pending");
        assert_eq!(
            restored_task_status("completed", "cover_reply"),
            "completed"
        );
    }

    pub(crate) fn restored_album(
        task: &TgDownloadTask,
        records: &[TgDownloadRecord],
    ) -> Vec<TgDownloadRecord> {
        let mut state = running_state();
        state.task = task.clone();
        state.records = Arc::new(records.to_vec());
        let snapshot =
            serde_json::from_slice(&serde_json::to_vec(&state.snapshot()).unwrap()).unwrap();
        Arc::unwrap_or_clone(super::restore_snapshot(snapshot).records)
    }

    #[test]
    fn legacy_rootless_video_requires_clear_evidence() {
        let mut task = filter_task();
        task.rules.publish_mode = "cover_reply".into();
        task.rules.cover_source = "none".into();
        let mut rows = vec![
            download_record(16, Some(7), "video", vec![501]),
            download_record(17, Some(7), "video", vec![]),
        ];
        assert!(restored_album(&task, &rows)
            .iter()
            .all(|r| !r.cover_published));
        rows[0].caption = "real title".into();
        assert!(restored_album(&task, &rows)
            .iter()
            .all(|r| r.cover_published));
        rows[0].caption.clear();
        rows[1].cover_published = true;
        assert!(restored_album(&task, &rows)
            .iter()
            .all(|r| r.cover_published));
    }

    #[test]
    fn cover_reply_restore_marks_legacy_album_photos_when_video_was_sent() {
        let mut records = vec![
            download_record(1, Some(42), "image", vec![]),
            download_record(2, Some(42), "image", vec![]),
            download_record(3, Some(42), "video", vec![900]),
            download_record(4, Some(43), "image", vec![]),
        ];

        reconcile_cover_reply_records(
            &super::TgTemplateRules {
                publish_mode: "cover_reply".into(),
                ..Default::default()
            },
            &mut records,
        );

        assert!(records[0].cover_published);
        assert!(records[1].cover_published);
        assert!(records[2].cover_published);
        assert_eq!(records[1].publish_root_message_id, None);
        assert!(records[3].published_message_ids.is_empty());
    }

    #[test]
    fn cover_reply_restore_does_not_fabricate_photo_receipts() {
        let mut records = vec![
            download_record(20, Some(61), "image", vec![]),
            download_record(21, Some(61), "image", vec![]),
        ];

        reconcile_cover_reply_records(
            &super::TgTemplateRules {
                publish_mode: "cover_reply".into(),
                ..Default::default()
            },
            &mut records,
        );

        assert!(records.iter().all(|record| !record.cover_published));
        assert!(records
            .iter()
            .all(|record| record.published_message_ids.is_empty()));
    }

    #[test]
    fn unknown_legacy_cover_is_not_assumed_complete_and_restore_requires_confirmation() {
        let mut records = vec![
            download_record(30, Some(71), "image", vec![]),
            download_record(31, Some(71), "video", vec![]),
        ];
        reconcile_cover_reply_records(
            &super::TgTemplateRules {
                publish_mode: "cover_reply".into(),
                ..Default::default()
            },
            &mut records,
        );

        assert!(!records[0].cover_published);
        assert!(!records[1].cover_published);
        assert_eq!(restored_task_status("running", "cover_reply"), "error");
        assert!(!should_schedule_task("error", true));
    }

    #[test]
    fn cover_reply_restore_leaves_interrupted_albums_pending() {
        let mut records = vec![
            download_record(10, Some(51), "image", vec![]),
            download_record(11, Some(51), "image", vec![]),
            download_record(12, Some(52), "video", vec![]),
            download_record(13, Some(52), "image", vec![]),
        ];

        reconcile_cover_reply_records(
            &super::TgTemplateRules {
                publish_mode: "cover_reply".into(),
                ..Default::default()
            },
            &mut records,
        );

        assert!(!records[0].cover_published);
        assert!(!records[1].cover_published);
        assert!(!records[2].cover_published);
        assert!(!records[3].cover_published);
    }

    pub(crate) fn download_record(
        message_id: i32,
        grouped_id: Option<i64>,
        media_type: &str,
        published_message_ids: Vec<i32>,
    ) -> TgDownloadRecord {
        TgDownloadRecord {
            record_id: message_id as u64,
            forward_via_upload: false,
            message_id,
            source_media: None,
            file_name: format!("{message_id}.bin"),
            original_file_name: format!("{message_id}.bin"),
            local_path: Some(format!("/tmp/{message_id}.bin")),
            processed_path: None,
            checksum: None,
            checksum_algorithm: None,
            published_message_ids,
            publish_root_message_id: None,
            cover_published: false,
            without_cover: false,
            cover_image_confirmed: false,
            cover_frames_sent: 0,
            publish_in_progress: false,
            preview_published: false,
            preview_root_message_id: None,
            preview_frames_sent: 0,
            media_type: media_type.into(),
            caption: String::new(),
            size: None,
            grouped_id,
            reply_to_message_id: None,
            date: String::new(),
            status: "downloaded".into(),
            error: None,
            deduplicated: false,
            created_at: String::new(),
        }
    }

    #[test]
    fn explicit_order_takes_precedence_and_rejects_unknown_values() {
        assert_eq!(
            scan_ascending(&scan(Some("asc"), Some(false))).unwrap(),
            true
        );
        assert_eq!(normalized_order(Some("desc"), Some(true)).unwrap(), "desc");
        assert!(normalized_order(Some("newest"), None).is_err());
    }

    #[test]
    fn rejects_messages_from_a_different_peer() {
        let requested = PeerId::from_bot_api_dialog_id(-1001234567890).unwrap();
        let same = PeerId::from_bot_api_dialog_id(-1001234567890).unwrap();
        let other = PeerId::from_bot_api_dialog_id(-1001234567891).unwrap();
        assert!(ensure_message_peer(requested, same).is_ok());
        assert!(ensure_message_peer(requested, other).is_err());
    }

    pub(crate) fn filter_task() -> TgDownloadTask {
        TgDownloadTask {
            task_id: 1,
            account_id: 2,
            peer_id: -1000000000001,
            chat_type: "channel".into(),
            limit: 50,
            order: "desc".into(),
            monitor: true,
            template_id: Some(3),
            template_name: Some("filter-test".into()),
            rules: Default::default(),
            bot_id: None,
            target_chat_id: None,
            target_chat_type: None,
            upload_mode: "account".into(),
            upload_account_id: None,
            media_types: Vec::new(),
            caption_keywords: Vec::new(),
            target_count: 0,
            downloaded_count: 0,
            deduplicated_count: 0,
            status: "pending".into(),
            error: None,
            current_message_id: None,
            current_file_name: None,
            transfer_progress: None,
            record_version: None,
            created_at: "now".into(),
        }
    }

    #[test]
    fn task_list_counts_confirmed_forwarded_records_once() {
        let mut task = filter_task();
        task.downloaded_count = 3;
        let records = [
            download_record(1, None, "photo", vec![11, 12]),
            download_record(2, None, "photo", vec![0, -1]),
            download_record(3, None, "photo", vec![]),
        ];
        let local = serde_json::to_value(super::queries::listed_task(task.clone(), || {
            super::queries::ReceiptCounts::read(&records)
        }))
        .unwrap();
        assert_eq!(local["downloaded_count"], 3);
        assert!(local.get("forwarded_count").is_none());
        task.rules.publish_mode = "forward".into();
        let forward = serde_json::to_value(super::queries::listed_task(task, || {
            super::queries::ReceiptCounts::read(&records)
        }))
        .unwrap();
        assert_eq!(forward["forwarded_count"], 1);
        assert_eq!(forward["task_id"], "1");
        assert!(forward.get("records").is_none());
    }

    pub(super) fn media_item(message_id: i32, caption: &str) -> TgMediaItem {
        TgMediaItem {
            direct_forward_restricted: false,
            message_id,
            source_media: None,
            file_name: format!("{message_id}.mp4"),
            media_type: "video".into(),
            size: None,
            grouped_id: None,
            reply_to_message_id: None,
            caption: caption.into(),
            date: String::new(),
            downloaded: false,
        }
    }

    #[test]
    fn count_history_pages_past_sparse_messages_and_real_exhaustion() {
        for count in [5000, 5001] {
            let mut task = filter_task();
            task.rules.download_mode = "both".into();
            task.caption_keywords = vec!["match".into()];
            let mut page = super::ScanWindow::new(Some(&task), None, None, 1, None).unwrap();
            for id in (1..=count).rev() {
                if !page.wants_more() {
                    break;
                }
                let item = match id {
                    1 => Some(media_item(id, "match")),
                    42 => Some(media_item(id, "filtered")),
                    _ => None,
                };
                assert!(page.push(id, 0, None, item).unwrap());
            }
            let mut result = page.finish(false, false).unwrap();
            assert_eq!(result.through, Some(count));
            if count == 5001 {
                assert_eq!(result.before, Some(2));
                let mut state = running_state();
                state.last_scanned_message_id = None;
                super::stage_page(
                    &mut state,
                    result.items,
                    result.through,
                    false,
                    result.before,
                )
                .unwrap();
                let checkpoint = super::end_snapshot(state.snapshot(), Ok(None), false);
                assert_eq!(checkpoint.task.status, "pending");
                assert!(checkpoint.last_scanned_message_id.is_none());
                let mut next =
                    super::ScanWindow::new(Some(&task), None, checkpoint.history_scan, 1, None)
                        .unwrap();
                assert!(next.push(1, 0, None, Some(media_item(1, "match"))).unwrap());
                result = next.finish(false, true).unwrap();
            }
            assert_eq!(result.items.len(), 1);
            assert_eq!(result.items[0].message_id, 1);
            assert_eq!(result.through, Some(count));
            assert!(result.before.is_none());
        }
        let task = filter_task();
        let mut short = super::ScanWindow::new(Some(&task), None, None, 1, None).unwrap();
        short.push(5001, 0, None, None).unwrap();
        let result = short.finish(false, true).unwrap();
        assert_eq!(
            (result.before, result.through, result.items.len()),
            (None, Some(5001), 0)
        );
    }

    #[test]
    fn history_across_album_boundary_is_frozen_before_pause_and_reordered_only_once() {
        use std::num::NonZeroU16;
        let mut state = running_state();
        state.task.order = "asc".into();
        state.task.rules.group_mode = "album".into();
        state.task.rules.publish_mode = "forward".into();
        state.last_scanned_message_id = None;
        let mut window =
            super::ScanWindow::new(Some(&state.task), None, None, 3, NonZeroU16::new(3)).unwrap();
        for id in (4..=5003).rev() {
            let item = (id == 4).then(|| TgMediaItem {
                grouped_id: Some(9),
                ..media_item(id, "new")
            });
            window
                .push(id, 0, item.as_ref().and_then(|i| i.grouped_id), item)
                .unwrap();
        }
        assert!(window.wants_more());
        assert!(window
            .push(
                3,
                0,
                Some(9),
                Some(TgMediaItem {
                    grouped_id: Some(9),
                    ..media_item(3, "album")
                })
            )
            .unwrap());
        assert!(!window
            .push(2, 0, None, Some(media_item(2, "lookahead")))
            .unwrap());
        let result = window.finish(true, false).unwrap();
        assert_eq!(result.before, Some(3));
        assert!(super::stage_page(
            &mut state,
            result.items,
            result.through,
            false,
            result.before
        )
        .unwrap()
        .is_empty());
        assert_eq!(state.task.downloaded_count, 0);
        let mut paused = state.snapshot();
        paused.pause_requested = true;
        let checkpoint = super::end_snapshot(paused, Ok(None), false);
        let mut state = super::restore_snapshot(
            serde_json::from_slice(&serde_json::to_vec(&checkpoint).unwrap()).unwrap(),
        );
        assert_eq!(state.task.status, "paused");
        assert!(state
            .records
            .iter()
            .all(|r| r.status == "pending" && r.published_message_ids.is_empty()));
        assert!(super::pause_transition(&state, false).is_ok());
        let mut capped = super::ScanWindow::new(
            Some(&state.task),
            None,
            state.history_scan,
            3,
            NonZeroU16::new(2),
        )
        .unwrap();
        assert!(capped
            .push(2, 0, None, Some(media_item(2, "next")))
            .is_err());
        let mut next = super::ScanWindow::new(
            Some(&state.task),
            None,
            state.history_scan,
            3,
            NonZeroU16::new(3),
        )
        .unwrap();
        next.push(2, 0, None, Some(media_item(2, "next"))).unwrap();
        let result = next.finish(true, false).unwrap();
        assert_eq!(result.through, Some(5003));
        state.pause_requested = false;
        super::stage_downloads(&mut state, result.items, result.through, false).unwrap();
        assert_eq!(state.pending_scan_through, Some(5003));
        assert_eq!(state.last_scanned_message_id, None);
        assert_eq!(state.task.downloaded_count, 3);
        assert_eq!(
            state
                .records
                .iter()
                .map(|r| r.message_id)
                .collect::<Vec<_>>(),
            [2, 3, 4]
        );
        assert_eq!(state.record_positions[&2], 0);
        super::stage_downloads(&mut state, Vec::new(), Some(5003), false).unwrap();
        assert_eq!(state.records[0].message_id, 2);
        assert_eq!(state.task.downloaded_count, 3);
    }

    #[test]
    fn scan_window_finishes_boundary_album_without_consuming_next_group() {
        use super::{within_scan_window, MAX_SCAN_MESSAGES};
        let limit = MAX_SCAN_MESSAGES as i32;
        for album_len in [1, 2, 10] {
            let mut task = filter_task();
            task.caption_keywords = vec!["matched".into()];
            let mut group = Vec::new();
            let mut pending = None;
            let mut scanned = MAX_SCAN_MESSAGES - 1;
            let first_next = limit + album_len;
            let mut cursor = limit - 1;
            for id in limit..=first_next {
                let group_id = Some(if id == first_next { 43 } else { 42 });
                if !within_scan_window(scanned, pending, group_id).unwrap() {
                    break;
                }
                let mut item = media_item(id, if id == first_next - 1 { "matched" } else { "" });
                item.grouped_id = group_id;
                group.push(item);
                pending = group_id;
                scanned += 1;
                cursor = id;
            }
            let mut selected = Vec::new();
            super::append_scan_group(&task, &mut selected, group, None).unwrap();
            assert_eq!(
                selected
                    .iter()
                    .map(|item| item.message_id)
                    .collect::<Vec<_>>(),
                (limit..first_next).collect::<Vec<_>>()
            );
            assert_eq!(cursor + 1, first_next);
            assert!(within_scan_window(0, None, Some(43)).unwrap());
        }
    }

    #[test]
    fn scan_window_does_not_extend_ungrouped_messages_or_truncate_oversized_albums() {
        use super::{within_scan_window, MAX_SCAN_MESSAGES};
        assert!(!within_scan_window(MAX_SCAN_MESSAGES, None, None).unwrap());
        assert!(!within_scan_window(MAX_SCAN_MESSAGES, None, Some(42)).unwrap());
        assert!(!within_scan_window(MAX_SCAN_MESSAGES, Some(42), None).unwrap());
        assert!(within_scan_window(MAX_SCAN_MESSAGES + 9, Some(42), Some(42)).is_err());
    }

    #[test]
    fn backfill_limit_counts_matches_and_never_splits_an_album_or_advances_on_error() {
        let mut task = filter_task();
        task.rules.keyword_scope = "message".into();
        task.rules.exclude_keywords = vec!["hidden".into()];
        let limit = std::num::NonZeroU16::new(500);
        let mut selected: Vec<_> = (1..=499).map(|id| media_item(id, "public")).collect();
        let mut album = vec![media_item(500, "public"), media_item(501, "public")];
        for item in &mut album {
            item.grouped_id = Some(42);
        }
        let error = super::append_scan_group(&task, &mut selected, album, limit).unwrap_err();
        assert_eq!(selected.len(), 499);
        let mut state = running_state();
        state.last_scanned_message_id = None;
        let stopped = super::end_snapshot(state.snapshot(), Err(error), false);
        assert_eq!(stopped.task.status, "error");
        assert_eq!(stopped.last_scanned_message_id, None);
        assert!(stopped.records.is_empty());
        super::append_scan_group(
            &task,
            &mut selected,
            vec![media_item(502, "hidden"), media_item(503, "public")],
            limit,
        )
        .unwrap();
        assert_eq!(selected.len(), 500);
        assert_eq!(selected.last().unwrap().message_id, 503);
        super::append_scan_group(&task, &mut selected, vec![media_item(504, "public")], None)
            .unwrap();
        assert_eq!(selected.len(), 501);
    }

    #[test]
    fn empty_caption_keywords_downloads_all_media() {
        let task = filter_task();
        let group = vec![media_item(1, "first"), media_item(2, "second")];

        let matched = filter_task_group(&task, group);

        assert_eq!(matched.len(), 2);
    }

    #[test]
    fn exclude_keywords_filter_media_when_caption_keywords_are_empty() {
        let mut task = filter_task();
        task.rules.keyword_scope = "message".into();
        task.rules.exclude_keywords = vec!["spoiler".into()];
        let group = vec![media_item(1, "public release"), media_item(2, "spoiler")];

        let matched = filter_task_group(&task, group);

        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].message_id, 1);
    }

    #[test]
    fn template_filters_media_types_and_caption_keywords() {
        let task = TgDownloadTask {
            task_id: 1,
            account_id: 2,
            peer_id: -1000000000001,
            chat_type: "channel".into(),
            limit: 50,
            order: "desc".into(),
            monitor: true,
            template_id: Some(3),
            template_name: Some("videos".into()),
            rules: Default::default(),
            bot_id: None,
            target_chat_id: None,
            target_chat_type: None,
            upload_mode: "account".into(),
            upload_account_id: None,
            media_types: vec!["video".into()],
            caption_keywords: vec!["release".into()],
            target_count: 0,
            downloaded_count: 0,
            deduplicated_count: 0,
            status: "pending".into(),
            error: None,
            current_message_id: None,
            current_file_name: None,
            transfer_progress: None,
            record_version: None,
            created_at: "now".into(),
        };
        let make_item = |media_type: &str, caption: &str| TgMediaItem {
            direct_forward_restricted: false,
            message_id: 1,
            source_media: None,
            file_name: "clip.mp4".into(),
            media_type: media_type.into(),
            size: None,
            grouped_id: None,
            reply_to_message_id: None,
            caption: caption.into(),
            date: String::new(),
            downloaded: false,
        };
        assert!(task_media_matches(
            &task,
            &make_item("video", "New release"),
            "New release",
            true
        ));
        assert!(!task_media_matches(
            &task,
            &make_item("image", "New release"),
            "New release",
            true
        ));
        assert!(!task_media_matches(
            &task,
            &make_item("video", "teaser"),
            "teaser",
            false
        ));
    }

    #[test]
    fn empty_monitor_seed_is_not_repeated() {
        let mut task = filter_task();
        task.rules.download_mode = "monitor".into();
        assert!(super::needs_monitor_seed(&task, None));
        let cursor = super::seed_cursor(None);
        assert_eq!(cursor, Some(0));
        assert!(!super::needs_monitor_seed(&task, cursor));
        assert_eq!(super::seed_cursor(Some(123)), Some(123));
        task.rules.download_mode = "both".into();
        assert!(!super::needs_monitor_seed(&task, None));
    }

    #[test]
    fn preview_recovery_skips_confirmed_primary_and_non_videos() {
        let mut rules = filter_task().rules;
        rules.preview_enabled = true;
        let mut video = download_record(1, Some(45), "video", vec![]);
        let image = download_record(2, Some(45), "image", vec![]);
        assert!(super::needs_preview(&video, &rules));
        assert!(!super::needs_preview(&image, &rules));
        assert!(!super::needs_primary(&video, &rules));
        rules.publish_mode = "album".into();
        assert!(super::needs_primary(&video, &rules));
        video.published_message_ids.push(123);
        assert!(!super::needs_primary(&video, &rules));
        assert!(super::needs_preview(&video, &rules));
        video.preview_published = true;
        assert!(!super::needs_preview(&video, &rules));
    }

    #[test]
    fn pending_pause_never_reschedules_after_restart() {
        let mut task = filter_task();
        task.status = "pausing".into();
        super::restore_status(&mut task, true, &[]);
        assert_eq!(task.status, "paused");
        assert!(!should_schedule_task(&task.status, task.monitor));
        task.rules.preview_enabled = true;
        task.status = "running".into();
        super::restore_status(&mut task, false, &[]);
        assert_eq!(task.status, "error");
        assert!(!should_schedule_task(&task.status, task.monitor));
    }

    #[tokio::test]
    async fn failed_preparation_belongs_only_to_the_unreadable_member() {
        let mut state = running_state();
        state.task.task_id = 904236;
        state.task.rules.publish_mode = "individual".into();
        state.task.rules.group_mode = "album".into();
        let first = download_record(16, Some(8), "video", vec![501]);
        let mut missing = download_record(17, Some(8), "video", vec![]);
        missing.local_path = None;
        let last = download_record(18, Some(8), "video", vec![]);
        state.records = Arc::new(vec![first.clone(), missing, last.clone()]);
        state.record_positions.extend([(16, 0), (17, 1), (18, 2)]);
        let task = state.task.clone();
        super::DOWNLOAD_TASKS
            .lock()
            .await
            .insert(task.task_id, state);
        let err = super::publish_pending(&task).await.unwrap_err();
        let state = super::DOWNLOAD_TASKS
            .lock()
            .await
            .remove(&task.task_id)
            .unwrap();
        assert!(err.to_string().contains("17"));
        assert_eq!(state.records[0], first);
        assert!(state.records[1].error.as_deref().unwrap().contains("17"));
        assert!(!state.records[1].publish_in_progress);
        assert_eq!(state.records[2], last);
    }

    #[test]
    fn scoped_intents_distinguish_unsent_album_parts_from_unknown_final_results() {
        use crate::service::tg::delivery_error::SendFailure;
        let mut state = running_state();
        state.task.rules.publish_mode = "album".into();
        let rows = vec![
            download_record(16, Some(1), "video", vec![501]),
            download_record(17, Some(1), "video", vec![]),
            download_record(18, Some(1), "video", vec![]),
        ];
        state.records = Arc::new(rows.clone());
        state.record_positions.extend([(16, 0), (17, 1), (18, 2)]);
        assert!(super::merge_batch(&mut state, &rows, &[19]).is_err());
        super::merge_batch(&mut state, &rows, &[17, 18]).unwrap();
        assert!(!state.records[0].publish_in_progress);
        assert!(state.records[1].publish_in_progress && state.records[2].publish_in_progress);
        let missing = SendFailure::preparing(
            1,
            Error::Message("相册第 2/2 个文件 FILE_PART_MISSING 962".into()),
        )
        .for_sources("媒体发布", &[17, 18]);
        super::record_failure(&mut state, &rows, &missing);
        assert_eq!(state.records[0], rows[0]);
        assert_eq!(state.records[1], rows[1]);
        assert!(!state.records[2].publish_in_progress);
        assert!(state.records[2].error.as_deref().unwrap().contains("962"));
        let restored = super::restore_snapshot(state.snapshot());
        assert!(restored.task.error.unwrap().contains("962"));
        super::merge_batch(&mut state, &rows, &[17]).unwrap();
        let unknown = SendFailure::submitted(Error::Message("timeout".into()))
            .for_sources("预览帧发送", &[17, 17]);
        super::record_failure(&mut state, &rows, &unknown);
        assert_eq!(state.records[0], rows[0]);
        assert!(state.records[1].publish_in_progress);
        assert!(state.records[1]
            .error
            .as_deref()
            .unwrap()
            .contains("预览帧"));
        assert_eq!(state.records[2], rows[2]);
        assert!(!super::can_start(&super::restore_snapshot(
            state.snapshot()
        )));
    }

    #[test]
    fn missing_part_diagnosis_survives_restart_without_scheduling_a_resend() {
        let mut snapshot = running_state().snapshot();
        snapshot.task.status = "error".into();
        snapshot.task.rules.publish_mode = "forward".into();
        let detail = "FILE_PART_MISSING caused by messages.uploadMedia (value: 962)";
        snapshot.task.error = Some(detail.into());
        let mut record = download_record(21, None, "video", vec![]);
        record.forward_via_upload = true;
        record.publish_in_progress = true;
        record.error = Some(detail.into());
        snapshot.records = Arc::new(vec![record.clone()]);
        for _ in 0..2 {
            let state = super::restore_snapshot(snapshot);
            assert!(!super::can_start(&state));
            assert_eq!(state.task.status, "error");
            let diagnosis = state.task.error.as_deref().unwrap();
            assert_eq!(diagnosis.matches("缺少分块").count(), 1);
            assert_eq!(diagnosis.matches("962").count(), 1);
            assert!(diagnosis.contains("核对"));
            assert_eq!(state.records[0], record);
            snapshot = state.snapshot();
        }
    }

    #[test]
    fn restored_monitor_blocks_uncertain_sends_and_keeps_confirmed_receipts() {
        for (preview, in_flight, blocked) in [
            (false, false, false),
            (false, true, true),
            (true, false, true),
            (true, true, true),
        ] {
            let mut snapshot = running_state().snapshot();
            snapshot.task.status = "monitoring".into();
            snapshot.task.rules.publish_mode = "album".into();
            snapshot.task.rules.preview_enabled = preview;
            let mut record = download_record(21, None, "video", vec![501]);
            record.publish_in_progress = in_flight;
            if preview {
                record.preview_root_message_id = Some(502);
                record.preview_frames_sent = 3;
            }
            snapshot.records = Arc::new(vec![record.clone()]);
            snapshot.pending_scan_through = Some(25);
            let bytes = serde_json::to_vec(&snapshot).unwrap();
            let state = super::restore_snapshot(serde_json::from_slice(&bytes).unwrap());
            assert_eq!(state.records[0], record);
            assert_eq!(state.last_scanned_message_id, Some(15));
            assert_eq!(state.pending_scan_through, Some(25));
            assert_eq!(super::can_start(&state), !blocked);
            if blocked {
                assert_eq!(state.task.status, "error");
                assert!(state.task.error.as_deref().unwrap().contains("核对"));
            } else {
                assert_eq!(state.task.status, "monitoring");
            }
        }
    }

    pub(super) fn running_state() -> super::DownloadTaskState {
        let mut task = filter_task();
        task.status = "running".into();
        super::DownloadTaskState {
            created_instant: None,
            task,
            resources: Arc::default(),
            write_lock: Default::default(),
            download_cancel: Default::default(),
            records: Default::default(),
            next_record_id: 1,
            record_version: Default::default(),
            active_downloads: Default::default(),
            record_positions: Default::default(),
            running: true,
            pause_requested: false,
            last_scanned_message_id: Some(15),
            pending_scan_through: None,
            history_scan: None,
        }
    }

    #[test]
    fn version_covers_receipts_previews_and_errors_but_is_not_checkpointed() {
        let mut state = running_state();
        let mut item = download_record(1, None, "video", vec![]);
        state.records = Arc::new(vec![item.clone()]);
        state.record_positions.insert(1, 0);
        let version = state.task_view().record_version.unwrap();
        assert_eq!(state.task_view().record_version.as_ref(), Some(&version));
        item.published_message_ids.push(19);
        super::merge_batch(&mut state, &[item.clone()], &[]).unwrap();
        let receipt = state.task_view().record_version.unwrap();
        assert_ne!(receipt, version);
        item.preview_frames_sent = 2;
        super::merge_batch(&mut state, &[item], &[]).unwrap();
        let preview = state.task_view().record_version.unwrap();
        assert_ne!(preview, receipt);
        state.record_version.edit(&mut state.records)[0].error = Some("retry".into());
        assert_ne!(state.task_view().record_version.unwrap(), preview);
        assert!(serde_json::to_value(state.snapshot()).unwrap()["task"]
            .get("record_version")
            .is_none());
    }

    #[test]
    fn active_downloads_finish_in_any_order_without_scanning_history() {
        let mut state = running_state();
        state.records = Arc::new(
            (1..=5000)
                .map(|id| download_record(id, None, "video", vec![]))
                .collect(),
        );
        for pos in 0..state.records.len() {
            state.active_downloads.insert(pos);
            super::finish_current_download(&mut state, pos);
            assert!(state.task.current_message_id.is_none());
        }
        for (position, result, next) in [
            (10, "skipped", Some(4000)),
            (3999, "failed", Some(3)),
            (2, "pending", None),
        ] {
            if position == 10 {
                state.active_downloads.extend([2, 10, 3999]);
            }
            Arc::make_mut(&mut state.records)[position].status = result.into();
            super::finish_current_download(&mut state, position);
            assert_eq!(state.task.current_message_id, next);
        }
        assert!(state.task.current_file_name.is_none());
        assert!(super::restore_snapshot(state.snapshot())
            .active_downloads
            .is_empty());
    }

    #[test]
    fn journal_rejects_a_bad_second_item_without_changing_the_first() {
        use super::TgMediaIdentity::{Document, Photo};
        let mut state = running_state();
        let mut first = download_record(20, Some(77), "image", vec![501]);
        first.source_media = Some(Photo(21));
        let mut second = download_record(21, Some(77), "image", vec![]);
        second.source_media = Some(Document(22));
        state.records = Arc::new(vec![first.clone(), second.clone()]);
        state.record_positions = [(20, 0), (21, 1)].into();
        let before = state.snapshot();
        first.publish_root_message_id = Some(501);
        second.published_message_ids.push(502);
        let mut invalid = second.clone();
        invalid.source_media = Some(Photo(22));
        for bad in [invalid, first.clone()] {
            assert!(super::merge_batch(&mut state, &[first.clone(), bad], &[]).is_err());
            assert!(Arc::ptr_eq(&state.records, &before.records));
            assert_eq!(state.records[0].published_message_ids, [501]);
            assert_eq!(state.records[0].publish_root_message_id, None);
            assert!(!state.records[0].publish_in_progress);
            assert!(state.records[1].published_message_ids.is_empty());
        }
        super::merge_batch(&mut state, &[first, second], &[]).unwrap();
        assert_eq!(state.records[0].publish_root_message_id, Some(501));
        assert_eq!(state.records[1].published_message_ids, [502]);
    }

    #[test]
    fn frozen_download_checks_attachment_identity_and_legacy_metadata() {
        use super::TgMediaIdentity::{Document, Photo};
        let mut record = download_record(21, Some(90), "image", vec![]);
        record.size = Some(4);
        record.source_media = Some(Document(i64::MAX));
        let mut data = serde_json::to_value(&record).unwrap();
        assert_eq!(data["source_media"]["document"], "9223372036854775807");
        let restored: TgDownloadRecord = serde_json::from_value(data.clone()).unwrap();
        let check = |id, group, media, kind, size| {
            super::check_download_source(&restored, id, group, media, kind, size)
        };
        let original = Document(i64::MAX);
        assert!(check(21, Some(90), original, "image", Some(4)).is_ok());
        for replacement in [Document(42), Photo(i64::MAX)] {
            assert!(check(21, Some(90), replacement, "image", Some(4)).is_err());
        }
        assert!(check(22, Some(90), original, "image", Some(4)).is_err());
        assert!(check(21, None, original, "image", Some(4)).is_err());
        assert!(check(21, Some(90), original, "video", Some(4)).is_err());
        assert!(check(21, Some(90), original, "image", None).is_err());
        data.as_object_mut().unwrap().remove("source_media");
        let legacy: TgDownloadRecord = serde_json::from_value(data).unwrap();
        assert!(legacy.source_media.is_none());
        assert!(
            super::check_download_source(&legacy, 21, Some(90), original, "image", Some(4)).is_ok()
        );
        assert!(
            super::check_download_source(&legacy, 21, Some(90), original, "image", Some(3))
                .is_err()
        );
    }

    #[test]
    fn file_checks_skip_old_history_and_confirmed_cleanup_only() {
        let mut state = running_state();
        let mut records = vec![
            download_record(15, None, "file", vec![]),
            download_record(21, None, "video", vec![501]),
            download_record(26, None, "file", vec![]),
        ];
        for item in &mut records {
            item.local_path = None;
        }
        state.records = Arc::new(records);
        state.task.rules.publish_mode = "album".into();
        state.task.rules.cleanup_local_files = true;
        assert!(super::verify_batch_files(&state.snapshot(), 25).is_ok());
        state.task.rules.preview_enabled = true;
        assert!(super::verify_batch_files(&state.snapshot(), 25).is_err());
        let video = &mut Arc::make_mut(&mut state.records)[1];
        video.preview_published = true;
        video.preview_root_message_id = Some(901);
        assert!(super::verify_batch_files(&state.snapshot(), 25).is_ok());
        state.task.rules.cleanup_local_files = false;
        assert!(super::verify_batch_files(&state.snapshot(), 25).is_err());
        state.task.rules.preview_enabled = false;
        state.task.rules.publish_mode = "forward".into();
        assert!(super::verify_batch_files(&state.snapshot(), 25).is_ok());
    }

    #[tokio::test]
    async fn journal_rejects_mismatched_receipts_and_updates_the_right_position() {
        let mut state = running_state();
        state.records = super::Arc::new(vec![
            download_record(92, None, "video", vec![]),
            download_record(8, None, "video", vec![]),
        ]);
        state.record_positions = [(92, 0), (8, 1)].into();
        let before = state.snapshot();
        assert!(super::Arc::ptr_eq(&before.records, &state.records));
        let mut update = download_record(8, None, "video", vec![501]);
        super::merge_batch(&mut state, &[update.clone()], &[]).unwrap();
        assert!(before.records[1].published_message_ids.is_empty());
        let json = super::TgDownloadPersistence::encode_state(&state.snapshot())
            .await
            .unwrap();
        let encoded: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(encoded["records"][1]["published_message_ids"][0], 501);
        let restored: super::DownloadSnapshot = serde_json::from_value(encoded).unwrap();
        assert_eq!(restored.records[1].published_message_ids, [501]);
        assert_eq!(restored.last_scanned_message_id, Some(15));
        assert!(state.records[0].published_message_ids.is_empty());
        assert_eq!(state.records[1].published_message_ids, [501]);
        update.record_id = 92;
        assert!(super::merge_batch(&mut state, &[update], &[]).is_err());
    }

    #[tokio::test]
    async fn sequential_download_waits_for_slow_writer_and_keeps_last_short_chunk() {
        use std::cell::Cell;
        use tokio::io::AsyncReadExt;

        let (writer, mut reader) = tokio::io::duplex(1);
        let requested = Cell::new(0);
        let mut chunks = [b"abcd".to_vec(), b"efgh".to_vec(), b"i".to_vec()].into_iter();
        let stream = futures::stream::poll_fn(|_| {
            requested.set(requested.get() + 1);
            std::task::Poll::Ready(chunks.next().map(Ok))
        });
        let copy = super::write_media_chunks(writer, stream);
        tokio::pin!(copy);
        // One byte fits. The remaining three must drain before pulling chunk 2.
        assert!(futures::poll!(&mut copy).is_pending());
        assert_eq!(requested.get(), 1);
        let mut output = [0; 9];
        let (written, read) = tokio::join!(copy, reader.read_exact(&mut output));
        written.unwrap();
        assert_eq!(read.unwrap(), 9);
        assert_eq!(&output, b"abcdefghi");
        assert_eq!(requested.get(), 4); // Three chunks and EOF.
    }

    #[tokio::test]
    async fn sequential_download_stops_on_write_failure_and_cleans_only_partial_file() {
        use tokio::io::AsyncWriteExt;

        let dir = std::env::temp_dir().join(format!(
            "tgdown-io-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        tokio::fs::create_dir(&dir).await.unwrap();
        let path = dir.join("media.mp4");
        let tmp = super::download_temporary_path(&path, 7, true);
        tokio::fs::write(&path, b"original").await.unwrap();
        let requested = std::cell::Cell::new(0);
        let result = super::transfer_media(None, &tmp, || async {
            let mut partial = tokio::fs::File::create(&tmp).await?;
            partial.write_all(b"partial").await?;
            partial.flush().await?;
            drop(partial);
            // A read-only file deterministically fails writes even when running as root.
            let readonly = tokio::fs::File::open(&tmp).await?;
            let stream = futures::stream::poll_fn(|_| {
                requested.set(requested.get() + 1);
                std::task::Poll::Ready(Some(Ok(vec![1, 2, 3])))
            });
            super::write_media_chunks(readonly, stream).await
        })
        .await;
        assert!(result.is_err());
        assert_eq!(requested.get(), 1);
        assert!(!tmp.exists());
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"original");
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    #[tokio::test]
    async fn pause_wins_before_rename_for_both_download_modes_without_touching_completed_media() {
        let dir = std::env::temp_dir().join(format!("tgdown-pause-{}", rand::random::<u64>()));
        tokio::fs::create_dir(&dir).await.unwrap();
        let path = dir.join("media.mp4");
        tokio::fs::write(&path, b"original").await.unwrap();
        for sequential in [false, true] {
            let tmp = super::download_temporary_path(&path, 7, sequential);
            tokio::fs::write(&tmp, b"partial").await.unwrap();
            let cancel = super::CancellationToken::new();
            cancel.cancel();
            let done = super::commit_download(&tmp, &path, Some(7), Ok(true), &cancel)
                .await
                .unwrap();
            assert!(!done);
            assert!(!tmp.exists());
            assert_eq!(tokio::fs::read(&path).await.unwrap(), b"original");
        }
        let tmp = super::download_temporary_path(&path, 7, false);
        tokio::fs::write(&tmp, b"partial").await.unwrap();
        let cancel = super::CancellationToken::new();
        let error = Err(super::Error::Message("network failure".into()));
        assert!(super::commit_download(&tmp, &path, None, error, &cancel)
            .await
            .is_err());
        assert_eq!(tokio::fs::read(&tmp).await.unwrap(), b"partial");
        tokio::fs::write(&tmp, b"complete").await.unwrap();
        assert!(
            super::commit_download(&tmp, &path, Some(8), Ok(true), &cancel)
                .await
                .unwrap()
        );
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"complete");
        tokio::fs::remove_dir_all(dir).await.unwrap();
    }

    #[tokio::test]
    async fn transfer_retries_only_transient_download_failures_and_honors_pause() {
        use grammers_mtsender::{InvocationError, RpcError};
        use std::io::{Error as IoError, ErrorKind};
        let rpc = |code| {
            InvocationError::Rpc(RpcError {
                code,
                name: "TEST".into(),
                value: None,
                caused_by: None,
            })
        };
        for code in [400, 401, 403, 420, 429] {
            assert!(!super::transient_transfer_error(&rpc(code)));
        }
        assert!(super::transient_transfer_error(&InvocationError::Io(
            IoError::other(rpc(503))
        )));
        assert!(!super::transient_transfer_error(&InvocationError::Io(
            ErrorKind::PermissionDenied.into()
        )));
        let mut state = running_state();
        state.task.task_id = -3211;
        state.task.rules.retry_limit = 1;
        let mut task = state.task.clone();
        let id = task.task_id;
        super::DOWNLOAD_TASKS.lock().await.insert(id, state);
        let tmp =
            std::env::temp_dir().join(format!("tgdown-transfer-{}-test.part", std::process::id()));
        let mut calls = 0;
        let completed = super::transfer_media(Some(&task), &tmp, || {
            calls += 1;
            std::future::ready(if calls == 1 {
                std::fs::write(&tmp, b"partial").unwrap();
                Err(InvocationError::Io(ErrorKind::ConnectionReset.into()))
            } else {
                assert!(!tmp.exists());
                Ok(())
            })
        })
        .await
        .unwrap();
        assert!(completed);
        assert_eq!(calls, 2);
        for (limit, code, expected) in [(0, 500, 1), (1, 500, 2), (3, 403, 1)] {
            task.rules.retry_limit = limit;
            let mut attempts = 0;
            let result = super::transfer_media(Some(&task), &tmp, || {
                attempts += 1;
                std::future::ready(Err(rpc(code)))
            })
            .await;
            assert!(result.is_err());
            assert_eq!(attempts, expected);
        }
        let mut attempts = 0;
        let completed = super::transfer_media(Some(&task), &tmp, || {
            attempts += 1;
            async move {
                super::DOWNLOAD_TASKS
                    .lock()
                    .await
                    .get_mut(&id)
                    .unwrap()
                    .pause_requested = true;
                Err(rpc(503))
            }
        })
        .await
        .unwrap();
        assert!(!completed);
        assert_eq!(attempts, 1);
        super::DOWNLOAD_TASKS.lock().await.remove(&id);
    }

    #[tokio::test]
    async fn queued_starts_recheck_pause_and_delete_after_admission() {
        let scheduler = super::DownloadScheduler::new(std::num::NonZeroU16::new(1));
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = tokio::sync::oneshot::channel();
        let holder = scheduler
            .schedule(-1, move |_, _| async move {
                started.send(()).unwrap();
                wait.await.unwrap();
            })
            .unwrap();
        ready.await.unwrap();
        let paused_id = -2001;
        let deleted_id = -2002;
        for id in [paused_id, deleted_id] {
            let mut state = running_state();
            state.task.task_id = id;
            state.task.status = "pending".into();
            state.running = false;
            super::DOWNLOAD_TASKS.lock().await.insert(id, state);
        }
        let first = scheduler.schedule(paused_id, super::run_task_once).unwrap();
        let second = scheduler
            .schedule(deleted_id, super::run_task_once)
            .unwrap();
        {
            let mut tasks = super::DOWNLOAD_TASKS.lock().await;
            let state = tasks.get_mut(&paused_id).unwrap();
            state.pause_requested = true;
            state.task.status = "paused".into();
            tasks.remove(&deleted_id);
        }
        release.send(()).unwrap();
        holder.await.unwrap();
        first.await.unwrap();
        second.await.unwrap();
        let mut tasks = super::DOWNLOAD_TASKS.lock().await;
        assert!(!tasks.contains_key(&deleted_id));
        let mut state = tasks.remove(&paused_id).unwrap();
        assert!(!state.running);
        assert_eq!(state.task.status, "paused");
        let pending = super::pause_transition(&state, false).unwrap();
        state.task = pending.task;
        state.pause_requested = pending.pause_requested;
        assert!(super::can_start(&state));
    }

    #[test]
    #[ignore = "local snapshot size/time probe, no network or database"]
    fn profile_monitor_snapshots() {
        let mut state = running_state();
        for size in [100, 1_000, 5_000] {
            state.records = super::Arc::new(
                (1..=size)
                    .map(|i| download_record(i, None, "video", vec![i]))
                    .collect(),
            );
            let start = std::time::Instant::now();
            for _ in 0..5 {
                std::hint::black_box(state.records.as_ref().clone());
            }
            let deep_ns = start.elapsed().as_nanos() / 5;
            let start = std::time::Instant::now();
            for _ in 0..5 {
                std::hint::black_box(state.snapshot());
            }
            let shared_ns = start.elapsed().as_nanos() / 5;
            let start = std::time::Instant::now();
            let mut bytes = 0;
            for _ in 0..5 {
                bytes = serde_json::to_string(&state.snapshot()).unwrap().len();
            }
            let snapshot_us = start.elapsed().as_micros() / 5;
            let start = std::time::Instant::now();
            for _ in 0..5 {
                state.running = true;
                state.task.status = "running".into();
                assert!(super::finish_idle_monitor(&mut state));
            }
            eprintln!(
                "records={size} JSON_bytes={bytes} deep_records_ns={deep_ns} shared_snapshot_ns={shared_ns} clone_encode_us={snapshot_us} idle_us={}",
                start.elapsed().as_micros() / 5
            );
        }
    }

    #[test]
    fn idle_monitor_preserves_pause_and_pending_delivery() {
        let mut state = running_state();
        state.task.rules.publish_mode = "forward".into();
        super::Arc::make_mut(&mut state.records).push(download_record(1, None, "video", vec![]));
        assert!(!super::finish_idle_monitor(&mut state));
        super::Arc::make_mut(&mut state.records)[0]
            .published_message_ids
            .push(10);
        super::Arc::make_mut(&mut state.records)[0].publish_in_progress = true;
        assert!(!super::finish_idle_monitor(&mut state));
        super::Arc::make_mut(&mut state.records)[0].publish_in_progress = false;
        state.pause_requested = true;
        assert!(!super::finish_idle_monitor(&mut state));
        state.pause_requested = false;
        assert!(super::finish_idle_monitor(&mut state));
        assert!(!state.running);
        assert_eq!(state.task.status, "monitoring");
        assert_eq!(state.last_scanned_message_id, Some(15));
        assert_eq!(state.records[0].published_message_ids, [10]);
    }

    #[test]
    fn partially_pending_album_keeps_context_and_first_position() {
        let mut task = filter_task();
        task.rules.publish_mode = "forward".into();
        let records = vec![
            download_record(1, Some(11), "video", vec![8]),
            download_record(2, None, "video", vec![]),
            download_record(3, Some(11), "video", vec![]),
            download_record(4, Some(12), "video", vec![9]),
        ];
        let batches = super::publish_batches(&task, &records);
        assert_eq!(batches.len(), 2);
        assert_eq!(
            batches[0].iter().map(|r| r.message_id).collect::<Vec<_>>(),
            [1, 3]
        );
        assert_eq!(batches[1][0].message_id, 2);
    }

    #[test]
    fn pause_or_checkpoint_failure_keeps_cursor_and_blocks_worker() {
        let mut state = running_state();
        let pending = super::pause_transition(&state, true).unwrap();
        assert_eq!(pending.task.status, "pausing");
        let paused = super::end_snapshot(pending, Ok(Some(31)), false);
        assert_eq!(paused.task.status, "paused");
        assert_eq!(paused.last_scanned_message_id, Some(15));
        let finished = super::end_snapshot(state.snapshot(), Ok(Some(31)), false);
        assert_eq!(finished.task.status, "monitoring");
        assert_eq!(finished.last_scanned_message_id, Some(31));
        super::apply_completion(
            &mut state,
            finished,
            Err(super::Error::Message("offline".into())),
        );
        assert_eq!(state.last_scanned_message_id, Some(15));
        assert_eq!(state.task.status, "error");
        assert!(!state.running && !super::can_start(&state));
        assert!(state.task.error.as_deref().unwrap().contains("offline"));
        let pending = super::pause_transition(&state, false).unwrap();
        assert_eq!(pending.task.status, "pending");
        assert!(!super::can_start(&state));
    }

    #[test]
    fn frozen_album_resumes_original_selection_before_new_arrivals() {
        let mut state = running_state();
        state.last_scanned_message_id = None;
        state.task.limit = 2;
        let mut items = vec![media_item(24, "first"), media_item(23, "second")];
        for item in &mut items {
            item.grouped_id = Some(789);
        }
        assert_eq!(
            super::stage_downloads(&mut state, items, Some(25), false).unwrap(),
            [0, 1]
        );
        assert_eq!(state.task.target_count, 2);
        let records = Arc::make_mut(&mut state.records);
        records[0].status = "downloaded".into();
        records[0].local_path = Some("24.mp4".into());
        state.task.downloaded_count = 1;
        records[1].status = "downloading".into();
        let paused = super::end_snapshot(
            super::pause_transition(&state, true).unwrap(),
            Ok(Some(25)),
            false,
        );
        let bytes = serde_json::to_vec(&paused).unwrap();
        let mut restored = super::restore_snapshot(serde_json::from_slice(&bytes).unwrap());
        assert_eq!(restored.pending_scan_through, Some(25));
        assert_eq!(restored.last_scanned_message_id, None);
        assert_eq!(restored.task.status, "paused");
        assert_eq!(restored.records[1].status, "pending");
        assert_eq!(restored.records[1].grouped_id, Some(789));
        assert!(super::stage_downloads(
            &mut restored,
            vec![media_item(100, "new")],
            Some(101),
            false
        )
        .is_err());
        restored.pause_requested = false;
        assert_eq!(
            super::stage_downloads(&mut restored, Vec::new(), Some(25), false).unwrap(),
            [1]
        );
        assert_eq!(restored.records.len(), 2);
        assert_eq!(restored.records[1].message_id, 23);
        assert_eq!(restored.task.downloaded_count, 1);
        let incomplete = super::end_snapshot(restored.snapshot(), Ok(Some(25)), false);
        assert_eq!(incomplete.task.status, "error");
        assert_eq!(incomplete.last_scanned_message_id, None);
        assert_eq!(incomplete.pending_scan_through, Some(25));
        Arc::make_mut(&mut restored.records)[1].status = "downloaded".into();
        let completed = super::end_snapshot(restored.snapshot(), Ok(Some(25)), false);
        super::apply_completion(&mut restored, completed, Ok(()));
        assert_eq!(restored.last_scanned_message_id, Some(25));
        assert_eq!(restored.pending_scan_through, None);
        assert_eq!(
            super::stage_downloads(
                &mut restored,
                vec![media_item(100, "new")],
                Some(101),
                false
            )
            .unwrap(),
            [2]
        );
        assert_eq!(restored.records[2].record_id, 3);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    #[ignore = "run alone with the lowmem test config and TGDOWN_DATABASE_URL=sqlite::memory:"]
    async fn sqlite_worker_resumes_frozen_files_across_failed_cursor_commit() {
        use super::TgDownloadPersistence as Storage;
        use sea_orm::ConnectionTrait;
        let databases = &crate::config::APPCOFIG.databases;
        assert!(databases.len() == 1 && databases[0].uri == "sqlite::memory:");
        let db = crate::db::DB_WRITE().await;
        assert_eq!(db.get_database_backend(), sea_orm::DbBackend::Sqlite);
        assert!(Storage::load_all().await.unwrap().is_empty());
        let mut state = running_state();
        let id = -10_000_000 - i64::from(std::process::id());
        state.task.task_id = id;
        state.task.account_id = id;
        let dir = super::source_directory(id, state.task.peer_id, None);
        assert!(!dir.exists());
        std::fs::create_dir_all(&dir).unwrap();
        let mut items = vec![media_item(21, "a"), media_item(22, "b")];
        for item in &mut items {
            item.size = Some(4);
            item.grouped_id = Some(90);
            if item.message_id == 21 {
                item.source_media = Some(super::TgMediaIdentity::Document(i64::MAX));
            }
            let folder = super::media_directory(&dir, item.source_media);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join(format!("{0}-{0}.mp4", item.message_id)),
                b"test",
            )
            .unwrap();
        }
        let replaced = super::media_directory(&dir, Some(super::TgMediaIdentity::Document(90)));
        std::fs::create_dir_all(&replaced).unwrap();
        let other = replaced.join("21-21.mp4");
        std::fs::write(&other, b"edit").unwrap();

        // Round-trip a legacy row without the new field before starting the batch.
        Storage::save_state(&state.snapshot()).await.unwrap();
        let mut state = super::restore_snapshot(Storage::load_all().await.unwrap().pop().unwrap());
        assert_eq!(state.pending_scan_through, None);
        assert_eq!(state.last_scanned_message_id, Some(15));
        super::stage_downloads(&mut state, items, Some(25), false).unwrap();
        Storage::save_state(&super::pause_transition(&state, true).unwrap())
            .await
            .unwrap();
        super::restore_tasks().await.unwrap();
        assert_eq!(
            super::task_snapshot(id).await.unwrap().task.status,
            "paused"
        );
        super::change_pause(id, false).await.unwrap();
        db.execute_unprepared(
            r#"CREATE TRIGGER stop_cursor BEFORE UPDATE ON tg_download_task_state
            WHEN instr(NEW.snapshot_json, '"status":"monitoring"') > 0
            BEGIN SELECT RAISE(ABORT, 'simulated cursor failure'); END;"#,
        )
        .await
        .unwrap();
        let scheduler = super::DownloadScheduler::new(std::num::NonZeroU16::new(1));
        scheduler
            .schedule(id, super::run_task_once)
            .unwrap()
            .await
            .unwrap();
        let stopped = super::task_snapshot(id).await.unwrap();
        assert_eq!(stopped.task.status, "error");
        assert!(stopped
            .task
            .error
            .unwrap()
            .contains("simulated cursor failure"));
        assert_eq!(stopped.last_scanned_message_id, Some(15));
        assert_eq!(stopped.pending_scan_through, Some(25));
        db.execute_unprepared("DROP TRIGGER stop_cursor")
            .await
            .unwrap();

        // Lose all in-memory changes, re-admit the durable batch and verify that
        // completed transfers are not counted twice or looked up on Telegram.
        super::DOWNLOAD_TASKS.lock().await.remove(&id);
        let durable = Storage::load_all().await.unwrap().pop().unwrap();
        assert_eq!(durable.last_scanned_message_id, Some(15));
        assert_eq!(durable.pending_scan_through, Some(25));
        assert_eq!(durable.task.deduplicated_count, 2);
        assert_eq!(
            durable.records[0].source_media,
            Some(super::TgMediaIdentity::Document(i64::MAX))
        );
        let missing = durable.records[0].local_path.clone().unwrap();
        assert_eq!(std::fs::read(&missing).unwrap(), b"test");
        std::fs::remove_file(&missing).unwrap();
        let restored = super::restore_snapshot(durable);
        assert!(super::can_start(&restored));
        super::DOWNLOAD_TASKS.lock().await.insert(id, restored);
        for bytes in [b"bad".as_slice(), b"test".as_slice()] {
            scheduler
                .schedule(id, super::run_task_once)
                .unwrap()
                .await
                .unwrap();
            let blocked = Storage::load_all().await.unwrap().pop().unwrap();
            assert_eq!(blocked.last_scanned_message_id, Some(15));
            assert_eq!(blocked.pending_scan_through, Some(25));
            assert_eq!(blocked.task.status, "error");
            assert!(blocked.task.error.as_deref().unwrap().contains("21"));
            assert_eq!(std::fs::read(&other).unwrap(), b"edit");
            std::fs::write(&missing, bytes).unwrap();
            super::change_pause(id, false).await.unwrap();
        }
        scheduler
            .schedule(id, super::run_task_once)
            .unwrap()
            .await
            .unwrap();
        let finished = Storage::load_all().await.unwrap().pop().unwrap();
        assert_eq!(finished.last_scanned_message_id, Some(25));
        assert_eq!(finished.pending_scan_through, None);
        assert_eq!(finished.task.status, "monitoring");
        assert_eq!(finished.task.target_count, 2);
        assert_eq!(finished.task.deduplicated_count, 2);
        assert_eq!(finished.records.len(), 2);
        super::delete_task_impl(id).await.unwrap();
        assert!(Storage::load_all().await.unwrap().is_empty());
        for record in finished.records.iter() {
            let path = record.local_path.as_ref().unwrap();
            assert_eq!(std::fs::read(path).unwrap(), b"test");
            std::fs::remove_file(path).unwrap();
        }
        assert_eq!(std::fs::read(&other).unwrap(), b"edit");
        std::fs::remove_file(other).unwrap();
        std::fs::remove_dir(replaced).unwrap();
        std::fs::remove_dir(std::path::Path::new(&missing).parent().unwrap()).unwrap();
        std::fs::remove_dir(dir.join("media")).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        std::fs::remove_dir(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn failed_checkpoint_or_transfer_never_abandons_the_frozen_batch() {
        let mut state = running_state();
        assert!(
            super::stage_downloads(&mut state, vec![media_item(16, "test")], None, false).is_err()
        );
        assert!(state.records.is_empty());
        super::stage_downloads(&mut state, vec![media_item(16, "test")], Some(18), false).unwrap();
        assert!(!super::finish_idle_monitor(&mut state));
        Arc::make_mut(&mut state.records)[0].status = "failed".into();
        let failed = super::end_snapshot(
            state.snapshot(),
            Err(super::Error::Message("offline".into())),
            false,
        );
        assert_eq!(failed.last_scanned_message_id, Some(15));
        assert_eq!(failed.pending_scan_through, Some(18));
        let mut restored = super::restore_snapshot(failed);
        assert_eq!(restored.task.status, "error");
        assert_eq!(
            super::stage_downloads(&mut restored, Vec::new(), Some(18), false).unwrap(),
            [0]
        );
        Arc::make_mut(&mut restored.records)[0].status = "skipped".into();
        let finished = super::end_snapshot(restored.snapshot(), Ok(Some(18)), false);
        super::apply_completion(
            &mut restored,
            finished,
            Err(super::Error::Message("storage offline".into())),
        );
        assert_eq!(restored.last_scanned_message_id, Some(15));
        assert_eq!(restored.pending_scan_through, Some(18));
        assert_eq!(restored.task.status, "error");
        assert!(
            super::stage_downloads(&mut restored, Vec::new(), Some(18), false)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn unsafe_monitor_destinations_are_blocked_before_staging_and_after_restart() {
        for mode in ["individual", "album", "cover_reply", "none"] {
            let mut state = running_state();
            state.task.status = "monitoring".into();
            state.task.rules.publish_mode = mode.into();
            let source = state.task.peer_id.to_string();
            if mode == "none" {
                state.task.rules.preview_enabled = true;
                state.task.rules.preview_target_chat_id = Some(source.clone());
            } else {
                state.task.target_chat_id = Some(source.clone());
            }
            assert!(super::check_monitor_destinations(&state.task).is_err());
            assert!(super::stage_downloads(
                &mut state,
                vec![media_item(16, "copy")],
                Some(16),
                false
            )
            .is_err());
            assert!(state.records.is_empty());
            let restored = super::restore_snapshot(state.snapshot());
            assert!(!super::can_start(&restored));
            assert_eq!(restored.task.status, "error");
            assert!(restored.task.error.as_ref().unwrap().contains("来源会话"));
            assert!(super::pause_transition(&restored, false).is_err());
            state.task.monitor = false;
            super::check_monitor_destinations(&state.task).unwrap();
            state.task.monitor = true;
            state.task.target_chat_id = Some((state.task.peer_id - 1).to_string());
            state.task.rules.preview_target_chat_id = state.task.target_chat_id.clone();
            super::stage_downloads(&mut state, vec![media_item(16, "new")], Some(16), false)
                .unwrap();
            assert_eq!(state.records[0].message_id, 16);
        }
    }

    #[test]
    fn monitored_forward_skips_its_own_receipts_only_in_the_destination_chat() {
        let mut state = running_state();
        state.task.rules.publish_mode = "forward".into();
        state.task.target_chat_id = Some(state.task.peer_id.to_string());
        state.records = Arc::new(vec![download_record(12, None, "message", vec![16])]);
        state.record_positions.insert(12, 0);
        state.next_record_id = 2;
        state.task.target_count = 1;
        let mut other = super::restore_snapshot(state.snapshot());
        other.task.target_chat_id = Some((state.task.peer_id - 1).to_string());
        let items = vec![media_item(16, "copy"), media_item(17, "new")];
        super::stage_downloads(&mut other, items.clone(), Some(17), false).unwrap();
        assert_eq!(other.task.target_count, 3);

        super::stage_downloads(&mut state, items, Some(17), false).unwrap();
        assert_eq!(state.task.target_count, 2);
        assert_eq!(state.records[1].message_id, 17);
        assert_eq!(state.pending_scan_through, Some(17));
    }

    #[test]
    fn restricted_album_uses_file_downloads_without_changing_the_next_post() {
        let mut state = running_state();
        state.task.rules.publish_mode = "forward".into();
        state.task.rules.group_mode = "auto".into();
        let mut group = vec![media_item(16, "a"), media_item(17, "b")];
        for item in &mut group {
            item.grouped_id = Some(889);
        }
        group[1].direct_forward_restricted = true;
        let mut selected = Vec::new();
        super::append_scan_group(&state.task, &mut selected, group, None).unwrap();
        super::append_scan_group(&state.task, &mut selected, vec![media_item(18, "c")], None)
            .unwrap();
        assert_eq!(
            super::stage_downloads(&mut state, selected, Some(18), false).unwrap(),
            [0, 1]
        );
        let plans = super::plan_batches(&state.task, &state.records);
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].downloads, [0, 1]);
        assert_eq!(plans[0].members, [0, 1]);
        assert_eq!(plans[1].members, [2]);
        assert!(plans[1].downloads.is_empty());
        assert!(!state.records[2].forward_via_upload);
        assert_eq!(state.records[0].status, "pending");
    }

    #[test]
    fn relay_two_albums_resume_only_unfinished_files_and_keep_confirmed_receipts() {
        let mut state = running_state();
        state.task.rules.publish_mode = "forward".into();
        state.task.rules.group_mode = "auto".into();
        let items = (0..10)
            .map(|i| {
                let mut video = media_item(16 + i, "caption");
                video.direct_forward_restricted = true;
                video.grouped_id = Some(if i < 5 { 990 } else { 991 });
                video
            })
            .collect();
        assert_eq!(
            super::stage_downloads(&mut state, items, Some(25), true)
                .unwrap()
                .len(),
            10
        );
        let plans = super::plan_batches(&state.task, &state.records);
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].downloads, [0, 1, 2, 3, 4]);
        assert_eq!(plans[1].downloads, [5, 6, 7, 8, 9]);
        let records = Arc::make_mut(&mut state.records);
        for (i, record) in records[..5].iter_mut().enumerate() {
            record.status = "downloaded".into();
            record.published_message_ids = vec![100 + i as i32];
        }
        records[5].status = "downloaded".into();
        records[6].status = "failed".into();
        let mut restored = super::restore_snapshot(state.snapshot());
        assert_eq!(restored.pending_scan_through, Some(25));
        assert_eq!(restored.last_scanned_message_id, Some(15));
        let plans = super::plan_batches(&restored.task, &restored.records);
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].members, [5, 6, 7, 8, 9]);
        assert_eq!(plans[0].downloads, [6, 7, 8, 9]);
        assert!(super::verify_batch_files(&restored.snapshot(), 25).is_err());
        restored.task.rules.group_mode = "message".into();
        let plans = super::plan_batches(&restored.task, &restored.records);
        assert_eq!(plans.len(), 5);
        assert!(plans[0].downloads.is_empty());
        assert_eq!(plans[1].downloads, [6]);
        assert_eq!(restored.records[4].published_message_ids, [104]);
    }

    #[test]
    fn retry_after_saved_forward_receipts_only_plans_cleanup_and_the_next_album() {
        let mut snapshot = running_state().snapshot();
        snapshot.task.status = "error".into();
        snapshot.task.rules.publish_mode = "forward".into();
        snapshot.task.rules.group_mode = "auto".into();
        snapshot.task.error = Some(super::INCOMPLETE_DELIVERY.into());
        snapshot.pending_scan_through = Some(25);
        let dir = super::source_directory(
            snapshot.task.account_id,
            snapshot.task.peer_id,
            Some(snapshot.task.task_id),
        );
        snapshot.records = Arc::new(
            (16..26)
                .map(|id| {
                    let mut r =
                        download_record(id, Some(if id < 21 { 91 } else { 92 }), "video", vec![]);
                    r.forward_via_upload = true;
                    if id < 21 {
                        r.published_message_ids.push(100 + id);
                        r.local_path = Some(super::record_path(&dir, &r).display().to_string());
                    } else {
                        r.status = "pending".into();
                        r.local_path = None;
                    }
                    r
                })
                .collect(),
        );
        let state = super::restore_snapshot(snapshot.clone());
        assert!(!super::can_start(&state));
        assert_eq!(state.task.status, "error");
        assert!(state.task.error.as_deref().unwrap().contains("跳过已确认"));
        let retry = super::pause_transition(&state, false).unwrap();
        assert_eq!(retry.records, snapshot.records);
        assert_eq!(retry.pending_scan_through, Some(25));
        let plans = super::plan_batches(&retry.task, &retry.records);
        assert_eq!(plans.len(), 2);
        assert!(plans[0].downloads.is_empty());
        assert!(plans[0]
            .members
            .iter()
            .all(|&i| !super::needs_primary(&retry.records[i], &retry.task.rules)));
        assert_eq!(plans[1].downloads, [5, 6, 7, 8, 9]);
        for kind in 0..5 {
            let mut bad = snapshot.clone();
            let first = &mut Arc::make_mut(&mut bad.records)[0];
            match kind {
                0 => first.publish_in_progress = true,
                1 => first.published_message_ids.clear(),
                2 => first.published_message_ids = vec![117],
                3 => first.published_message_ids = vec![0],
                _ => first.error = Some("uncertain".into()),
            }
            let state = super::restore_snapshot(bad);
            assert!(!super::can_start(&state));
            assert!(!state.task.error.as_deref().unwrap().contains("跳过已确认"));
        }
    }

    #[test]
    fn failed_pre_scan_protection_check_can_retry_but_does_not_auto_send() {
        let mut snapshot = running_state().snapshot();
        snapshot.task.rules.publish_mode = "forward".into();
        snapshot.task.status = "error".into();
        snapshot.task.error =
            Some("来源群或消息已开启内容保护，不能转发或下载。请联系来源管理员确认权限。".into());
        snapshot.last_scanned_message_id = None;
        let restored = super::restore_snapshot(snapshot.clone());
        assert!(!super::can_start(&restored));
        assert!(restored.task.error.as_deref().unwrap().contains("重试"));
        let retry = super::pause_transition(&restored, false).unwrap();
        assert_eq!(retry.task.status, "pending");
        assert!(retry.task.error.is_none());
        assert!(retry.last_scanned_message_id.is_none());
        assert!(retry.records.is_empty());
        snapshot.task.error = Some("实际文件下载失败".into());
        let restored = super::restore_snapshot(snapshot);
        assert_eq!(restored.task.error.as_deref(), Some("实际文件下载失败"));
    }

    #[test]
    fn forward_upload_stages_only_media_and_preserves_the_route_on_resume() {
        let mut state = running_state();
        state.task.rules.publish_mode = "forward".into();
        let video = media_item(16, "original");
        let mut text = media_item(17, "text");
        text.media_type = "message".into();
        assert_eq!(
            super::stage_downloads(&mut state, vec![video, text], Some(17), true).unwrap(),
            [0]
        );
        assert_eq!(state.task.target_count, 2);
        assert_eq!(state.task.downloaded_count, 1);
        assert_eq!(state.records[0].status, "pending");
        assert_eq!(state.records[1].status, "downloaded");
        let json = serde_json::to_value(state.snapshot()).unwrap();
        assert_eq!(json["records"][0]["forward_via_upload"], true);
        assert!(json["records"][1].get("forward_via_upload").is_none());
        let mut restored = super::restore_snapshot(serde_json::from_value(json).unwrap());
        assert!(restored.records[0].forward_via_upload);
        assert!(!restored.records[1].forward_via_upload);
        assert_eq!(
            super::stage_downloads(&mut restored, Vec::new(), Some(17), false).unwrap(),
            [0]
        );
        assert_eq!(restored.task.downloaded_count, 1);
        assert_eq!(restored.last_scanned_message_id, Some(15));
        let mut changed = restored.records[0].clone();
        changed.forward_via_upload = false;
        assert!(super::merge_batch(&mut restored, &[changed], &[]).is_err());
        let upload = &mut Arc::make_mut(&mut restored.records)[0];
        upload.status = "downloaded".into();
        assert!(super::verify_batch_files(&restored.snapshot(), 17).is_err());
        let upload = &mut Arc::make_mut(&mut restored.records)[0];
        upload.published_message_ids.push(931);
        upload.publish_in_progress = true;
        assert!(super::verify_batch_files(&restored.snapshot(), 17).is_err());
        Arc::make_mut(&mut restored.records)[0].publish_in_progress = false;
        assert!(super::verify_batch_files(&restored.snapshot(), 17).is_ok());
        let batches = super::publish_batches(&restored.task, &restored.records);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0][0].message_id, 17);
    }

    #[test]
    fn staged_forward_counts_once_and_restarts_with_outstanding_receipts_only() {
        let mut state = running_state();
        state.task.rules.publish_mode = "forward".into();
        let items = vec![
            media_item(16, "a"),
            media_item(16, "a"),
            media_item(17, "b"),
        ];
        assert!(super::stage_downloads(&mut state, items, Some(17), false)
            .unwrap()
            .is_empty());
        assert_eq!(state.task.target_count, 2);
        assert_eq!(state.task.downloaded_count, 2);
        Arc::make_mut(&mut state.records)[0]
            .published_message_ids
            .push(999);
        let mut recovered = super::restore_snapshot(state.snapshot());
        assert_eq!(recovered.task.status, "error");
        assert!(recovered
            .task
            .error
            .as_deref()
            .unwrap()
            .contains("转发目标"));
        assert!(!super::can_start(&recovered));
        assert!(
            super::stage_downloads(&mut recovered, Vec::new(), Some(17), false)
                .unwrap()
                .is_empty()
        );
        assert_eq!(recovered.task.downloaded_count, 2);
        let remaining = super::publish_batches(&recovered.task, &recovered.records);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0][0].message_id, 17);
        assert_eq!(recovered.records[0].published_message_ids, [999]);
    }

    #[test]
    fn old_empty_monitor_snapshots_only_seed_after_a_completed_scan() {
        let mut state = running_state();
        state.last_scanned_message_id = None;
        for status in ["pending", "paused", "error", "monitoring"] {
            state.task.status = status.into();
            let data = serde_json::to_value(state.snapshot()).unwrap();
            assert!(data.get("pending_scan_through").is_none());
            let restored = super::restore_snapshot(serde_json::from_value(data).unwrap());
            assert_eq!(
                restored.last_scanned_message_id,
                (status == "monitoring").then_some(0)
            );
        }
    }

    #[test]
    fn empty_history_then_monitor_switches_to_incremental_without_skipping_a_burst() {
        let mut state = running_state();
        state.task.rules.download_mode = "both".into();
        state.task.limit = 2;
        state.last_scanned_message_id = None;
        let empty = super::end_snapshot(state.snapshot(), Ok(None), false);
        super::apply_completion(&mut state, empty, Ok(()));
        assert_eq!(state.task.status, "monitoring");
        assert_eq!(state.last_scanned_message_id, Some(0));
        let next = super::end_snapshot(state.snapshot(), Ok(Some(200)), false);
        super::apply_completion(&mut state, next, Ok(()));
        let quiet = super::end_snapshot(state.snapshot(), Ok(None), false);
        assert_eq!(quiet.last_scanned_message_id, Some(200));

        state.last_scanned_message_id = None;
        state.pause_requested = true;
        let interrupted = super::end_snapshot(state.snapshot(), Ok(None), false);
        assert_eq!(interrupted.last_scanned_message_id, None);
        state.pause_requested = false;
        state.task.monitor = false;
        let history = super::end_snapshot(state.snapshot(), Ok(None), false);
        assert_eq!(history.last_scanned_message_id, None);
        assert_eq!(history.task.status, "completed");
    }

    #[test]
    fn empty_dialog_advances_on_first_message_and_date_only_applies_in_date_mode() {
        let mut state = running_state();
        let seed = super::end_snapshot(state.snapshot(), Ok(super::seed_cursor(None)), true);
        super::apply_completion(&mut state, seed, Ok(()));
        assert_eq!(state.last_scanned_message_id, Some(0));
        assert!(super::can_start(&state));
        let first = super::end_snapshot(state.snapshot(), Ok(Some(1)), false);
        assert_eq!(first.last_scanned_message_id, Some(1));
        state.task.rules.backfill_date = Some("1970-01-02".into());
        assert_eq!(super::backfill_timestamp(&state.task.rules).unwrap(), None);
        state.task.rules.backfill_mode = "date".into();
        assert_eq!(
            super::backfill_timestamp(&state.task.rules).unwrap(),
            Some(86400)
        );
    }

    #[test]
    fn restored_batches_include_preview_only_and_honor_message_group_mode() {
        let mut task = filter_task();
        let mut records = vec![
            download_record(1, Some(11), "video", vec![]),
            download_record(2, Some(11), "video", vec![]),
        ];
        task.rules.preview_enabled = true;
        assert_eq!(super::publish_batches(&task, &records).len(), 1);
        task.rules.group_mode = "message".into();
        assert_eq!(super::publish_batches(&task, &records).len(), 2);
        records[0].preview_published = true;
        let batches = super::publish_batches(&task, &records);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0][0].message_id, 2);
        records[1].preview_published = true;
        assert!(super::publish_batches(&task, &records).is_empty());
        task.rules.publish_mode = "forward".into();
        assert!(task.rules.validate_rules().is_err());
    }

    #[test]
    fn deduplication_requires_a_regular_complete_file() {
        let path = std::env::temp_dir().join(format!("tgdown-length-{}", std::process::id()));
        assert!(!super::file_complete(&std::env::temp_dir(), None));
        std::fs::write(&path, b"").unwrap();
        assert!(!super::file_complete(&path, None));
        std::fs::write(&path, b"123").unwrap();
        assert!(!super::file_complete(&path, Some(4)));
        assert!(super::file_complete(&path, Some(3)));
        std::fs::remove_file(&path).unwrap();
        assert!(!super::file_complete(&path, Some(3)));
    }

    #[tokio::test]
    async fn cleanup_preserves_unselected_and_legacy_cover_files_without_requeue() {
        struct Save;
        impl super::Journal for Save {
            async fn begin(
                &self,
                _: &[TgDownloadRecord],
                _: &[i32],
                _: u16,
            ) -> super::Result<bool> {
                unreachable!()
            }
            async fn confirm(&self, _: &[TgDownloadRecord]) -> super::Result<()> {
                Ok(())
            }
        }
        let mut task = filter_task();
        task.task_id = -i64::from(std::process::id()) - 1;
        task.account_id = task.task_id;
        task.rules.publish_mode = "cover_reply".into();
        task.rules.cleanup_local_files = true;
        let dir = super::source_directory(task.account_id, task.peer_id, Some(task.task_id));
        std::fs::create_dir_all(&dir).unwrap();
        let mut records = vec![
            download_record(1, Some(42), "image", vec![100]),
            download_record(2, Some(42), "image", vec![]),
            download_record(3, Some(42), "image", vec![100]),
            download_record(4, Some(42), "file", vec![100]),
        ];
        for record in &mut records {
            let path = dir.join(format!(
                "{}-{}",
                record.message_id, record.original_file_name
            ));
            std::fs::write(&path, b"original").unwrap();
            record.local_path = Some(path.display().to_string());
            record.cover_published = true;
            record.publish_root_message_id = Some(100);
        }
        records[0].cover_image_confirmed = true;
        super::cleanup_batch(&task, &mut records, &Save)
            .await
            .unwrap();
        assert!(!dir.join("1-1.bin").exists());
        for id in 2..=4 {
            let path = dir.join(format!("{id}-{id}.bin"));
            assert_eq!(std::fs::read(&path).unwrap(), b"original");
            std::fs::remove_file(path).unwrap();
        }
        assert!(super::publish_batches(&task, &records).is_empty());
        for path in dir.ancestors().take(4) {
            let _ = std::fs::remove_dir(path);
        }
    }

    #[test]
    fn only_a_task_owned_video_has_a_deletable_cover() {
        let task = filter_task();
        let mut record = download_record(104, None, "video", vec![401]);
        record.source_media = Some(super::TgMediaIdentity::Document(26));
        let base = super::source_directory(task.account_id, task.peer_id, Some(task.task_id));
        let source = super::record_path(&base, &record);
        record.local_path = Some(source.to_string_lossy().into_owned());
        let cover = super::video_cover_path(&source, task.task_id, record.message_id);
        assert_ne!(
            cover,
            super::video_cover_path(&source, task.task_id + 1, record.message_id)
        );
        assert_ne!(
            cover,
            super::video_cover_path(&source, task.task_id, record.message_id + 1)
        );
        assert_eq!(
            super::owned_paths(&task, &record).collect::<Vec<_>>(),
            [source, cover]
        );
        record.local_path = Some("/shared/104.bin".into());
        assert!(super::owned_paths(&task, &record).next().is_none());
    }

    #[tokio::test]
    async fn unfinished_preview_preserves_original_and_processed_copy_across_restart() {
        #[derive(Default)]
        struct Save(std::sync::Mutex<Vec<Vec<TgDownloadRecord>>>);
        impl super::Journal for Save {
            async fn begin(
                &self,
                _: &[TgDownloadRecord],
                _: &[i32],
                _: u16,
            ) -> super::Result<bool> {
                unreachable!()
            }
            async fn confirm(&self, records: &[TgDownloadRecord]) -> super::Result<()> {
                self.0.lock().unwrap().push(records.to_vec());
                Ok(())
            }
        }
        let mut task = filter_task();
        task.task_id = -i64::from(std::process::id()) - 2;
        task.account_id = task.task_id;
        task.rules.publish_mode = "individual".into();
        task.rules.cleanup_local_files = true;
        task.rules.preview_enabled = true;
        task.rules.preview_frame_count = 12;
        let dir = super::source_directory(task.account_id, task.peer_id, Some(task.task_id));
        let mut video = download_record(7, None, "video", vec![501]);
        video.source_media = Some(super::TgMediaIdentity::Document(177));
        video.publish_root_message_id = Some(501);
        video.preview_root_message_id = Some(502);
        video.preview_frames_sent = 10;
        let source = super::record_path(&dir, &video);
        let processed = source
            .parent()
            .unwrap()
            .join("processed")
            .join(format!("{}", task.task_id))
            .join(format!("{}", video.message_id))
            .join("video.mp4");
        std::fs::create_dir_all(processed.parent().unwrap()).unwrap();
        std::fs::write(&source, b"original video").unwrap();
        std::fs::write(&processed, b"processed copy").unwrap();
        video.local_path = Some(format!("{}", source.display()));
        video.processed_path = Some(format!("{}", processed.display()));
        let snapshot = serde_json::to_vec(&[video]).unwrap();
        let mut restored: Vec<TgDownloadRecord> = serde_json::from_slice(&snapshot).unwrap();
        let journal = Save::default();
        assert!(super::cleanup_batch(&task, &mut restored, &journal)
            .await
            .is_err());
        assert!(journal.0.lock().unwrap().is_empty());
        assert_eq!(serde_json::to_vec(&restored).unwrap(), snapshot);
        assert_eq!(std::fs::read(&source).unwrap(), b"original video");
        assert_eq!(std::fs::read(&processed).unwrap(), b"processed copy");

        restored[0].preview_frames_sent = 12;
        restored[0].preview_published = true;
        super::cleanup_batch(&task, &mut restored, &journal)
            .await
            .unwrap();
        let saved = journal.0.lock().unwrap();
        assert_eq!(saved.len(), 2);
        let before = &saved[0][0];
        assert!(before.local_path.is_some() && before.processed_path.is_some());
        assert!(before.preview_published);
        assert_eq!(before.preview_frames_sent, 12);
        assert_eq!(before.preview_root_message_id, Some(502));
        assert_eq!(before.published_message_ids, [501]);
        let after = &saved[1][0];
        assert!(after.local_path.is_none() && after.processed_path.is_none());
        assert!(!source.exists() && !processed.exists());
        for path in processed.ancestors().skip(1).take(9) {
            let _ = std::fs::remove_dir(path);
        }
    }

    #[tokio::test]
    async fn cleanup_requires_durable_receipts_and_ignores_unowned_files() {
        struct Save(bool);
        impl super::Journal for Save {
            async fn begin(
                &self,
                _: &[TgDownloadRecord],
                _: &[i32],
                _: u16,
            ) -> super::Result<bool> {
                unreachable!()
            }
            async fn confirm(&self, _: &[TgDownloadRecord]) -> super::Result<()> {
                if self.0 {
                    Ok(())
                } else {
                    Err(super::Error::Message("database offline".into()))
                }
            }
        }
        let mut task = filter_task();
        task.task_id = -(std::process::id() as i64);
        task.account_id = task.task_id;
        task.rules.publish_mode = "album".into();
        task.rules.cleanup_local_files = true;
        let dir = super::source_directory(task.account_id, task.peer_id, Some(task.task_id));
        let source = dir.join("1-1.bin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&source, b"original").unwrap();
        let mut records = vec![
            download_record(1, Some(42), "video", vec![10]),
            download_record(2, Some(42), "video", vec![]),
        ];
        records[0].local_path = Some(source.to_string_lossy().into_owned());
        assert!(super::cleanup_batch(&task, &mut records, &Save(true))
            .await
            .is_err());
        assert!(source.is_file());
        records[1].published_message_ids.push(11);
        assert!(super::cleanup_batch(&task, &mut records, &Save(false))
            .await
            .is_err());
        assert_eq!(std::fs::read(&source).unwrap(), b"original");
        task.rules.preview_enabled = true;
        assert!(super::cleanup_batch(&task, &mut records, &Save(true))
            .await
            .is_err());
        assert!(source.is_file());
        task.rules.preview_enabled = false;
        super::cleanup_batch(&task, &mut records, &Save(true))
            .await
            .unwrap();
        assert!(!source.exists());
        assert!(records[0].local_path.is_none());
        assert!(records[1].local_path.is_some());
        for path in dir.ancestors().take(4) {
            let _ = std::fs::remove_dir(path);
        }
    }
}
