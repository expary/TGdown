//! Plan and deliver one batch at a time. Require durable receipts before file cleanup.

use super::checkpoint::{Checkpoints, SnapshotStore, CHECKPOINTS};
use super::fetch::download_positions;
use super::forward;
use super::records::{
    has_cleanup_receipt, needs_batch, pending_forward_download, record_failure, transfer_pending,
};
use super::registry::{self, is_running, task_snapshot};
use super::state::INCOMPLETE_DELIVERY;
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask};
use crate::model::tg::download_persistence::DownloadSnapshot;
use crate::model::tg::record_history::RecordHistory;
use crate::service::tg::media_files::{cleanup_enabled, covers, owned_paths, verified_source};
use crate::service::tg::media_pipeline;
use crate::service::tg::media_pipeline::{
    needs_preview, needs_primary, needs_vaultdash_import, Journal,
};
use crate::service::tg::receipts;
use std::collections::{HashMap, HashSet};

// Record positions are append-only while a worker holds the task. Keep just
// indices here and read fresh metadata after each album finishes downloading.
#[derive(Default)]
pub(super) struct BatchPlan {
    pub(super) members: Vec<usize>,
    pub(super) downloads: Vec<usize>,
}

impl BatchPlan {
    fn records(&self, all: &RecordHistory) -> Vec<TgDownloadRecord> {
        self.members.iter().map(|&i| all[i].clone()).collect()
    }
}

pub(super) fn plan_batches(task: &TgDownloadTask, records: &RecordHistory) -> Vec<BatchPlan> {
    selected_plans(task, records, |record| needs_batch(task, record))
}

fn selected_plans(
    task: &TgDownloadTask,
    records: &RecordHistory,
    select: impl Fn(&TgDownloadRecord) -> bool,
) -> Vec<BatchPlan> {
    let rules = &task.rules;
    let active = super::daily::active(task, records.len());
    // Keep the entire album (and its original position) when only one member
    // remains pending. Do not copy completed albums, captions or file paths.
    let selected_groups: HashSet<_> = if rules.group_mode == "message" {
        HashSet::new()
    } else {
        active
            .clone()
            .map(|i| &records[i])
            .filter(|r| r.grouped_id.is_some() && !task.settled(r.message_id) && select(r))
            .filter_map(|r| r.grouped_id)
            .collect()
    };
    let mut batches = Vec::<BatchPlan>::new();
    let mut grouped = HashMap::new();
    for position in active {
        let record = &records[position];
        if task.settled(record.message_id) {
            continue;
        }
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
    records: &RecordHistory,
) -> Vec<Vec<TgDownloadRecord>> {
    plan_batches(task, records)
        .into_iter()
        .map(|plan| plan.records(records))
        .collect()
}

// Never follow a symlink into another task or remove an unknown entry.
// A missing component means a previous cleanup already finished this path.
fn remove_owned(path: &std::path::Path) -> Result<()> {
    let mut current = std::path::PathBuf::new();
    for component in path.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(Error::Message("已发布，清理路径异常，已保留".into()));
        }
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.is_symlink() || (current == path && !meta.is_file()) => {
                return Err(Error::Message(
                    "已发布，清理路径不是本任务的普通文件，已保留".into(),
                ));
            }
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(Error::Message(format!("已发布，检查清理路径失败: {e}"))),
        }
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Message(format!("已发布，清理本地文件失败: {e}"))),
    }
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
    receipts::validate(task, records.iter())?;
    if records.iter().any(|r| {
        r.publish_in_progress
            || needs_primary(r, &task.rules)
            || needs_preview(r, &task.rules)
            || needs_vaultdash_import(r, &task.rules)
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
    // Check all path components off the async executor in a single job. If
    // removal fails, keep the checkpoint paths so a retry can finish the job.
    let covers = covers::confirmed(task, records);
    let mut files = Vec::new();
    for (index, record) in records.iter().enumerate() {
        if (task.rules.publish_mode == "forward" && !record.forward_via_upload)
            || !has_cleanup_receipt(&task.rules, record)
        {
            continue;
        }
        files.extend(owned_paths(task, record).map(|path| (index, path)));
    }
    if covers.is_empty() && files.is_empty() {
        return Ok(());
    }
    let removed = tokio::task::spawn_blocking(move || {
        for path in covers.iter().chain(files.iter().map(|(_, path)| path)) {
            remove_owned(path)?;
        }
        Ok::<_, Error>(files)
    })
    .await
    .map_err(|e| Error::Message(format!("已发布，清理任务失败: {e}")))??;
    for (index, path) in removed {
        let record = &mut records[index];
        for field in [&mut record.local_path, &mut record.processed_path] {
            if field.as_deref().map(std::path::Path::new) == Some(path.as_path()) {
                *field = None;
            }
        }
        if record.processed_path.is_none() {
            record.processed_size = None;
        }
    }
    journal.confirm(records).await?;
    Ok(())
}

pub(super) struct TaskJournal<'a, S> {
    pub(super) task_id: i64,
    pub(super) checkpoints: &'a Checkpoints<S>,
}

impl<S: SnapshotStore> Journal for TaskJournal<'_, S> {
    async fn begin(&self, batch: &[TgDownloadRecord], ids: &[i32], interval: u16) -> Result<bool> {
        // A long rate-limit delay must not prevent a pause.
        for _ in 0..interval {
            if !is_running(self.task_id).await {
                return Ok(false);
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        self.checkpoints.before_send(self.task_id, batch, ids).await
    }

    async fn confirm(&self, batch: &[TgDownloadRecord]) -> Result<()> {
        self.checkpoints.confirm(self.task_id, batch).await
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
            record.processed_size = None;
            record.checksum = None;
            record.checksum_algorithm = None;
        }
    }
    Ok(batch)
}

/// Return the next group start only after all previous receipts are durable.
pub(super) async fn publish_pending(
    task: &TgDownloadTask,
    first_group: usize,
    rotate: impl Fn(usize, u64) -> bool,
) -> Result<Option<usize>> {
    let id = task.task_id;
    let snapshot = task_snapshot(id).await?;
    if snapshot.pause_requested {
        return Ok(None);
    }
    let previous = snapshot.last_scanned_message_id.unwrap_or(0);
    let validate_through = snapshot
        .pending_scan_through
        .filter(|_| task.rules.publish_mode == "none");
    let batches = match validate_through {
        Some(through) => selected_plans(&snapshot.task, &snapshot.records, |r| {
            needs_batch(task, r) || pending_copy(&snapshot, r, through)
        }),
        None => plan_batches(&snapshot.task, &snapshot.records),
    };
    drop(snapshot);
    let journal = TaskJournal {
        task_id: id,
        checkpoints: &CHECKPOINTS,
    };
    // Plans are ordered by their first record. Keep whole albums together,
    // and never rehash the same local copies in every turn of a long task.
    let remaining = batches
        .into_iter()
        .skip_while(|p| p.members[0] < first_group);
    let mut bytes = 0u64;
    for (completed, plan) in remaining.enumerate() {
        if !is_running(id).await {
            break;
        }
        if rotate(completed, bytes) {
            return Ok(Some(plan.members[0]));
        }
        // Forwarded videos can be gigabytes each. Never wait for the entire
        // history window before delivering and cleaning up the first album.
        if !plan.downloads.is_empty() {
            download_positions(task, &plan.downloads).await?;
        }
        let Some((mut batch, cancel)) = registry::read(id, |s| {
            s.accepting_work()
                .then(|| (plan.records(&s.records), s.download_cancel.clone()))
        })
        .await?
        else {
            break;
        };
        for record in &batch {
            bytes = bytes.saturating_add(record.size.unwrap_or(u64::MAX));
        }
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
            media_pipeline::interruptible(
                cancel,
                Box::pin(media_pipeline::process_and_publish(
                    task, &mut batch, &journal,
                )),
            )
            .await
        }
        .await;
        match result {
            Ok(false) => break,
            Ok(true) => cleanup_batch(task, &mut batch, &journal).await?,
            Err(error) => {
                registry::update(id, |s| {
                    record_failure(s, &batch, &error);
                    Ok(())
                })
                .await?;
                return Err(error.error);
            }
        }
    }
    Ok(None)
}

// A saved transfer status may outlive the file. Only inspect the uncommitted
// window, including the initial history scan, never the older monitor history.
pub(super) fn verify_batch_files(snapshot: &DownloadSnapshot, through: i32) -> Result<()> {
    let task = &snapshot.task;
    let previous = snapshot.last_scanned_message_id.unwrap_or(0);
    receipts::validate(task, snapshot.records.iter())?;
    let active = super::daily::active(task, snapshot.records.len());
    // A source file or a staging marker cannot substitute for a delivery.
    for record in active
        .clone()
        .map(|i| &snapshot.records[i])
        .filter(|r| r.message_id > previous && r.message_id <= through)
    {
        if record.publish_in_progress
            || needs_primary(record, &task.rules)
            || needs_preview(record, &task.rules)
            || needs_vaultdash_import(record, &task.rules)
        {
            return Err(Error::Message(format!(
                "消息 {} 尚未收到完整回执，已保留进度，请核对目标群组",
                record.message_id
            )));
        }
    }
    if task.rules.publish_mode == "forward" {
        return Ok(());
    }
    let cleanup = cleanup_enabled(&task.rules);
    for record in active.map(|i| &snapshot.records[i]) {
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
