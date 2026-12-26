//! Rebuild volatile indexes and apply legacy snapshot compatibility before admission.

use super::registry::{DownloadTaskState, DOWNLOAD_TASKS};
use super::runner::{ensure_task_worker, schedule_task};
use super::state::{
    check_monitor_destinations, seed_cursor, should_schedule_task, validate_history_scan,
    INCOMPLETE_DELIVERY,
};
use crate::common::error::Result;
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask};
use crate::model::tg::args::atg_download_template::TgTemplateRules;
use crate::model::tg::download_persistence::{DownloadSnapshot, TgDownloadPersistence};
use crate::service::tg::media_pipeline::{needs_preview, needs_primary};
use std::collections::HashSet;
use std::sync::Arc;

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

pub(super) fn restore_status(
    task: &mut TgDownloadTask,
    pause_requested: bool,
    records: &[TgDownloadRecord],
) {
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

pub(super) fn restore_snapshot(snapshot: DownloadSnapshot) -> DownloadTaskState {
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

pub(super) fn restored_task_status<'a>(status: &'a str, publish_mode: &str) -> &'a str {
    if !matches!(status, "running" | "pausing") {
        return status;
    }
    if publish_mode == "none" {
        "pending"
    } else {
        "error"
    }
}

pub(super) fn reconcile_cover_reply_records(
    rules: &TgTemplateRules,
    records: &mut [TgDownloadRecord],
) {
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
