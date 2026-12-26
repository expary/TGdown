//! Plan and deliver one batch at a time. Require durable receipts before file cleanup.

use super::fetch::download_positions;
use super::forward;
use super::records::{
    has_cleanup_receipt, merge_batch, needs_batch, pending_forward_download, record_failure,
    transfer_pending,
};
use super::registry::{is_running, lock_task, task_snapshot, DOWNLOAD_TASKS};
use super::state::INCOMPLETE_DELIVERY;
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask};
use crate::model::tg::download_persistence::{DownloadSnapshot, TgDownloadPersistence};
use crate::service::tg::media_files::{cleanup_enabled, owned_paths, verified_source};
use crate::service::tg::media_pipeline;
use crate::service::tg::media_pipeline::{needs_preview, needs_primary, Journal};
use std::collections::{HashMap, HashSet};

// Record positions are append-only while a worker holds the task. Keep just
// indices here and read fresh metadata after each album finishes downloading.
#[derive(Default)]
pub(super) struct BatchPlan {
    pub(super) members: Vec<usize>,
    pub(super) downloads: Vec<usize>,
}

impl BatchPlan {
    fn records(&self, all: &[TgDownloadRecord]) -> Vec<TgDownloadRecord> {
        self.members.iter().map(|&i| all[i].clone()).collect()
    }
}

pub(super) fn plan_batches(task: &TgDownloadTask, records: &[TgDownloadRecord]) -> Vec<BatchPlan> {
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
pub(super) fn publish_batches(
    task: &TgDownloadTask,
    records: &[TgDownloadRecord],
) -> Vec<Vec<TgDownloadRecord>> {
    plan_batches(task, records)
        .into_iter()
        .map(|plan| plan.records(records))
        .collect()
}

pub(super) async fn cleanup_batch(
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

pub(super) async fn publish_pending(task: &TgDownloadTask) -> Result<()> {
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

// A saved transfer status may outlive the file. Only inspect the uncommitted
// window, including the initial history scan, never the older monitor history.
pub(super) fn verify_batch_files(snapshot: &DownloadSnapshot, through: i32) -> Result<()> {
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
