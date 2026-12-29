//! Transfer budgets, byte progress and recoverable file downloads.

use crate::common::error::{Error, Result};
pub(super) use crate::model::tg::args::atg_download::TgFilePhase as Phase;
use crate::model::tg::args::atg_download::{TgFileProgress, TgTransferProgress};
use futures::{stream, StreamExt};
use grammers_client::{media::Downloadable, Client};
use grammers_mtsender::InvocationError;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex, Weak,
};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncSeekExt, AsyncWriteExt, ReadBuf};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

const CHUNK_SIZE: usize = 512 * 1024;
const DEFAULT_CHUNK_WORKERS: usize = 8;
const MAX_CHUNK_WORKERS: usize = 16;
const CHECKPOINT_INTERVAL: usize = 8;

fn configured_limit(key: &str, default: usize, maximum: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| (1..=maximum).contains(value))
        .unwrap_or(default)
}

// Explicit environment settings may lower a host ceiling, never raise it.
fn capped(requested: usize, ceiling: Option<std::num::NonZeroU8>) -> usize {
    ceiling.map_or(requested, |n| requested.min(usize::from(n.get())))
}

pub fn download_concurrency() -> usize {
    capped(
        configured_limit("TGDOWN_DOWNLOAD_CONCURRENCY", 2, 8),
        crate::config::APPCOFIG.workers.tg_max_files_per_task,
    )
}

pub(super) fn upload_chunk_concurrency() -> usize {
    let limit = capped(
        configured_limit("TGDOWN_UPLOAD_CHUNK_CONCURRENCY", 8, MAX_CHUNK_WORKERS),
        crate::config::APPCOFIG.workers.tg_max_chunks_per_file,
    );
    if crate::config::APPCOFIG.workers.tg_sequential_downloads {
        // Retain grammers' previous memory bound on low-memory deployments.
        limit.min(4)
    } else {
        limit
    }
}

// Bound the number of outstanding reads for *one* file, independently of
// the file and account limits. Keep the existing 512 KiB checkpoint offsets.
fn chunk_concurrency(size: u64, threads: Option<u8>) -> usize {
    let workers = &crate::config::APPCOFIG.workers;
    download_chunk_workers(
        size,
        threads,
        configured_limit(
            "TGDOWN_DOWNLOAD_CHUNK_CONCURRENCY",
            DEFAULT_CHUNK_WORKERS,
            MAX_CHUNK_WORKERS,
        ),
        workers
            .tg_max_download_chunks_per_file
            .or(workers.tg_max_chunks_per_file),
    )
}

fn download_chunk_workers(
    size: u64,
    threads: Option<u8>,
    fallback: usize,
    ceiling: Option<std::num::NonZeroU8>,
) -> usize {
    chunk_workers(size, capped(threads.map_or(fallback, usize::from), ceiling))
}

fn chunk_workers(size: u64, limit: usize) -> usize {
    const MIB: u64 = 1024 * 1024;
    let cap = if size <= 2 * MIB {
        1
    } else if size <= 10 * MIB {
        4
    } else {
        MAX_CHUNK_WORKERS
    };
    limit.clamp(1, cap)
}

struct TransferBudget {
    global: Arc<Semaphore>,
    per_account_limit: usize,
    accounts: Mutex<HashMap<i64, Weak<Semaphore>>>,
}

impl TransferBudget {
    fn new(global: usize, per_account: usize) -> Self {
        Self {
            global: Arc::new(Semaphore::new(global)),
            per_account_limit: per_account.min(global),
            accounts: Mutex::new(HashMap::new()),
        }
    }

    async fn acquire(&self, account_id: i64) -> Result<TransferPermit> {
        let account = {
            let mut accounts = self
                .accounts
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            accounts.retain(|_, value| value.strong_count() > 0);
            let existing = accounts.get(&account_id).and_then(Weak::upgrade);
            existing.unwrap_or_else(|| {
                let semaphore = Arc::new(Semaphore::new(self.per_account_limit));
                accounts.insert(account_id, Arc::downgrade(&semaphore));
                semaphore
            })
        };
        // Queued work for one account cannot occupy the global transfer slots.
        let account = account
            .acquire_owned()
            .await
            .map_err(|_| Error::Message("账号传输队列已关闭".into()))?;
        let global = self
            .global
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::Message("全局传输队列已关闭".into()))?;
        Ok(TransferPermit {
            _account: account,
            _global: global,
        })
    }
}

static BUDGET: Lazy<TransferBudget> = Lazy::new(|| {
    TransferBudget::new(
        capped(
            configured_limit("TGDOWN_TRANSFER_GLOBAL_LIMIT", 4, 32),
            crate::config::APPCOFIG.workers.tg_max_concurrent_transfers,
        ),
        configured_limit("TGDOWN_TRANSFER_ACCOUNT_LIMIT", 2, 8),
    )
});

pub struct TransferPermit {
    _account: OwnedSemaphorePermit,
    _global: OwnedSemaphorePermit,
}

pub async fn acquire(account_id: i64) -> Result<TransferPermit> {
    BUDGET.acquire(account_id).await
}

tokio::task_local! { static TASK_ID: i64; }
tokio::task_local! { static PRIMARY_UPLOAD: (); }

// Record the purpose when the meter is created. An HTTP body reader may run
// outside this task, and an album retains its scopes until the final receipt.
pub(super) async fn primary_upload<F: Future>(future: F) -> F::Output {
    PRIMARY_UPLOAD.scope((), future).await
}

pub async fn in_task<F: Future>(task_id: i64, future: F) -> F::Output {
    TASK_ID.scope(task_id, future).await
}

struct Operation {
    task_id: i64,
    message_id: i32,
    phase: Phase,
    primary_upload: bool,
    total: Option<u64>,
    meter: Mutex<ByteMeter>,
}

const RATE_WINDOW: Duration = Duration::from_secs(5);
const BUCKET: Duration = Duration::from_millis(250);

#[derive(Default)]
struct ByteMeter {
    media_percent: Option<u8>,
    bytes: u64,
    start: Option<Instant>,
    recent: VecDeque<(Instant, u64)>,
}

impl ByteMeter {
    // At most twenty buckets per active file, independent of duration or
    // read chunk size. Resume offsets never enter the speed numerator.
    fn add(&mut self, now: Instant, bytes: u64) {
        if bytes == 0 {
            return;
        }
        self.bytes = self.bytes.saturating_add(bytes);
        while self
            .recent
            .front()
            .is_some_and(|(t, _)| now.saturating_duration_since(*t) >= RATE_WINDOW)
        {
            self.recent.pop_front();
        }
        match self.recent.back_mut() {
            Some((t, n)) if now.saturating_duration_since(*t) < BUCKET => {
                *n = n.saturating_add(bytes)
            }
            _ => self.recent.push_back((now, bytes)),
        }
    }

    fn recent_bytes(&self, now: Instant) -> u64 {
        self.recent
            .iter()
            .filter(|(t, _)| now.saturating_duration_since(*t) < RATE_WINDOW)
            .map(|(_, n)| *n)
            .sum()
    }
}

impl Operation {
    fn meter(&self) -> std::sync::MutexGuard<'_, ByteMeter> {
        self.meter.lock().unwrap_or_else(|e| e.into_inner())
    }
}

static NEXT_OPERATION: AtomicU64 = AtomicU64::new(1);
static OPERATIONS: Lazy<Mutex<HashMap<u64, Weak<Operation>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

pub struct TransferScope {
    id: u64,
    operation: Arc<Operation>,
}

#[derive(Clone)]
pub struct ProgressHandle {
    operation: Arc<Operation>,
}

impl TransferScope {
    pub(super) fn new(task_id: i64, message_id: i32, phase: Phase, total: Option<u64>) -> Self {
        let id = NEXT_OPERATION.fetch_add(1, Ordering::Relaxed);
        let operation = Arc::new(Operation {
            task_id,
            message_id,
            phase,
            primary_upload: phase == Phase::Uploading && PRIMARY_UPLOAD.try_with(|_| ()).is_ok(),
            total,
            meter: Mutex::default(),
        });
        OPERATIONS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(id, Arc::downgrade(&operation));
        Self { id, operation }
    }

    pub(super) fn media_time(&self, position_us: u64, duration: Duration) {
        self.media_progress(position_us.into(), duration.as_micros());
    }

    pub(super) fn frames_ready(&self, ready: usize, total: usize) {
        self.media_progress(ready as u128, total as u128);
    }

    // Timestamps and frame counts never contribute to network traffic. Reserve
    // 100% for confirmed completion, including validation and the final rename.
    fn media_progress(&self, done: u128, total: u128) {
        if let Some(percent) = (done * 100).checked_div(total) {
            let mut meter = self.operation.meter();
            meter.media_percent = meter.media_percent.max(Some(percent.min(99) as u8));
        }
    }

    pub fn start(&self) {
        self.operation.meter().start = Some(Instant::now());
    }

    pub fn handle(&self) -> ProgressHandle {
        ProgressHandle {
            operation: self.operation.clone(),
        }
    }
}

impl Drop for TransferScope {
    fn drop(&mut self) {
        OPERATIONS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.id);
    }
}

impl ProgressHandle {
    pub fn add(&self, bytes: u64) {
        self.operation.meter().add(Instant::now(), bytes);
    }
    pub fn reset(&self) {
        self.resume(0);
    }
    fn resume(&self, bytes: u64) {
        let mut meter = self.operation.meter();
        meter.bytes = bytes;
        meter.recent.clear();
        if meter.start.is_some() {
            meter.start = Some(Instant::now());
        }
    }
}

pub(super) fn current_scope(
    message_id: i32,
    phase: Phase,
    total: Option<u64>,
) -> Option<TransferScope> {
    TASK_ID
        .try_with(|task_id| TransferScope::new(*task_id, message_id, phase, total))
        .ok()
}

pub(super) fn processing(message_id: i32, phase: Phase) -> Option<TransferScope> {
    let scope = current_scope(message_id, phase, None)?;
    scope.start();
    Some(scope)
}

pub fn progress(task_id: i64) -> Option<TgTransferProgress> {
    progress_at(task_id, Instant::now())
}

fn progress_at(task_id: i64, now: Instant) -> Option<TgTransferProgress> {
    let mut operations = OPERATIONS.lock().unwrap_or_else(|error| error.into_inner());
    operations.retain(|_, value| value.strong_count() > 0);
    let active = operations
        .values()
        .filter_map(Weak::upgrade)
        .filter(|operation| operation.task_id == task_id)
        .collect::<Vec<_>>();
    drop(operations);
    if active.is_empty() {
        return None;
    }
    let mut bytes = 0u64;
    let mut total = Some(0u64);
    let mut recent = 0u64;
    let mut span = Duration::from_millis(100);
    let mut active_files = 0;
    let mut uploading = false;
    let mut files = Vec::with_capacity(active.len());
    let mut has_transfer = false;
    for operation in &active {
        let meter = operation.meter();
        let network = matches!(operation.phase, Phase::Downloading | Phase::Uploading);
        let phase = if meter.start.is_none() {
            Phase::Queued
        } else {
            operation.phase
        };
        let percent = if phase == Phase::Queued {
            None
        } else if network {
            operation
                .total
                .filter(|&size| size > 0)
                .map(|size| ((u128::from(meter.bytes) * 100 / u128::from(size)).min(100)) as u8)
        } else {
            meter.media_percent
        };
        files.push(TgFileProgress {
            message_id: operation.message_id,
            primary_upload: operation.primary_upload,
            phase,
            percent,
        });
        if !network {
            continue;
        }
        has_transfer = true;
        bytes = bytes.saturating_add(meter.bytes);
        total = total.zip(operation.total).map(|(a, b)| a.saturating_add(b));
        if let Some(start) = meter.start {
            active_files += 1;
            uploading |= operation.phase == Phase::Uploading;
            // Keep a finished album member in the byte counters until its
            // receipt arrives, without adding its old rate to the next file.
            if operation.total.is_some_and(|total| meter.bytes >= total) {
                continue;
            }
            span = span.max(now.saturating_duration_since(start).min(RATE_WINDOW));
            recent = recent.saturating_add(meter.recent_bytes(now));
        }
    }
    // A group of generated frames can belong to one source message. Do not
    // present the fraction of an arbitrary frame as progress for the group.
    files.sort_by_key(|file| (file.message_id, file.phase == Phase::Uploading));
    files.dedup_by(|next, first| {
        if next.message_id != first.message_id {
            return false;
        }
        if first.phase == next.phase {
            first.percent = None;
        }
        true
    });
    if !has_transfer {
        total = None;
    }
    let bytes_per_second = (recent as f64 / span.as_secs_f64()) as u64;
    Some(TgTransferProgress {
        files,
        phase: if !has_transfer {
            "processing"
        } else if active_files == 0 {
            "queued"
        } else if uploading {
            "uploading"
        } else {
            "downloading"
        }
        .into(),
        active_files,
        transferred_bytes: bytes,
        total_bytes: total,
        bytes_per_second,
        eta_seconds: total
            .filter(|_| bytes_per_second > 0)
            .map(|total| total.saturating_sub(bytes).div_ceil(bytes_per_second)),
    })
}

/// Byte reader for Bot API and small account uploads. Large account uploads
/// report server acknowledgements directly via ProgressHandle.
pub struct ProgressReader<R> {
    reader: R,
    handle: Option<ProgressHandle>,
}

impl<R> ProgressReader<R> {
    pub fn new(reader: R, handle: Option<ProgressHandle>) -> Self {
        Self { reader, handle }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for ProgressReader<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        let result = Pin::new(&mut self.reader).poll_read(cx, buffer);
        if let Poll::Ready(Ok(())) = &result {
            if let Some(handle) = &self.handle {
                handle.add((buffer.filled().len() - before) as u64);
            }
        }
        result
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct DownloadCheckpoint {
    version: u8,
    source: String,
    size: u64,
    completed: Vec<bool>,
}

fn checkpoint_path(path: &Path) -> PathBuf {
    path.with_file_name(format!(
        "{}.resume.json",
        path.file_name().unwrap_or_default().to_string_lossy()
    ))
}

async fn read_checkpoint(
    path: &Path,
    chunks: usize,
    source: &str,
) -> Result<Option<DownloadCheckpoint>> {
    use tokio::io::AsyncReadExt;
    let file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    // A corrupt sidecar must never allocate a media-sized buffer. The compact
    // v1 format needs at most six bytes per boolean (including the comma),
    // six per escaped source byte, and a small fixed header.
    let limit = (chunks as u64)
        .saturating_add(source.len() as u64)
        .saturating_mul(6)
        .saturating_add(256);
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > limit {
        return Ok(None);
    }
    Ok(serde_json::from_slice(&bytes).ok())
}

async fn save_checkpoint(path: &Path, state: &DownloadCheckpoint) -> Result<()> {
    let temporary = path.with_extension("json.part");
    let mut file = tokio::fs::File::create(&temporary).await?;
    file.write_all(&serde_json::to_vec(state)?).await?;
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    tokio::fs::rename(temporary, path).await?;
    sync_parent(path).await?;
    Ok(())
}

async fn create_nonresumable_output(path: &Path) -> Result<tokio::fs::File> {
    // Persist invalidation before truncating bytes that an older checkpoint
    // could otherwise still claim are complete after an interrupted overwrite.
    match tokio::fs::remove_file(checkpoint_path(path)).await {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    sync_parent(path).await?;
    Ok(tokio::fs::File::create(path).await?)
}

/// Called with the media lock held and all writers closed. Invalidate the
/// checkpoint before unlinking its data, including any staged metadata.
pub(super) async fn discard_download(path: &Path) -> Result<()> {
    let checkpoint = checkpoint_path(path);
    let staged = checkpoint.with_extension("json.part");
    for file in [checkpoint.as_path(), staged.as_path(), path] {
        match tokio::fs::remove_file(file).await {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => {
                return Err(Error::Message(format!(
                    "清理暂停下载的临时文件失败: {error}"
                )))
            }
        }
    }
    sync_parent(path).await
}

pub async fn finish_download(path: &Path) {
    if let Err(error) = sync_parent(path).await {
        tracing::warn!("保存下载文件目录失败，已保留恢复记录: {error}");
        return;
    }
    let _ = tokio::fs::remove_file(checkpoint_path(path)).await;
}

async fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        tokio::fs::File::open(parent).await?.sync_all().await?;
    }
    Ok(())
}

// A FloodWait applies to all new reads of this file. Other in-flight
// responses can still be written. Never hold the lock across an await.
#[derive(Default)]
struct ReadCooldown(Mutex<Option<tokio::time::Instant>>);

impl ReadCooldown {
    fn extend(&self, delay: Duration) {
        let deadline = tokio::time::Instant::now() + delay;
        let mut until = self.0.lock().unwrap_or_else(|error| error.into_inner());
        *until = (*until).max(Some(deadline));
    }

    async fn wait(&self) {
        loop {
            let until = *self.0.lock().unwrap_or_else(|error| error.into_inner());
            match until {
                Some(deadline) if deadline > tokio::time::Instant::now() => {
                    tokio::time::sleep_until(deadline).await;
                }
                _ => return,
            }
        }
    }
}

fn retry_delay(error: &InvocationError, attempt: u8) -> Option<Duration> {
    match error {
        InvocationError::Rpc(error)
            if matches!(error.name.as_str(), "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT") =>
        {
            error
                .value
                .map(|seconds| Duration::from_secs(u64::from(seconds).max(1)))
        }
        InvocationError::Rpc(error) if error.code >= 500 => {
            Some(Duration::from_secs(1 << attempt.min(3)))
        }
        InvocationError::Io(error)
            if matches!(
                error.kind(),
                io::ErrorKind::TimedOut
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::Interrupted
            ) =>
        {
            Some(Duration::from_secs(1 << attempt.min(3)))
        }
        _ => None,
    }
}

fn download_source_identity(
    location: Option<&grammers_tl_types::enums::InputFileLocation>,
    dc_id: Option<i32>,
    size: u64,
) -> String {
    use grammers_tl_types::enums::InputFileLocation;
    // Telegram refreshes file_reference while the underlying media stays the same.
    // Its stable ID and selected thumbnail identify the bytes being resumed.
    let media = match location {
        Some(InputFileLocation::InputDocumentFileLocation(location)) => {
            format!("document:{}:{:?}", location.id, location.thumb_size)
        }
        Some(InputFileLocation::InputPhotoFileLocation(location)) => {
            format!("photo:{}:{:?}", location.id, location.thumb_size)
        }
        Some(InputFileLocation::InputPhotoLegacyFileLocation(location)) => {
            format!(
                "legacy-photo:{}:{}:{}",
                location.id, location.volume_id, location.local_id
            )
        }
        Some(InputFileLocation::InputPeerPhotoFileLocation(location)) => {
            format!("peer-photo:{}:{}", location.photo_id, location.big)
        }
        Some(InputFileLocation::Location(location)) => {
            format!("location:{}:{}", location.volume_id, location.local_id)
        }
        other => format!("other:{other:?}"),
    };
    format!("dc={dc_id:?};size={size};{media}")
}

/// Retry only file reads. Sending a Telegram message is never retried here.
pub async fn download_media<D: Downloadable>(
    client: &Client,
    media: &D,
    path: &Path,
    progress: Option<ProgressHandle>,
    retry_limit: u8,
    cancel: &CancellationToken,
    threads: Option<u8>,
) -> Result<()> {
    if let Some(data) = media.to_data() {
        let mut output = create_nonresumable_output(path).await?;
        output.write_all(&data).await?;
        output.flush().await?;
        output.sync_all().await?;
        if let Some(progress) = progress {
            progress.add(data.len() as u64);
        }
        return Ok(());
    }
    let Some(size) = media.size() else {
        let mut output = create_nonresumable_output(path).await?;
        let mut download = client.iter_download(media);
        while let Some(chunk) = cancel.run_until_cancelled(download.next()).await {
            let Some(data) =
                chunk.map_err(|error| Error::Message(format!("下载媒体失败: {error}")))?
            else {
                break;
            };
            output.write_all(&data).await?;
            if let Some(progress) = &progress {
                progress.add(data.len() as u64);
            }
        }
        output.flush().await?;
        output.sync_all().await?;
        return Ok(());
    };
    let cooldown = &ReadCooldown::default();
    let source = download_source_identity(
        media.to_raw_input_location().as_ref(),
        media.dc_id(),
        size as u64,
    );
    download_chunks(
        path,
        size as u64,
        source,
        progress,
        cancel,
        threads,
        |index| async move {
            let chunk =
                i32::try_from(index).map_err(|_| Error::Message("媒体分块数量超出范围".into()))?;
            for attempt in 0..=retry_limit.min(20) {
                cooldown.wait().await;
                match client
                    .iter_download(media)
                    .chunk_size(CHUNK_SIZE as i32)
                    .skip_chunks(chunk)
                    .next()
                    .await
                {
                    Ok(data) => return Ok(data.unwrap_or_default()),
                    Err(error) => {
                        if attempt < retry_limit.min(20) {
                            if let Some(delay) = retry_delay(&error, attempt) {
                                if error.is("FLOOD_WAIT") || error.is("FLOOD_PREMIUM_WAIT") {
                                    cooldown.extend(delay);
                                } else {
                                    tokio::time::sleep(delay).await;
                                }
                                continue;
                            }
                        }
                        return Err(Error::Message(format!("下载分块失败: {error}")));
                    }
                }
            }
            unreachable!()
        },
    )
    .await
}

async fn download_chunks<F, Fut>(
    path: &Path,
    size: u64,
    source: String,
    progress: Option<ProgressHandle>,
    cancel: &CancellationToken,
    threads: Option<u8>,
    fetch: F,
) -> Result<()>
where
    F: Fn(usize) -> Fut,
    Fut: Future<Output = Result<Vec<u8>>>,
{
    let count = usize::try_from(size.div_ceil(CHUNK_SIZE as u64))
        .map_err(|_| Error::Message("文件过大".into()))?;
    let checkpoint_file = checkpoint_path(path);
    let previous = read_checkpoint(&checkpoint_file, count, &source).await?;
    let can_resume = previous.as_ref().is_some_and(|previous| {
        previous.version == 1
            && previous.source == source
            && previous.size == size
            && previous.completed.len() == count
    }) && tokio::fs::metadata(path)
        .await
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() == size);
    let mut checkpoint = if can_resume {
        previous.unwrap()
    } else {
        DownloadCheckpoint {
            version: 1,
            source,
            size,
            completed: vec![false; count],
        }
    };
    // Invalidate old completion bits before recreating or resizing the data file.
    if !can_resume {
        save_checkpoint(&checkpoint_file, &checkpoint).await?;
    }
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .truncate(!can_resume)
        .read(true)
        .write(true)
        .open(path)
        .await?;
    if !can_resume {
        file.set_len(size).await?;
    }
    let completed_bytes = checkpoint
        .completed
        .iter()
        .enumerate()
        .filter(|(_, done)| **done)
        .map(|(index, _)| {
            (size.saturating_sub(index as u64 * CHUNK_SIZE as u64)).min(CHUNK_SIZE as u64)
        })
        .sum();
    if let Some(progress) = &progress {
        progress.resume(completed_bytes);
    }
    let missing = checkpoint
        .completed
        .iter()
        .enumerate()
        .filter_map(|(index, done)| (!done).then_some(index))
        .collect::<Vec<_>>();
    let workers = chunk_concurrency(size, threads);
    let started = Instant::now();
    let remaining = size - completed_bytes;
    let mut chunks = stream::iter(missing.into_iter().map(|index| {
        let future = fetch(index);
        async move { (index, future.await) }
    }))
    .buffer_unordered(workers);
    let mut position = 0;
    let mut pending = 0;
    let mut failure = None;
    // Only interrupt network waits. Dropping a Tokio filesystem future could
    // otherwise leave a write or rename racing a retry of the same media.
    while let Some(Some((index, result))) = cancel.run_until_cancelled(chunks.next()).await {
        let data = match result {
            Ok(data) => data,
            Err(error) => {
                failure = Some(error);
                break;
            }
        };
        let offset = index as u64 * CHUNK_SIZE as u64;
        let expected = size.saturating_sub(offset).min(CHUNK_SIZE as u64) as usize;
        if data.len() != expected {
            failure = Some(Error::Message(format!(
                "下载分块不完整，预期 {expected} 字节，实际 {} 字节",
                data.len()
            )));
            break;
        }
        // Sequential completions can be written without submitting a seek to
        // Tokio's blocking pool. Always reposition for gaps and resumed ranges.
        if position != offset {
            file.seek(io::SeekFrom::Start(offset)).await?;
        }
        file.write_all(&data).await?;
        position = offset + data.len() as u64;
        checkpoint.completed[index] = true;
        if let Some(progress) = &progress {
            progress.add(data.len() as u64);
        }
        pending += 1;
        if pending >= CHECKPOINT_INTERVAL {
            // Tokio may return from write_all before the final write has
            // finished. Surface any delayed IO error before saving its bit.
            file.flush().await?;
            file.sync_data().await?;
            save_checkpoint(&checkpoint_file, &checkpoint).await?;
            pending = 0;
        }
    }
    drop(chunks);
    if cancel.is_cancelled() {
        file.flush().await?;
        return Ok(());
    }
    // A completion bit is durable only after the matching bytes are flushed.
    file.flush().await?;
    file.sync_all().await?;
    if pending != 0 {
        save_checkpoint(&checkpoint_file, &checkpoint).await?;
    }
    if let Some(error) = failure {
        return Err(error);
    }
    if remaining > 10 * 1024 * 1024 {
        let elapsed = started.elapsed();
        tracing::info!(
            chunk_concurrency = workers,
            downloaded_bytes = remaining,
            elapsed_ms = elapsed.as_millis() as u64,
            bytes_per_second = (remaining as f64 / elapsed.as_secs_f64().max(0.001)) as u64,
            "Telegram 文件分块下载完成"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[test]
    fn download_identity_uses_stable_document_and_thumbnail_fields() {
        let location = |id, reference, access_hash, thumb: &str| {
            grammers_tl_types::enums::InputFileLocation::InputDocumentFileLocation(
                grammers_tl_types::types::InputDocumentFileLocation {
                    id,
                    access_hash,
                    file_reference: vec![reference],
                    thumb_size: thumb.into(),
                },
            )
        };
        let identity = download_source_identity(Some(&location(71, 1, 2, "")), Some(2), 100);
        assert_eq!(
            identity,
            download_source_identity(Some(&location(71, 5, 6, "")), Some(2), 100)
        );
        assert_ne!(
            identity,
            download_source_identity(Some(&location(72, 1, 2, "")), Some(2), 100)
        );
        assert_ne!(
            identity,
            download_source_identity(Some(&location(71, 1, 2, "m")), Some(2), 100)
        );
        assert_ne!(
            identity,
            download_source_identity(Some(&location(71, 1, 2, "")), Some(3), 100)
        );
        assert_ne!(
            identity,
            download_source_identity(Some(&location(71, 1, 2, "")), Some(2), 101)
        );
    }

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let directory = std::env::temp_dir().join(format!(
                "tgdown-transfer-{}-{}",
                std::process::id(),
                NEXT_OPERATION.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&directory).unwrap();
            Self(directory)
        }
        fn file(&self) -> PathBuf {
            self.0.join("media.part")
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn account_queue_does_not_block_other_accounts_and_releases_permits() {
        let budget = TransferBudget::new(2, 1);
        let first = budget.acquire(1).await.unwrap();
        let mut blocked = Box::pin(budget.acquire(1));
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut blocked)
                .await
                .is_err()
        );
        let other = tokio::time::timeout(Duration::from_secs(1), budget.acquire(2))
            .await
            .unwrap()
            .unwrap();
        drop(first);
        let second = tokio::time::timeout(Duration::from_secs(1), blocked)
            .await
            .unwrap()
            .unwrap();
        drop(second);
        drop(other);
        assert_eq!(budget.global.available_permits(), 2);
    }

    #[tokio::test]
    async fn retries_reset_only_the_affected_download_in_memory() {
        let id = -1004;
        in_task(id, async {
            let first = current_scope(11, Phase::Downloading, Some(12)).unwrap();
            let second = current_scope(12, Phase::Downloading, Some(8)).unwrap();
            assert_eq!(progress(id).unwrap().phase, "queued");
            first.start();
            second.start();
            first.handle().add(5);
            second.handle().add(4);
            let live = progress(id).unwrap();
            assert_eq!(live.files.len(), 2);
            assert_eq!(live.files[0].message_id, 11);
            assert_eq!(live.files[0].percent, Some(41));
            assert_eq!(live.files[1].message_id, 12);
            assert_eq!(live.files[1].percent, Some(50));
            first.handle().reset();
            let status = progress(id).unwrap();
            assert_eq!(status.files[0].percent, Some(0));
            assert_eq!(status.files[1].percent, Some(50));
            assert_eq!(status.active_files, 2);
            assert_eq!(status.transferred_bytes, 4);
            assert_eq!(status.total_bytes, Some(20));
            assert_eq!(status.phase, "downloading");
        })
        .await;
        assert!(progress(id).is_none());
    }

    #[tokio::test]
    async fn primary_album_exposes_each_uploaded_fraction_before_any_receipt() {
        let task_id = -16989;
        in_task(task_id, async {
            let scopes = primary_upload(async {
                let mut scopes = Vec::new();
                for (id, uploaded) in [(1, 100), (2, 100), (3, 25)] {
                    let scope = current_scope(id, Phase::Uploading, Some(100)).unwrap();
                    scope.start();
                    scope.handle().add(uploaded);
                    scopes.push(scope);
                }
                scopes
            })
            .await;
            let files = progress(task_id).unwrap().files;
            assert_eq!(
                files.iter().map(|f| f.percent).collect::<Vec<_>>(),
                [Some(100), Some(100), Some(25)]
            );
            assert!(files.iter().all(|f| f.primary_upload));
            drop(scopes);
            let preview = current_scope(1, Phase::Uploading, Some(32)).unwrap();
            preview.start();
            preview.handle().add(16);
            let files = progress(task_id).unwrap().files;
            assert_eq!(files[0].percent, Some(50));
            assert!(!files[0].primary_upload);
        })
        .await;
        assert!(progress(task_id).is_none());
    }

    #[tokio::test]
    async fn frame_progress_counts_confirmed_prefix_without_claiming_network_bytes() {
        let id = -13145;
        in_task(id, async {
            let scope = processing(17, Phase::PreviewFrames).unwrap();
            scope.frames_ready(0, 0);
            assert_eq!(progress(id).unwrap().files[0].percent, None);
            scope.frames_ready(2, 9);
            assert_eq!(progress(id).unwrap().files[0].percent, Some(22));
            scope.frames_ready(5, 9);
            let live = progress(id).unwrap();
            assert_eq!(live.files[0].message_id, 17);
            assert_eq!(live.files[0].phase, Phase::PreviewFrames);
            assert_eq!(live.files[0].percent, Some(55));
            assert_eq!(live.transferred_bytes, 0);
            assert_eq!(live.total_bytes, None);
            scope.frames_ready(9, 9);
            assert_eq!(progress(id).unwrap().files[0].percent, Some(99));
        })
        .await;
        assert!(progress(id).is_none());
    }

    #[tokio::test]
    async fn live_phases_are_scoped_to_one_task_and_do_not_change_network_totals() {
        let id = -13139;
        in_task(id, async {
            let scope = processing(8, Phase::Transcoding).unwrap();
            let processing = progress(id).unwrap();
            assert_eq!(processing.phase, "processing");
            assert_eq!(processing.files[0].phase, Phase::Transcoding);
            assert_eq!(processing.files[0].percent, None);
            assert_eq!(processing.total_bytes, None);
            assert_eq!(processing.active_files, 0);
            scope.media_time(1_000_000, Duration::from_secs(4));
            scope.media_time(0, Duration::from_secs(4));
            let other = TransferScope::new(id + 1, 8, Phase::Downloading, Some(2));
            other.start();
            assert_eq!(progress(id + 1).unwrap().files[0].percent, Some(0));
            let download = current_scope(9, Phase::Downloading, Some(24)).unwrap();
            assert_eq!(progress(id).unwrap().files[1].phase, Phase::Queued);
            download.start();
            download.handle().resume(12);
            let mixed = progress(id).unwrap();
            assert_eq!(mixed.phase, "downloading");
            assert_eq!(mixed.files[0].percent, Some(25));
            assert_eq!(mixed.files[1].percent, Some(50));
            assert_eq!(mixed.total_bytes, Some(24));
            assert_eq!(mixed.transferred_bytes, 12);
            assert_eq!(mixed.bytes_per_second, 0);
            scope.media_time(5_000_000, Duration::from_secs(4));
            assert_eq!(progress(id).unwrap().files[0].percent, Some(99));
            drop(scope);
            assert_eq!(progress(id).unwrap().files.len(), 1);
            drop(download);
            let unknown = current_scope(8, Phase::Downloading, None).unwrap();
            unknown.start();
            unknown.handle().add(1024);
            assert_eq!(progress(id).unwrap().files[0].percent, None);
        })
        .await;
        assert!(progress(id).is_none());
        assert!(processing(8, Phase::Preview).is_none());
    }

    #[tokio::test]
    async fn reader_reports_bytes_and_scope_is_removed_after_completion() {
        let task_id = -1001;
        in_task(task_id, async {
            let scope = current_scope(12, Phase::Uploading, Some(12)).unwrap();
            scope.start();
            let mut reader = ProgressReader::new(&b"upload bytes"[..], Some(scope.handle()));
            assert_eq!(progress(task_id).unwrap().phase, "uploading");
            let mut buffer = Vec::new();
            reader.read_to_end(&mut buffer).await.unwrap();
            let state = progress(task_id).unwrap();
            assert_eq!(state.transferred_bytes, 12);
            assert_eq!(state.total_bytes, Some(12));
            drop(reader);
            assert_eq!(progress(task_id).unwrap().bytes_per_second, 0);
            drop(scope);
            assert!(progress(task_id).is_none());
        })
        .await;
    }

    #[tokio::test]
    async fn caller_owned_scopes_keep_upload_progress_until_album_confirmation() {
        let task_id = -1003;
        in_task(task_id, async {
            let mut scopes = Vec::new();
            for content in [b"first".as_slice(), b"second".as_slice()] {
                let scope =
                    current_scope(12, Phase::Uploading, Some(content.len() as u64)).unwrap();
                scope.start();
                let mut reader = ProgressReader::new(content, Some(scope.handle()));
                let mut bytes = Vec::new();
                reader.read_to_end(&mut bytes).await.unwrap();
                assert_eq!(bytes, content);
                drop(reader);
                scopes.push(scope);
                let progress = progress(task_id).unwrap();
                assert_eq!(progress.phase, "uploading");
                assert_eq!(progress.active_files, scopes.len());
                assert_eq!(progress.transferred_bytes, progress.total_bytes.unwrap());
            }
            let state = progress(task_id).unwrap();
            assert_eq!(state.transferred_bytes, 11);
            assert_eq!(state.total_bytes, Some(11));
            // Completion of the read streams does not imply message delivery.
            tokio::task::yield_now().await;
            assert!(progress(task_id).is_some());
            drop(scopes);
            assert!(progress(task_id).is_none());
        })
        .await;
    }

    #[tokio::test]
    async fn pause_interrupts_stalled_chunk_and_resume_restarts_at_zero() {
        let directory = TestDirectory::new();
        let path = directory.file();
        let checkpoint = checkpoint_path(&path);
        let size = CHUNK_SIZE as u64 + 1;
        let cancel = CancellationToken::new();
        let signal = cancel.clone();
        let job = download_chunks(&path, size, "source".into(), None, &cancel, None, |index| {
            let signal = signal.clone();
            async move {
                if index == 0 {
                    return Ok(vec![1; CHUNK_SIZE]);
                }
                signal.cancel();
                std::future::pending().await
            }
        });
        tokio::time::timeout(Duration::from_secs(5), job)
            .await
            .unwrap()
            .unwrap();
        assert!(cancel.is_cancelled());
        assert!(checkpoint.is_file());
        let staged = checkpoint.with_extension("json.part");
        tokio::fs::write(&staged, b"incomplete").await.unwrap();
        let sibling = path.with_file_name("different.part");
        tokio::fs::write(&sibling, b"unrelated").await.unwrap();
        discard_download(&path).await.unwrap();
        discard_download(&path).await.unwrap();
        assert!(!path.exists() && !checkpoint.exists() && !staged.exists());
        assert_eq!(tokio::fs::read(sibling).await.unwrap(), b"unrelated");
        let indices = Mutex::new(Vec::new());
        download_chunks(
            &path,
            size,
            "source".into(),
            None,
            &CancellationToken::new(),
            None,
            |index| {
                indices.lock().unwrap().push(index);
                async move { Ok(vec![2; if index == 0 { CHUNK_SIZE } else { 1 }]) }
            },
        )
        .await
        .unwrap();
        assert_eq!(*indices.lock().unwrap(), vec![0, 1]);
        assert_eq!(tokio::fs::read(path).await.unwrap(), vec![2; size as usize]);
    }

    #[test]
    fn same_window_handles_concurrent_reads_resumed_bytes_and_stalls() {
        let id = -15688;
        let now = Instant::now();
        let mb = 1024 * 1024;
        let first = TransferScope::new(id, 1, Phase::Downloading, Some(30 * mb));
        first.handle().resume(10 * mb);
        let second = TransferScope::new(id, 1, Phase::Downloading, Some(25 * mb));
        for scope in [&first, &second] {
            let mut meter = scope.operation.meter();
            meter.start = Some(now - Duration::from_secs(10));
            for t in (0..10).rev() {
                meter.add(now - Duration::from_secs(t), mb);
            }
        }
        let status = progress_at(id, now).unwrap();
        assert_eq!(status.transferred_bytes, 30 * mb);
        assert_eq!(status.bytes_per_second, 2 * mb);
        assert_eq!(status.eta_seconds, Some(13));
        let stalled = progress_at(id, now + RATE_WINDOW).unwrap();
        assert_eq!(stalled.bytes_per_second, 0);
        assert_eq!(stalled.eta_seconds, None);
        assert_eq!(stalled.transferred_bytes, status.transferred_bytes);
    }

    #[test]
    fn uploaded_album_members_do_not_inflate_the_next_files_speed() {
        let task_id = -1006;
        let done = TransferScope::new(task_id, 1, Phase::Uploading, Some(10_000));
        done.start();
        done.handle().add(10_000);
        let next = TransferScope::new(task_id, 1, Phase::Uploading, Some(200));
        next.start();
        let waiting = progress(task_id).unwrap();
        assert_eq!(waiting.transferred_bytes, 10_000);
        assert_eq!(waiting.total_bytes, Some(10_200));
        assert_eq!(waiting.bytes_per_second, 0);
        assert_eq!(waiting.eta_seconds, None);
        next.handle().add(100);
        assert!((1..=1000).contains(&progress(task_id).unwrap().bytes_per_second));
        next.handle().add(100);
        assert_eq!(progress(task_id).unwrap().bytes_per_second, 0);
    }

    #[test]
    fn download_window_is_bounded_by_file_size_and_setting() {
        const MIB: u64 = 1024 * 1024;
        assert_eq!(chunk_workers(0, 8), 1);
        assert_eq!(chunk_workers(2 * MIB, 16), 1);
        assert_eq!(chunk_workers(2 * MIB + 1, 8), 4);
        assert_eq!(chunk_workers(10 * MIB, 8), 4);
        assert_eq!(chunk_workers(10 * MIB + 1, 8), 8);
        assert_eq!(chunk_workers(3 * MIB, 2), 2);
        assert_eq!(chunk_workers(4096 * MIB, 1), 1);
        assert_eq!(chunk_workers(u64::MAX, 99), MAX_CHUNK_WORKERS);
    }

    #[test]
    fn task_download_threads_override_the_fallback_within_the_download_ceiling() {
        use std::num::NonZeroU8;
        let size = 20 * 1024 * 1024;
        assert_eq!(download_chunk_workers(size, Some(4), 8, None), 4);
        assert_eq!(download_chunk_workers(size, Some(1), 8, None), 1);
        assert_eq!(download_chunk_workers(size, Some(16), 8, None), 16);
        assert_eq!(download_chunk_workers(size, None, 8, None), 8);
        assert_eq!(
            download_chunk_workers(size, Some(8), 8, NonZeroU8::new(4)),
            4
        );
        assert_eq!(download_chunk_workers(1024, Some(4), 8, None), 1);
        assert_eq!(download_chunk_workers(size, Some(0), 8, None), 1);
        assert_eq!(download_chunk_workers(size, Some(255), 8, None), 16);
    }

    #[tokio::test]
    async fn concurrent_downloads_use_their_own_selected_threads() {
        use std::sync::atomic::AtomicUsize;
        async fn run(threads: u8) -> usize {
            let directory = TestDirectory::new();
            let path = directory.file();
            let size = 12 * CHUNK_SIZE as u64 + 7;
            let active = AtomicUsize::new(0);
            let peak = AtomicUsize::new(0);
            let workers = chunk_concurrency(size, Some(threads));
            let barrier = tokio::sync::Barrier::new(workers);
            let cancel = CancellationToken::new();
            let download = download_chunks(
                &path,
                size,
                format!("threads-{threads}"),
                None,
                &cancel,
                Some(threads),
                |index| {
                    let (active, peak, barrier) = (&active, &peak, &barrier);
                    async move {
                        let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(count, Ordering::SeqCst);
                        if index < workers {
                            barrier.wait().await;
                        }
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(vec![index as u8; if index == 12 { 7 } else { CHUNK_SIZE }])
                    }
                },
            );
            tokio::time::timeout(Duration::from_secs(15), download)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(peak.load(Ordering::SeqCst), workers);
            let bytes = tokio::fs::read(path).await.unwrap();
            assert_eq!(bytes.len() as u64, size);
            for (index, chunk) in bytes.chunks(CHUNK_SIZE).enumerate() {
                assert!(chunk.iter().all(|byte| *byte == index as u8));
            }
            workers
        }
        let (single, selected) = tokio::join!(run(1), run(4));
        assert_eq!(single, 1);
        assert_eq!(selected, chunk_concurrency(6 * 1024 * 1024 + 7, Some(4)));
    }

    #[tokio::test]
    async fn flood_wait_delays_other_reads_and_cannot_be_shortened() {
        let cooldown = ReadCooldown::default();
        cooldown.wait().await;
        cooldown.extend(Duration::from_secs(30));
        let first = *cooldown.0.lock().unwrap();
        cooldown.extend(Duration::from_millis(1));
        assert_eq!(*cooldown.0.lock().unwrap(), first);
        let readers = async { tokio::join!(cooldown.wait(), cooldown.wait()) };
        assert!(tokio::time::timeout(Duration::from_millis(5), readers)
            .await
            .is_err());
        cooldown.extend(Duration::from_secs(60));
        assert!(*cooldown.0.lock().unwrap() > first);
        // An unrelated file does not inherit this wait.
        ReadCooldown::default().wait().await;
    }

    #[tokio::test]
    async fn parallel_file_writes_match_each_offset_and_the_partial_tail() {
        use std::sync::atomic::AtomicUsize;
        let directory = TestDirectory::new();
        let path = directory.file();
        let size = 25 * CHUNK_SIZE as u64 + 37;
        let window = chunk_concurrency(size, Some(4));
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let order = Mutex::new(Vec::new());
        let first_batch = tokio::sync::Barrier::new(window);
        let released = tokio::sync::Notify::new();
        let scope = TransferScope::new(-1010, 1, Phase::Downloading, Some(size));
        scope.start();
        let cancel = CancellationToken::new();
        let fetch = |index: usize| {
            let (active, peak, order, first_batch, released) =
                (&active, &peak, &order, &first_batch, &released);
            async move {
                let n = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(n, Ordering::SeqCst);
                if index < window {
                    first_batch.wait().await;
                }
                // Force a gap so the writer must seek forwards and backwards.
                if window > 1 && index == 0 {
                    released.notified().await;
                }
                order.lock().unwrap().push(index);
                if index == 1 {
                    released.notify_one();
                }
                active.fetch_sub(1, Ordering::SeqCst);
                Ok(vec![index as u8; if index == 25 { 37 } else { CHUNK_SIZE }])
            }
        };
        let download = download_chunks(
            &path,
            size,
            "media".into(),
            Some(scope.handle()),
            &cancel,
            Some(4),
            fetch,
        );
        tokio::time::timeout(Duration::from_secs(15), download)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peak.load(Ordering::SeqCst), window);
        let order = order.into_inner().unwrap();
        assert_eq!(order.len(), 26);
        if window > 1 {
            assert_ne!(order[0], 0);
        }
        assert_eq!(progress(-1010).unwrap().transferred_bytes, size);
        let bytes = tokio::fs::read(&path).await.unwrap();
        assert_eq!(bytes.len() as u64, size);
        for (index, chunk) in bytes.chunks(CHUNK_SIZE).enumerate() {
            assert!(chunk.iter().all(|byte| *byte == index as u8));
        }
        let state: DownloadCheckpoint =
            serde_json::from_slice(&tokio::fs::read(checkpoint_path(&path)).await.unwrap())
                .unwrap();
        assert_eq!(state.completed, vec![true; 26]);
    }

    #[tokio::test]
    async fn download_resumes_only_durable_chunks_and_validates_source() {
        let directory = TestDirectory::new();
        let path = directory.file();
        let size = CHUNK_SIZE as u64 * 2 + 17;
        let result = download_chunks(
            &path,
            size,
            "source-a".into(),
            None,
            &CancellationToken::new(),
            None,
            |index| async move {
                if index == 1 {
                    Err(Error::Message("simulated disconnect".into()))
                } else {
                    Ok(vec![index as u8 + 1; CHUNK_SIZE])
                }
            },
        )
        .await;
        assert!(result.is_err());
        let state: DownloadCheckpoint =
            serde_json::from_slice(&tokio::fs::read(checkpoint_path(&path)).await.unwrap())
                .unwrap();
        assert_eq!(state.completed, vec![true, false, false]);
        let requested = Arc::new(Mutex::new(Vec::new()));
        let scope = TransferScope::new(-1002, 1, Phase::Downloading, Some(size));
        scope.start();
        download_chunks(
            &path,
            size,
            "source-a".into(),
            Some(scope.handle()),
            &CancellationToken::new(),
            None,
            |index| {
                requested.lock().unwrap().push(index);
                async move {
                    Ok(vec![
                        index as u8 + 1;
                        if index == 2 { 17 } else { CHUNK_SIZE }
                    ])
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(*requested.lock().unwrap(), vec![1, 2]);
        assert_eq!(progress(-1002).unwrap().transferred_bytes, size);
        let bytes = tokio::fs::read(&path).await.unwrap();
        assert!(bytes[..CHUNK_SIZE].iter().all(|byte| *byte == 1));
        assert!(bytes[CHUNK_SIZE..CHUNK_SIZE * 2]
            .iter()
            .all(|byte| *byte == 2));
        assert!(bytes[CHUNK_SIZE * 2..].iter().all(|byte| *byte == 3));
        requested.lock().unwrap().clear();
        download_chunks(
            &path,
            size,
            "source-b".into(),
            None,
            &CancellationToken::new(),
            None,
            |index| {
                requested.lock().unwrap().push(index);
                async move { Ok(vec![9; if index == 2 { 17 } else { CHUNK_SIZE }]) }
            },
        )
        .await
        .unwrap();
        assert_eq!(*requested.lock().unwrap(), vec![0, 1, 2]);
        assert!(tokio::fs::read(&path)
            .await
            .unwrap()
            .iter()
            .all(|byte| *byte == 9));
        finish_download(&path).await;
        assert!(!checkpoint_path(&path).exists());
    }

    #[tokio::test]
    async fn nonresumable_overwrite_cannot_reuse_old_completed_chunks() {
        let directory = TestDirectory::new();
        let path = directory.file();
        let size = CHUNK_SIZE as u64 * 2;
        assert!(download_chunks(
            &path,
            size,
            "old-source".into(),
            None,
            &CancellationToken::new(),
            None,
            |index| async move {
                if index == 1 {
                    Err(Error::Message("simulated disconnect".into()))
                } else {
                    Ok(vec![1; CHUNK_SIZE])
                }
            }
        )
        .await
        .is_err());
        let state: DownloadCheckpoint =
            serde_json::from_slice(&tokio::fs::read(checkpoint_path(&path)).await.unwrap())
                .unwrap();
        assert_eq!(state.completed, vec![true, false]);

        let mut output = create_nonresumable_output(&path).await.unwrap();
        assert!(!checkpoint_path(&path).exists());
        assert_eq!(output.metadata().await.unwrap().len(), 0);
        // An unknown-size source can fail after writing the old source size.
        output.write_all(&vec![9; size as usize]).await.unwrap();
        output.sync_all().await.unwrap();
        drop(output);

        let requested = Arc::new(Mutex::new(Vec::new()));
        download_chunks(
            &path,
            size,
            "old-source".into(),
            None,
            &CancellationToken::new(),
            None,
            |index| {
                requested.lock().unwrap().push(index);
                async move { Ok(vec![index as u8 + 1; CHUNK_SIZE]) }
            },
        )
        .await
        .unwrap();
        assert_eq!(*requested.lock().unwrap(), vec![0, 1]);
        let bytes = tokio::fs::read(&path).await.unwrap();
        assert!(bytes[..CHUNK_SIZE].iter().all(|byte| *byte == 1));
        assert!(bytes[CHUNK_SIZE..].iter().all(|byte| *byte == 2));
    }

    #[tokio::test]
    async fn failed_checkpoint_invalidation_preserves_existing_download_bytes() {
        let directory = TestDirectory::new();
        let path = directory.file();
        tokio::fs::write(&path, b"existing media").await.unwrap();
        // A directory at the checkpoint path makes remove_file fail.
        tokio::fs::create_dir(checkpoint_path(&path)).await.unwrap();
        assert!(create_nonresumable_output(&path).await.is_err());
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"existing media");
    }

    #[tokio::test]
    async fn oversized_checkpoint_never_certifies_stale_data() {
        let dir = TestDirectory::new();
        let path = dir.file();
        let source = "file-1";
        let sidecar = checkpoint_path(&path);
        tokio::fs::write(&path, b"old").await.unwrap();
        let mut data = serde_json::to_vec(&DownloadCheckpoint {
            version: 1,
            source: source.into(),
            size: 3,
            completed: vec![true],
        })
        .unwrap();
        // Even well-formed JSON with a huge whitespace suffix is not trusted.
        data.resize(64 * 1024, b' ');
        tokio::fs::write(&sidecar, data).await.unwrap();
        download_chunks(
            &path,
            3,
            source.into(),
            None,
            &CancellationToken::new(),
            None,
            |_| async { Ok(b"new".to_vec()) },
        )
        .await
        .unwrap();
        assert_eq!(tokio::fs::read(path).await.unwrap(), b"new");
        let saved = read_checkpoint(&sidecar, 1, source).await.unwrap().unwrap();
        assert_eq!(saved.completed, [true]);
    }

    #[tokio::test]
    async fn short_chunk_never_becomes_complete() {
        let directory = TestDirectory::new();
        let path = directory.file();
        assert!(download_chunks(
            &path,
            20,
            "source".into(),
            None,
            &CancellationToken::new(),
            None,
            |_| async { Ok(vec![1; 19]) }
        )
        .await
        .is_err());
        let state: DownloadCheckpoint =
            serde_json::from_slice(&tokio::fs::read(checkpoint_path(&path)).await.unwrap())
                .unwrap();
        assert_eq!(state.completed, vec![false]);
    }

    #[test]
    fn only_transient_read_errors_are_retried_and_flood_wait_is_honored() {
        let rpc = |code, name: &str, value| {
            InvocationError::Rpc(grammers_mtsender::RpcError {
                code,
                name: name.into(),
                value,
                caused_by: None,
            })
        };
        assert_eq!(
            retry_delay(&rpc(420, "FLOOD_WAIT", Some(45)), 0),
            Some(Duration::from_secs(45))
        );
        assert!(retry_delay(&rpc(400, "FILE_REFERENCE_EXPIRED", None), 0).is_none());
        assert!(retry_delay(&rpc(403, "CHAT_WRITE_FORBIDDEN", None), 0).is_none());
        assert_eq!(
            retry_delay(&rpc(500, "RPC_CALL_FAIL", None), 2),
            Some(Duration::from_secs(4))
        );
    }
}

#[cfg(test)]
mod multi;
