//! Rebuild volatile indexes and apply legacy snapshot compatibility before admission.

use super::registry::{self, DownloadTaskState};
use super::runner;
use super::source::check_monitor_destinations;
use super::state::{seed_cursor, validate_history_scan, INCOMPLETE_DELIVERY};
use crate::common::error::Result;
use crate::model::tg::args::atg_download::{
    default_download_threads, TgDownloadRecord, TgDownloadTask,
};
use crate::model::tg::args::atg_download_template::TgTemplateRules;
use crate::model::tg::download_persistence::{DownloadSnapshot, TgDownloadPersistence};
use crate::model::tg::record_history::RecordHistory;
use crate::service::tg::media_pipeline::{needs_preview, needs_primary, needs_vaultdash_import};
use crate::service::tg::receipts;
use std::collections::HashSet;
use std::sync::Arc;

// Older builds could reject cleanup after a successful manual retry because
// the batch copy still carried the old in-flight marker. Only revise the
// diagnostic when every attempted forward has a distinct durable receipt.
fn confirmed_forward_retry(records: &RecordHistory) -> bool {
    let mut receipts = HashSet::new();
    for record in records.iter() {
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
    records: &RecordHistory,
) {
    task.current_message_id = None;
    task.current_file_name = None;
    if let Err(err) = receipts::validate(task, records.iter()) {
        task.status = "error".into();
        task.error = Some(err.to_string());
        return;
    }
    let interrupted = matches!(task.status.as_str(), "running" | "pausing");
    let sending = task.rules.publish_mode != "none" || task.rules.preview_enabled;
    let pending = |record: &TgDownloadRecord| {
        record.publish_in_progress
            || (!task.settled(record.message_id)
                && matches!(record.status.as_str(), "downloaded" | "skipped")
                && (needs_primary(record, &task.rules)
                    || needs_preview(record, &task.rules)
                    || needs_vaultdash_import(record, &task.rules)))
    };
    if sending && (interrupted || records.iter().any(pending)) {
        // Keep the actionable diagnosis on restore. A missing upload part is
        // not a receipt, and the task must remain stopped until manual review.
        // A later checkpoint failure can mask the member error in the task
        // header. Restore that detail once, retaining the checkpoint error too.
        let detail = records.iter().find_map(|record| {
            record
                .error
                .as_deref()
                .filter(|e| e.contains("FILE_PART_MISSING") && pending(record))
        });
        if let Some(detail) = detail {
            task.error = Some(match task.error.take().filter(|old| !old.is_empty()) {
                Some(old) if old.contains(detail) => old,
                Some(old) if !detail.contains(&old) => format!("{old}。{detail}"),
                _ => detail.to_owned(),
            });
        }
        let missing_part = task
            .error
            .as_deref()
            .is_some_and(|e| e.contains("FILE_PART_MISSING"));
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

pub(super) fn normalize_snapshot(snapshot: DownloadSnapshot) -> DownloadSnapshot {
    let mut task = snapshot.task;
    // Corrupt legacy headers must not request unlimited chunk concurrency.
    // Missing fields already deserialize to the same safe default.
    if !(1..=16).contains(&task.download_threads) {
        task.download_threads = default_download_threads();
    }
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
    // Only legacy snapshots need cover inference. A template boundary is
    // written after normalization, so a new cover mode cannot alter old rows.
    if task.template_history.is_empty() && task.rules.group_mode != "message" {
        reconcile_cover_reply_records(&task.rules, &mut records);
    }
    for record in records.iter_mut() {
        if record.status == "downloading" {
            record.status = if record.local_path.is_some() {
                "downloaded".into()
            } else {
                "pending".into()
            };
        }
    }
    restore_status(&mut task, snapshot.pause_requested, &records);
    if let Err(err) = super::daily::validate(&task, &records, snapshot.pending_scan_through)
        .and_then(|()| {
            validate_history_scan(
                snapshot.history_scan,
                snapshot.last_scanned_message_id,
                snapshot.pending_scan_through,
                &records,
            )
        })
    {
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
    DownloadSnapshot {
        task,
        records: Arc::new(records),
        last_scanned_message_id,
        ..snapshot
    }
}

pub(super) fn restore_snapshot(snapshot: DownloadSnapshot) -> DownloadTaskState {
    // Hash the durable representation before legacy normalization. An interrupted
    // transfer must not become eligible merely because recovery fixed its status.
    let summary = super::archive::summarize(&snapshot);
    let status = snapshot.task.status.clone();
    let mut snapshot = normalize_snapshot(snapshot);
    if let Some(summary) = summary.filter(|_| status == snapshot.task.status) {
        // Avoid building a transient message index just to throw it away.
        snapshot.records = Arc::default();
        let mut archived = DownloadTaskState::from_snapshot(snapshot);
        drop(archived.archive(summary));
        return archived;
    }
    DownloadTaskState::from_snapshot(snapshot)
}

pub async fn restore_tasks() -> Result<()> {
    let loaded = TgDownloadPersistence::visit_saved(|snapshot| async move {
        // Normalize one task at a time before registration. No DB connection or
        // registry guard is held while rebuilding indexes and counting receipts.
        let state = tokio::task::spawn_blocking(move || restore_snapshot(snapshot))
            .await
            .map_err(|e| crate::common::error::Error::Message(format!("下载任务恢复中断: {e}")))?;
        registry::register(state).await
    })
    .await?;
    if loaded == 0 {
        return Ok(());
    }
    super::template_sync::restore().await;
    runner::ensure_task_worker();
    runner::schedule_ready().await;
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

pub(super) fn reconcile_cover_reply_records(rules: &TgTemplateRules, records: &mut RecordHistory) {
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
                && receipts::confirmed(&record.published_message_ids)
        })
        .filter_map(|record| record.grouped_id)
        .collect::<HashSet<_>>();
    for record in records.iter_mut() {
        let group_id = record.grouped_id;
        if group_id.is_some_and(|id| completed_groups.contains(&id) && possible_root.contains(&id))
        {
            record.cover_published = true;
        }
    }
}
