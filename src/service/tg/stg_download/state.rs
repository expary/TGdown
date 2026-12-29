//! Task eligibility, pause requests, recovery guards and cursor transitions.

use super::daily;
use super::records::{needs_batch, transfer_pending};
use super::registry::DownloadTaskState;
use super::source::check_monitor_destinations;
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::TgDownloadTask;
use crate::model::tg::download_persistence::{DownloadSnapshot, HistoryScan};
use crate::model::tg::record_history::RecordHistory;

pub(super) fn needs_monitor_seed(task: &TgDownloadTask, cursor: Option<i32>) -> bool {
    task.monitor && task.rules.download_mode == "monitor" && cursor.is_none()
}

// Telegram IDs start at one. Zero is an initialized empty dialog.
pub(super) fn seed_cursor(latest: Option<i32>) -> Option<i32> {
    Some(latest.unwrap_or(0))
}

pub(super) const INCOMPLETE_DELIVERY: &str = "发布回执不完整，保留整组文件，请先核对目标群组";

pub(super) fn validate_history_scan(
    history: Option<HistoryScan>,
    cursor: Option<i32>,
    pending: Option<i32>,
    records: &RecordHistory,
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

pub(super) fn should_schedule_task(status: &str, monitor: bool) -> bool {
    status == "pending" || (monitor && status == "monitoring")
}

/// First unstarted position in a frozen selection. A pause, crash or failed
/// save falls back to rebuilding the plan from durable records and receipts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NextTurn {
    Files(usize),
    Groups(usize),
}

pub(super) struct Cycle {
    pub(super) next_turn: Option<NextTurn>,
    pub(super) cancel: tokio_util::sync::CancellationToken,
    pub(super) task: TgDownloadTask,
    pub(super) pending_scan_through: Option<i32>,
    pub(super) history_scan: Option<HistoryScan>,
    pub(super) after_message_id: Option<i32>,
    pub(super) seed_monitor_cursor: bool,
    pub(super) was_monitoring: bool,
}

pub(super) fn admit(state: &mut DownloadTaskState) -> Option<Cycle> {
    if !can_start(state) {
        return None;
    }
    let intake = daily::cursor(&state.task);
    let cursor = intake.or(state.last_scanned_message_id);
    let seed_monitor_cursor =
        state.pending_scan_through.is_none() && needs_monitor_seed(&state.task, cursor);
    let after_message_id = cursor.filter(|_| state.task.monitor);
    // Drain a ready inbox without rescanning history or depending on a new
    // message. With no room left, monitors still poll beyond the intake cursor.
    let resume = state
        .pending_scan_through
        .or_else(|| intake.filter(|_| daily::ready(&state.task, daily::today())));
    let was_monitoring = after_message_id.is_some() && state.task.status == "monitoring";
    state.running = true;
    state.task.status = "running".into();
    state.task.error = None;
    Some(Cycle {
        next_turn: state.next_turn.take(),
        cancel: state.download_cancel.clone(),
        task: state.task.clone(),
        pending_scan_through: resume,
        history_scan: state.history_scan,
        after_message_id,
        seed_monitor_cursor,
        was_monitoring,
    })
}

pub(super) fn check_delete(state: &DownloadTaskState) -> Result<()> {
    if state.running {
        return Err(Error::bad_request(
            "任务正在运行，请先暂停并等待任务停止后再删除",
        ));
    }
    Ok(())
}

pub(super) fn apply_control(
    state: &mut DownloadTaskState,
    saved: DownloadSnapshot,
) -> TgDownloadTask {
    state.next_turn = None;
    state.pause_requested = saved.pause_requested;
    if state.pause_requested {
        state.download_cancel.cancel();
    } else {
        state.download_cancel = Default::default();
    }
    // The worker may have stopped during an outage. A late confirmation of
    // its pause must not strand it in pausing or erase its stop reason.
    if state.running || saved.task.status != "pausing" {
        state.task.status = saved.task.status;
        state.task.error = saved.task.error;
    }
    state.task.clone()
}

pub(super) fn pause_transition(state: &DownloadTaskState, pause: bool) -> Result<DownloadSnapshot> {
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
        daily::validate(&state.task, &state.records, state.pending_scan_through)?;
        state
            .receipt_index
            .as_ref()
            .map_err(|error| Error::Message(error.clone()))?;
        validate_history_scan(
            state.history_scan,
            state.last_scanned_message_id,
            state.pending_scan_through,
            &state.records,
        )?;
    }
    let mut snapshot = state.writable_snapshot()?;
    snapshot.task.status = match (pause, state.running) {
        (true, true) => "pausing",
        (true, false) => "paused",
        (false, _)
            if !state.task.monitor
                && state.last_scanned_message_id.is_some()
                && daily::cursor(&state.task).is_none()
                && !state.batch_in_progress()
                && state.task.template_revision.is_some() =>
        {
            "completed"
        }
        (false, _) => "pending",
    }
    .into();
    snapshot.pause_requested = pause;
    snapshot.task.error = None;
    Ok(snapshot)
}

/// Only the resident scheduling status changes. The latest successful progress
/// checkpoint remains authoritative on restart, including the frozen cursor,
/// daily reservations and any receipts. Never finalize a partial selection.
pub(super) fn yield_frozen(state: &mut DownloadTaskState, next: NextTurn) -> bool {
    if !state.accepting_work()
        || state.pending_scan_through.is_none()
        || !state.active_downloads.is_empty()
        || state.task.status != "running"
    {
        return false;
    }
    state.next_turn = Some(next);
    state.running = false;
    state.task.status = "pending".into();
    true
}

pub(super) fn finish_idle_monitor(state: &mut DownloadTaskState) -> bool {
    if !state.accepting_work()
        || state.pending_scan_through.is_some()
        || daily::ready(&state.task, daily::today())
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

pub(super) fn can_start(state: &DownloadTaskState) -> bool {
    !state.running
        && state.pending_control.is_none()
        && state.archived.is_none()
        && !state.pause_requested
        && state.template_error.is_none()
        && (state.pending_template.is_none() || state.batch_in_progress())
        && (state.task.monitor
            || state.pending_scan_through.is_some()
            || daily::cursor(&state.task).is_none()
            || daily::ready(&state.task, daily::today()))
        && should_schedule_task(&state.task.status, state.task.monitor)
}

pub(super) fn end_snapshot(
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
            // A cancelled initial scan has no cursor. Only a completed seed
            // (including an explicitly empty channel at 0) may survive pause.
            if !snapshot.pause_requested || (seeding && cursor.is_some()) {
                let through = snapshot.pending_scan_through.take().or(cursor);
                if let Some(queue) = task.daily.as_mut() {
                    queue.admitted = 0;
                }
                // Keep the committed delivery cursor behind undelivered rows.
                // Intake has its own durable cursor until the queue drains.
                if daily::cursor(task).is_none() {
                    snapshot.last_scanned_message_id = through
                        .or(snapshot.last_scanned_message_id)
                        .or(task.monitor.then_some(0));
                }
            }
            task.status = if snapshot.pause_requested {
                "paused"
            } else if task.monitor {
                "monitoring"
            } else if daily::cursor(task).is_some() {
                "pending"
            } else {
                "completed"
            }
            .into();
        }
    }
    snapshot
}

pub(super) fn apply_completion(
    state: &mut DownloadTaskState,
    snapshot: DownloadSnapshot,
    saved: &Result<()>,
) {
    match saved {
        Ok(()) => {
            state.running = false;
            if matches!(snapshot.task.status.as_str(), "completed" | "monitoring") {
                state.legacy_batch = false;
            }
            state.task = snapshot.task;
            state.last_scanned_message_id = snapshot.last_scanned_message_id;
            state.pending_scan_through = snapshot.pending_scan_through;
            state.history_scan = snapshot.history_scan;
        }
        Err(error) => stop_after_failed_save(state, error),
    }
}

pub(super) fn stop_after_failed_save(state: &mut DownloadTaskState, error: &Error) {
    state.running = false;
    state.task.status = "error".into();
    state.task.current_file_name = None;
    state.task.current_message_id = None;
    state.task.error = Some(format!(
        "保存任务进度失败，已停止自动执行。请核对发送结果后手动继续。{error}"
    ));
}

#[cfg(test)]
mod tests;
