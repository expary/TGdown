//! A task owns a FIFO of matched source messages. Scanning appends metadata to
//! its segmented history. Only a whole, budgeted prefix may enter file transfer.
use super::registry::DownloadTaskState;
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDailyQueue, TgDownloadTask};
use crate::model::tg::record_history::RecordHistory;
use crate::service::tg::media_pipeline::{needs_preview, needs_primary};
use chrono::{Local, NaiveDate};

pub(super) fn today() -> NaiveDate {
    Local::now().date_naive()
}

pub(super) fn cursor(task: &TgDownloadTask) -> Option<i32> {
    task.daily.and_then(|queue| queue.cursor)
}

pub(super) fn view(task: &TgDownloadTask, day: NaiveDate) -> Option<TgDailyQueue> {
    task.rules.daily_limit()?;
    let mut queue = task.daily?;
    if day > queue.day && queue.admitted == 0 {
        queue.used = 0;
        queue.day = day;
    }
    Some(queue)
}

pub(super) fn ready(task: &TgDownloadTask, day: NaiveDate) -> bool {
    let (Some(queue), Some(limit)) = (view(task, day), task.rules.daily_limit()) else {
        return false;
    };
    queue.queued > 0 && limit > 0 && queue.next_group.min(limit) <= limit.saturating_sub(queue.used)
}

/// The queue is stored after the active prefix. Records before that prefix
/// may have been cleaned up days ago. Never reopen them to complete a group.
pub(super) fn active(task: &TgDownloadTask, len: usize) -> std::ops::Range<usize> {
    let Some(q) = task.daily.filter(|_| task.rules.daily_limit().is_some()) else {
        return 0..len;
    };
    let end = len.saturating_sub(q.queued);
    end.saturating_sub(q.admitted)..end
}

fn invalid() -> Error {
    Error::Message("每日转发队列与任务记录不符，已停止调度，请核对任务快照".into())
}

// Scanning keeps the selected members of a Telegram album contiguous, even
// across history pages. An album never consumes tomorrow's allowance today.
fn group_len(records: &RecordHistory, index: usize, albums: bool) -> usize {
    if index >= records.len() {
        return 0;
    }
    let Some(id) = records[index].grouped_id.filter(|_| albums) else {
        return 1;
    };
    (index..records.len())
        .take_while(|&i| records[i].grouped_id == Some(id))
        .count()
}

pub(super) fn validate(
    task: &TgDownloadTask,
    records: &RecordHistory,
    frozen: Option<i32>,
) -> Result<()> {
    let queue = task.daily;
    let queued = queue.map_or(0, |q| q.queued);
    let Some(start) = records.len().checked_sub(queued) else {
        return Err(invalid());
    };
    if let Some(q) = queue {
        if q.admitted > start
            || (q.queued > 0) != q.cursor.is_some()
            || q.admitted > task.rules.daily_limit().unwrap_or_default()
            || (q.admitted > 0 && frozen.is_none())
            || (queued > 0
                && (task.rules.daily_limit().is_none() || q.cursor.is_none_or(|id| id <= 0)))
            || q.next_group != group_len(records, start, task.rules.group_mode != "message")
        {
            return Err(invalid());
        }
    }
    for (pos, record) in records.iter().enumerate() {
        if (pos >= start) != (record.status == "queued")
            || pos >= start
                && (record.publish_in_progress
                    || !record.published_message_ids.is_empty()
                    || record.preview_published
                    || record.preview_reply_to_message_id.is_some()
                    || record.message_id > cursor(task).unwrap_or_default())
        {
            return Err(invalid());
        }
    }
    Ok(())
}

/// Re-evaluate the head after an edit without changing the positions or
/// previous reservations of an already stored queue.
pub(super) fn regroup(task: &mut TgDownloadTask, records: &RecordHistory) -> Result<()> {
    if let Some(q) = task.daily.as_mut() {
        q.next_group = group_len(
            records,
            records.len().checked_sub(q.queued).ok_or_else(invalid)?,
            task.rules.group_mode != "message",
        );
    }
    Ok(())
}

/// Called under the task writer before a durable freeze. A retry already has
/// a frozen selection and never spends the same day's allowance twice.
pub(super) fn stage(state: &mut DownloadTaskState, start: usize, day: NaiveDate) -> Result<()> {
    let Some(limit) = state.task.rules.daily_limit() else {
        return Ok(());
    };
    if limit == 0 {
        return Err(invalid());
    }
    let end = state.records.len();
    if start == end && cursor(&state.task).is_none() {
        return Ok(());
    }
    let mut q = state.task.daily.unwrap_or(TgDailyQueue {
        day,
        used: 0,
        queued: 0,
        next_group: 0,
        cursor: None,
        admitted: 0,
    });
    if q.admitted != 0 {
        return Err(invalid());
    }
    if day > q.day {
        q.used = 0;
        q.day = day;
    }
    let through = state
        .pending_scan_through
        .or(q.cursor)
        .ok_or_else(invalid)?;
    let first = start.checked_sub(q.queued).ok_or_else(invalid)?;
    let albums = state.task.rules.group_mode != "message";
    let mut position = first;
    while position < end {
        // Keep an album intact when it fits on a fresh day. An album larger
        // than a whole day's limit would otherwise block the FIFO forever.
        let size = group_len(&state.records, position, albums).min(limit);
        if size > limit.saturating_sub(q.used) {
            break;
        }
        position += size;
        q.used += size;
    }
    q.admitted = position - first;
    q.queued = end - position;
    q.next_group = group_len(&state.records, position, albums);
    q.cursor = (q.queued > 0).then_some(through);
    // Touch only the old entries becoming active and the new deferred tail.
    // Existing waiting blocks retain their encoded representation and digest.
    if first < position.min(start) || position.max(start) < end {
        let records = state.record_version.edit(&mut state.records);
        for i in first..position.min(start) {
            records[i].status = "pending".into();
        }
        for i in position.max(start)..end {
            records[i].status = "queued".into();
        }
    }
    state.pending_scan_through = (q.admitted > 0).then_some(through);
    state.task.daily = Some(q);
    Ok(())
}

/// A large download, a pause or the configured send interval can straddle
/// midnight. Charge the outstanding part of the frozen prefix to the new day
/// in the very same checkpoint as the send intent.
pub(super) fn before_send(state: &mut DownloadTaskState, day: NaiveDate) -> Result<()> {
    let Some(mut q) = state.task.daily else {
        return Ok(());
    };
    if day <= q.day || q.admitted == 0 {
        return Ok(());
    }
    let end = state
        .records
        .len()
        .checked_sub(q.queued)
        .ok_or_else(invalid)?;
    let start = end.checked_sub(q.admitted).ok_or_else(invalid)?;
    q.day = day;
    q.used = (start..end)
        .filter(|&i| {
            let record = &state.records[i];
            if state.task.rules.publish_mode == "none" {
                needs_preview(record, &state.task.rules)
            } else {
                needs_primary(record, &state.task.rules)
            }
        })
        .count();
    if q.used > state.task.rules.daily_limit().unwrap_or_default() {
        return Err(invalid());
    }
    state.task.daily = Some(q);
    Ok(())
}
