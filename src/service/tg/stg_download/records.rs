//! Validate and merge frozen record identities, delivery intents and receipts.

use super::registry::DownloadTaskState;
use super::source::check_monitor_destinations;
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask, TgMediaItem};
use crate::model::tg::args::atg_download_template::TgTemplateRules;
use crate::model::tg::download_persistence::HistoryScan;
use crate::service::tg::delivery_error::DeliveryFailure;
use crate::service::tg::media_files::{cleanup_enabled, owned_paths};
use crate::service::tg::media_pipeline::{
    needs_preview, needs_primary, needs_processing, needs_vaultdash_import,
};
use crate::service::tg::receipts;
use std::collections::HashSet;

pub(super) fn has_cleanup_receipt(rules: &TgTemplateRules, record: &TgDownloadRecord) -> bool {
    let confirmed = receipts::confirmed(&record.published_message_ids);
    if !confirmed || record.publish_in_progress {
        return false;
    }
    if needs_vaultdash_import(record, rules) {
        return false;
    }
    if rules.publish_mode == "cover_reply" && record.media_type != "video" {
        return record.media_type == "image"
            && record.cover_published
            && (record.cover_image_confirmed || record.cover_image_reply);
    }
    !rules.preview_enabled || record.media_type != "video" || receipts::preview_confirmed(record)
}

pub(super) fn pending_forward_download(task: &TgDownloadTask, record: &TgDownloadRecord) -> bool {
    task.rules.publish_mode == "forward" && record.forward_via_upload && transfer_pending(record)
}

pub(super) fn needs_batch(task: &TgDownloadTask, record: &TgDownloadRecord) -> bool {
    if task.settled(record.message_id) {
        return false;
    }
    if pending_forward_download(task, record) {
        return true;
    }
    let rules = &task.rules;
    matches!(record.status.as_str(), "downloaded" | "skipped")
        && (needs_primary(record, rules)
            || needs_preview(record, rules)
            || needs_processing(record, rules)
            || needs_vaultdash_import(record, rules)
            || (cleanup_enabled(rules)
                && (rules.publish_mode != "forward" || record.forward_via_upload)
                && has_cleanup_receipt(rules, record)
                && owned_paths(task, record).next().is_some()))
}

pub(super) fn record_failure(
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

pub(super) fn merge_batch(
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
            || current.source_tg_video != record.source_tg_video
            || current.source_cover_cached != record.source_cover_cached
            || (current.cover_image_reply && !record.cover_image_reply)
            || (current.sent_as_document && !record.sent_as_document)
            || current.media_type != record.media_type
            || current.grouped_id != record.grouped_id
            || current.published_album_id.is_some()
                && current.published_album_id != record.published_album_id
            || current.preview_album_id.is_some()
                && current.preview_album_id != record.preview_album_id
            || current.preview_reply_to_message_id.is_some()
                && current.preview_reply_to_message_id != record.preview_reply_to_message_id
            || current
                .cover_media_groups
                .iter()
                .any(|(id, group)| record.cover_media_groups.get(id) != Some(group))
            || current.vaultdash_import.as_ref().is_some_and(|old| {
                record.vaultdash_import.as_ref().is_none_or(|new| {
                    old.api_id != new.api_id
                        || old.request_id != new.request_id
                        || old.request != new.request
                        || old.resource_id.is_some() && old.resource_id != new.resource_id
                        || old.share_url.is_some() && old.share_url != new.share_url
                })
            })
            || !record
                .published_message_ids
                .starts_with(&current.published_message_ids)
            || !record
                .cover_message_ids
                .starts_with(&current.cover_message_ids)
            || !record
                .preview_frame_message_ids
                .starts_with(&current.preview_frame_message_ids)
            || current.preview_root_message_id.is_some()
                && current.preview_root_message_id != record.preview_root_message_id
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
    state
        .receipt_index
        .as_mut()
        .map_err(|error| Error::Message(error.clone()))?
        .extend(&state.task, batch)?;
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

pub(super) fn transfer_pending(record: &TgDownloadRecord) -> bool {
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
#[cfg(test)]
pub(super) fn stage_downloads(
    state: &mut DownloadTaskState,
    items: Vec<TgMediaItem>,
    scanned_through: Option<i32>,
    via_upload: bool,
) -> Result<Vec<usize>> {
    stage_page(state, items, scanned_through, via_upload, None)
}

#[cfg(test)]
pub(super) fn stage_page(
    state: &mut DownloadTaskState,
    items: Vec<TgMediaItem>,
    scanned_through: Option<i32>,
    via_upload: bool,
    before: Option<i32>,
) -> Result<Vec<usize>> {
    stage_page_at(
        state,
        items,
        scanned_through,
        via_upload,
        before,
        &"2026-01-01T00:00:00Z".parse().unwrap(),
    )
}

pub(super) fn stage_page_at(
    state: &mut DownloadTaskState,
    mut items: Vec<TgMediaItem>,
    scanned_through: Option<i32>,
    via_upload: bool,
    before: Option<i32>,
    now: &chrono::DateTime<chrono::FixedOffset>,
) -> Result<Vec<usize>> {
    let old = state.history_scan;
    let resumed = state.pending_scan_through.is_some();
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
        let created_at = now.to_rfc3339();
        let records = state.record_version.edit(&mut state.records);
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
                source_tg_video: item.source_tg_video,
                source_cover_cached: false,
                file_name: item.file_name.clone(),
                original_file_name: item.file_name,
                local_path: None,
                processed_path: None,
                processed_size: None,
                checksum: None,
                checksum_algorithm: None,
                published_message_ids: Vec::new(),
                published_album_id: None,
                vaultdash_import: None,
                cover_media_groups: Default::default(),
                sent_as_document: false,
                cover_message_ids: Vec::new(),
                preview_frame_message_ids: Vec::new(),
                publish_root_message_id: None,
                cover_published: false,
                without_cover: false,
                cover_image_confirmed: false,
                cover_image_reply: false,
                cover_frames_sent: 0,
                publish_in_progress: false,
                preview_published: false,
                preview_root_message_id: None,
                preview_reply_to_message_id: None,
                preview_album_id: None,
                preview_frames_sent: 0,
                media_type: item.media_type,
                caption: item.caption,
                caption_entities: item.caption_entities,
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
            records.reverse_from(start);
            for (position, record) in records.iter().enumerate().skip(start) {
                state.record_positions.insert(record.message_id, position);
            }
        }
        if state.records.len() > start {
            state.pending_scan_through = Some(page.newest);
        }
    }
    if !resumed {
        if let Some(cursor) = super::daily::cursor(&state.task) {
            // Filtered messages also advance the intake cursor. Never fetch
            // them again just because today's allowance has been exhausted.
            state.pending_scan_through = Some(cursor.max(scanned_through.unwrap_or(cursor)));
        }
        super::daily::stage(state, start, now.date_naive())?;
    }
    // Legacy snapshots may contain failed transfers outside the latest scan.
    let mut positions = pending_positions(state, 0);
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

pub(super) fn pending_positions(state: &DownloadTaskState, from: usize) -> Vec<usize> {
    let active = super::daily::active(&state.task, state.records.len());
    (from.max(active.start)..active.end)
        .filter(|&position| transfer_pending(&state.records[position]))
        .collect()
}

pub(super) fn finish_current_download(state: &mut DownloadTaskState, position: usize) {
    state.active_downloads.remove(&position);
    let active = state
        .active_downloads
        .last()
        .and_then(|&pos| state.records.get(pos));
    state.task.current_message_id = active.map(|record| record.message_id);
    state.task.current_file_name = active.map(|record| record.original_file_name.clone());
}

pub(super) fn start_download(
    state: &mut DownloadTaskState,
    position: usize,
) -> Result<Option<(TgDownloadRecord, tokio_util::sync::CancellationToken)>> {
    if !state.accepting_work() {
        return Ok(None);
    }
    if !super::daily::active(&state.task, state.records.len()).contains(&position) {
        return Err(Error::Message("消息未进入当前下载批次，已阻止下载".into()));
    }
    let record = state
        .record_version
        .edit(&mut state.records)
        .get_mut(position)
        .ok_or_else(|| Error::not_found("下载记录不存在"))?;
    state.active_downloads.insert(position);
    record.status = "downloading".into();
    record.error = None;
    state.task.current_message_id = Some(record.message_id);
    state.task.current_file_name = Some(record.original_file_name.clone());
    Ok(Some((record.clone(), state.download_cancel.clone())))
}

pub(super) enum DownloadOutcome<'a> {
    Cached {
        path: String,
        size: u64,
    },
    Downloaded {
        item: &'a TgMediaItem,
        source_cover_cached: bool,
        size: Option<u64>,
    },
    Paused,
    Failed(String),
}

pub(super) fn end_download(
    state: &mut DownloadTaskState,
    position: usize,
    expected: &TgDownloadRecord,
    outcome: DownloadOutcome<'_>,
) -> Result<()> {
    let record = state
        .record_version
        .edit(&mut state.records)
        .get_mut(position)
        .filter(|r| r.record_id == expected.record_id && r.message_id == expected.message_id)
        .ok_or_else(|| Error::Message("下载结果与冻结记录不匹配".into()))?;
    match outcome {
        DownloadOutcome::Cached { path, size } => {
            record.source_cover_cached = false;
            record.status = "skipped".into();
            record.deduplicated = true;
            record.size = Some(size);
            record.local_path = Some(path);
            state.task.deduplicated_count += 1;
        }
        DownloadOutcome::Downloaded {
            item,
            size,
            source_cover_cached,
        } => {
            record.source_cover_cached = source_cover_cached;
            record.status = "downloaded".into();
            record.source_media = item.source_media;
            record.source_tg_video = item.source_tg_video;
            record.local_path = Some(item.file_name.clone());
            record.file_name = std::path::Path::new(&item.file_name)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| item.file_name.clone());
            record.size = size;
            state.task.downloaded_count += 1;
        }
        DownloadOutcome::Paused => record.status = "pending".into(),
        DownloadOutcome::Failed(error) => {
            record.status = "failed".into();
            record.error = Some(error);
        }
    }
    finish_current_download(state, position);
    Ok(())
}
