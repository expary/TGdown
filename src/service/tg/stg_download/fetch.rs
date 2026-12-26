//! Manual and scheduled file I/O. Drain admitted transfers before returning an error.

use super::checkpoint::persist_task;
use super::records::finish_current_download;
use super::registry::{is_running, lock_task, DOWNLOAD_TASKS};
use super::scanning::normalized_order;
use super::source::{check_download_source, ensure_message_peer, media_info, peer_ref};
use super::video_cover;
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{
    TgDownloadRecord, TgDownloadTask, TgMediaDownload, TgMediaItem,
};
use crate::model::tg::model::mtg_account::TgAccountModel;
use crate::service::tg::media_files::{
    cleanup_enabled, complete_metadata, download_temporary_path, file_complete, media_directory,
    record_path, source_directory, source_file_name,
};
use crate::service::tg::transfer::{TransferDirection, TransferScope};
use crate::service::tg::{login_pool, task_chat, transfer};
use futures::{stream::FuturesUnordered, StreamExt};
use grammers_client::media::Media;
use grammers_mtsender::InvocationError;
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use validator::Validate;

static MEDIA_DOWNLOAD_LOCKS: Lazy<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

pub(super) async fn media_download_lock(path: &PathBuf) -> Arc<Mutex<()>> {
    let mut locks = MEDIA_DOWNLOAD_LOCKS.lock().await;
    // Remove unused entries to avoid retaining one mutex for every message ever
    // downloaded. A lock held by another caller is retained until its download ends.
    locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    locks
        .entry(path.clone())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

pub(super) async fn write_media_chunks(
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

pub(super) fn transient_transfer_error(error: &InvocationError) -> bool {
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
pub(super) async fn transfer_media<F, Fut>(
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

pub(super) async fn commit_download(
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

pub(super) async fn download_impl(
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

/// Keep in-flight operations alive after the first failure. Their completed
/// files and checkpoints must be recorded before the task can pause or retry.
pub(super) async fn run_bounded_operations<T, Check, CheckFuture, Run, RunFuture>(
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

pub(super) async fn download_positions(task: &TgDownloadTask, positions: Vec<usize>) -> Result<()> {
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
