//! Release durable terminal histories without discarding recovery information.
use super::records::{needs_batch, transfer_pending};
use super::recovery::normalize_snapshot;
use super::registry::ReceiptCounts;
use crate::common::error::{Error, Result};
use crate::model::tg::download_persistence::DownloadSnapshot;
use crate::service::tg::receipts;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Summary {
    pub(super) record_count: usize,
    pub(super) receipts: ReceiptCounts,
    fingerprint: [u8; 32],
}

fn stopped_monitor(snapshot: &DownloadSnapshot) -> bool {
    let task = &snapshot.task;
    let Some(cursor) = snapshot.last_scanned_message_id else {
        return false;
    };
    if !task.monitor
        || !matches!(task.status.as_str(), "paused" | "error")
        || task.target_count as usize != snapshot.records.len()
        || cursor <= 0
        || task.current_message_id.is_some()
        || task.current_file_name.is_some()
        || (snapshot.pause_requested && task.status != "paused")
    {
        return false;
    }
    let mut ids = HashSet::new();
    let mut messages = HashSet::new();
    for r in snapshot.records.iter() {
        if !matches!(r.status.as_str(), "downloaded" | "skipped")
            || r.message_id <= 0
            || r.message_id > cursor
            || r.record_id == 0
            || r.record_id == u64::MAX
            || !ids.insert(r.record_id)
            || !messages.insert(r.message_id)
            || r.error.is_some()
            || needs_batch(task, r)
            || (!r.preview_published
                && (r.preview_frames_sent > 0
                    || r.preview_root_message_id.is_some()
                    || r.preview_reply_to_message_id.is_some()))
            || (!r.cover_published && r.cover_frames_sent > 0)
        {
            return false;
        }
    }
    true
}

pub(super) fn summarize(snapshot: &DownloadSnapshot) -> Option<Summary> {
    let task = &snapshot.task;
    if snapshot.history_scan.is_some()
        || snapshot.pending_scan_through.is_some()
        || snapshot.records.is_empty()
        || !(task.status == "completed" && !task.monitor && !snapshot.pause_requested
            || stopped_monitor(snapshot))
        || snapshot
            .records
            .iter()
            .any(|r| transfer_pending(r) || r.publish_in_progress)
        || receipts::validate(task, snapshot.records.iter()).is_err()
    {
        return None;
    }
    Some(Summary {
        record_count: snapshot.records.len(),
        receipts: ReceiptCounts::read(&snapshot.records, task),
        fingerprint: snapshot.fingerprint().ok()?,
    })
}

pub(super) async fn after_save(snapshot: &DownloadSnapshot) -> Option<Summary> {
    if !matches!(
        snapshot.task.status.as_str(),
        "completed" | "paused" | "error"
    ) {
        return None;
    }
    let snapshot = snapshot.clone();
    tokio::task::spawn_blocking(move || summarize(&snapshot))
        .await
        .ok()
        .flatten()
}

// Both cold details and manual continuation must use the same validation.
// The caller holds the task writer, never the global registry guard.
pub(super) async fn verify(saved: DownloadSnapshot, expected: Summary) -> Result<DownloadSnapshot> {
    tokio::task::spawn_blocking(move || {
        if summarize(&saved) != Some(expected) {
            return Err(Error::Message(
                "下载任务历史与摘要不一致，已保持停止，请核对快照".into(),
            ));
        }
        Ok(normalize_snapshot(saved))
    })
    .await
    .map_err(|e| Error::Message(format!("下载任务历史核对中断: {e}")))?
}
