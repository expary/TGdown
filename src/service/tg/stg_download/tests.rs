use super::queries;
use super::{delivery, fetch, records, recovery, registry, runner, scanning, source, state};
use super::{
    fetch::{media_download_lock, run_bounded_operations},
    recovery::{reconcile_cover_reply_records, restored_task_status},
    scanning::{filter_task_group, normalized_order, scan_ascending, task_media_matches},
    source::ensure_message_peer,
    state::should_schedule_task,
};
use crate::common::error::Result;
use crate::model::tg::args::atg_download::TgMediaIdentity;
use crate::model::tg::args::atg_download::{
    TgDownloadRecord, TgDownloadTask, TgMediaItem, TgMediaScan,
};
use crate::model::tg::args::atg_download_template::TgTemplateRules;
use crate::model::tg::download_persistence::DownloadSnapshot;
use crate::model::tg::download_persistence::TgDownloadPersistence;
use crate::service::tg::download_scheduler::DownloadScheduler;
use crate::service::tg::media_files::download_temporary_path;
use crate::service::tg::media_files::file_complete;
use crate::service::tg::media_files::media_directory;
use crate::service::tg::media_files::owned_paths;
use crate::service::tg::media_files::record_path;
use crate::service::tg::media_files::source_directory;
use crate::service::tg::media_files::source_file_name;
use crate::service::tg::media_files::video_cover_path;
use crate::service::tg::media_pipeline::needs_preview;
use crate::service::tg::media_pipeline::needs_primary;
use crate::service::tg::media_pipeline::Journal;
use crate::service::tg::test_fixtures::{download_record, filter_task, media_item};
use grammers_session::types::PeerId;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use crate::common::error::Error;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

#[tokio::test]
async fn bounded_downloads_limit_concurrency_and_finish_every_file() {
    let active = AtomicUsize::new(0);
    let maximum = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    run_bounded_operations(
        vec![0, 1, 2, 3, 4],
        2,
        || async { Ok(true) },
        |index| {
            let active = &active;
            let maximum = &maximum;
            let completed = &completed;
            async move {
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                maximum.fetch_max(current, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5 + index)).await;
                active.fetch_sub(1, Ordering::SeqCst);
                completed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(maximum.load(Ordering::SeqCst), 2);
    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert_eq!(completed.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn failed_download_stops_admission_and_drains_active_work() {
    let started = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    let result = run_bounded_operations(
        vec![0, 1, 2, 3],
        2,
        || async { Ok(true) },
        |index| {
            let started = &started;
            let completed = &completed;
            async move {
                started.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(if index == 0 { 5 } else { 20 })).await;
                completed.fetch_add(1, Ordering::SeqCst);
                if index == 0 {
                    Err(Error::Message("simulated transfer failure".into()))
                } else {
                    Ok(())
                }
            }
        },
    )
    .await;
    assert!(result.is_err());
    assert_eq!(started.load(Ordering::SeqCst), 2);
    assert_eq!(completed.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn pause_stops_new_downloads_and_waits_for_active_files() {
    let accepting = AtomicBool::new(true);
    let started = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    run_bounded_operations(
        vec![0, 1, 2, 3],
        2,
        || async { Ok(accepting.load(Ordering::SeqCst)) },
        |index| {
            let accepting = &accepting;
            let started = &started;
            let completed = &completed;
            async move {
                started.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(if index == 0 { 5 } else { 20 })).await;
                accepting.store(false, Ordering::SeqCst);
                completed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(started.load(Ordering::SeqCst), 2);
    assert_eq!(completed.load(Ordering::SeqCst), 2);
}

fn scan(order: Option<&str>, reverse: Option<bool>) -> TgMediaScan {
    TgMediaScan {
        account_id: 1,
        peer_id: -1000000000001,
        chat_type: "channel".into(),
        limit: Some(10),
        order: order.map(str::to_owned),
        reverse,
    }
}

#[test]
fn defaults_to_desc_and_accepts_reverse_alias() {
    assert_eq!(scan_ascending(&scan(None, None)).unwrap(), false);
    assert_eq!(scan_ascending(&scan(None, Some(true))).unwrap(), true);
    assert_eq!(normalized_order(None, None).unwrap(), "desc");
    assert_eq!(normalized_order(None, Some(true)).unwrap(), "asc");
}

#[test]
fn smaller_incremental_batches_never_raise_the_previous_ceiling() {
    use std::num::NonZeroU16;
    assert_eq!(scanning::monitor_batch_size(None), 200);
    assert_eq!(scanning::monitor_batch_size(NonZeroU16::new(20)), 20);
    assert_eq!(scanning::monitor_batch_size(NonZeroU16::new(5000)), 200);
}

#[test]
fn failed_monitor_tasks_are_not_retried_without_confirmation() {
    assert!(should_schedule_task("pending", true));
    assert!(should_schedule_task("monitoring", true));
    assert!(!should_schedule_task("error", true));
    assert!(!should_schedule_task("paused", true));
}

#[test]
fn long_source_names_use_the_same_utf8_path_after_snapshot_restore() {
    let prefix = "影".repeat(84);
    let mut record = download_record(7, None, "video", vec![]);
    record.original_file_name = format!("{prefix}.mp4");
    record.source_media = Some(TgMediaIdentity::Document(73));
    let base = std::env::temp_dir().join(format!("tgdown-names-{}", std::process::id()));
    let dir = base.join("media/document-73");
    let file = source_file_name(7, &record.original_file_name);
    assert!(file.len() <= 255 && file.starts_with("7-影") && file.ends_with(".mp4"));
    assert_ne!(file, source_file_name(7, &format!("{prefix}2.mp4")));
    assert_eq!(source_file_name(7, "短片.mp4"), "7-短片.mp4");
    let path = dir.join(&file);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&path, b"video").unwrap();
    record.local_path = Some(format!("{}", path.display()));
    let restored: TgDownloadRecord =
        serde_json::from_slice(&serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(restored.original_file_name, record.original_file_name);
    let recovered = record_path(&base, &restored);
    assert_eq!(recovered, path);
    assert!(file_complete(&recovered, Some(5)));
    std::fs::remove_file(path).unwrap();
    for part in dir.ancestors().take(3) {
        let _ = std::fs::remove_dir(part);
    }
}

#[test]
fn media_download_part_path_is_stable_per_message_and_mode() {
    let target = std::path::Path::new("media/55-video.mp4");
    assert_eq!(
        download_temporary_path(target, 55, false),
        std::path::PathBuf::from("media/.tgdown-download-55-chunks.part")
    );
    assert_eq!(
        download_temporary_path(target, 55, false),
        download_temporary_path(std::path::Path::new("media/55-renamed.mov"), 55, false)
    );
    assert_ne!(
        download_temporary_path(target, 55, false),
        download_temporary_path(target, 56, false)
    );
    assert_ne!(
        download_temporary_path(target, 55, false),
        download_temporary_path(target, 55, true)
    );
}

#[tokio::test]
async fn concurrent_downloads_for_one_path_share_a_lock() {
    let path = std::path::PathBuf::from("tg-download-lock-test");
    let first = media_download_lock(&path).await;
    let second = media_download_lock(&path).await;
    assert!(Arc::ptr_eq(&first, &second));
    drop(first);
    drop(second);
    let replacement = media_download_lock(&path).await;
    assert_eq!(Arc::strong_count(&replacement), 2);
}

#[test]
fn publish_tasks_require_confirmation_after_restart() {
    assert_eq!(restored_task_status("running", "cover_reply"), "error");
    assert_eq!(restored_task_status("pausing", "album"), "error");
    assert_eq!(restored_task_status("running", "none"), "pending");
    assert_eq!(
        restored_task_status("completed", "cover_reply"),
        "completed"
    );
}

pub(crate) fn restored_album(
    task: &TgDownloadTask,
    records: &[TgDownloadRecord],
) -> Vec<TgDownloadRecord> {
    let mut state = running_state();
    state.task = task.clone();
    state.records = Arc::new(records.to_vec());
    let snapshot = serde_json::from_slice(&serde_json::to_vec(&state.snapshot()).unwrap()).unwrap();
    Arc::unwrap_or_clone(recovery::restore_snapshot(snapshot).records)
}

#[test]
fn legacy_rootless_video_requires_clear_evidence() {
    let mut task = filter_task();
    task.rules.publish_mode = "cover_reply".into();
    task.rules.cover_source = "none".into();
    let mut rows = vec![
        download_record(16, Some(7), "video", vec![501]),
        download_record(17, Some(7), "video", vec![]),
    ];
    assert!(restored_album(&task, &rows)
        .iter()
        .all(|r| !r.cover_published));
    rows[0].caption = "real title".into();
    assert!(restored_album(&task, &rows)
        .iter()
        .all(|r| r.cover_published));
    rows[0].caption.clear();
    rows[1].cover_published = true;
    assert!(restored_album(&task, &rows)
        .iter()
        .all(|r| r.cover_published));
}

#[test]
fn cover_reply_restore_marks_legacy_album_photos_when_video_was_sent() {
    let mut records = vec![
        download_record(1, Some(42), "image", vec![]),
        download_record(2, Some(42), "image", vec![]),
        download_record(3, Some(42), "video", vec![900]),
        download_record(4, Some(43), "image", vec![]),
    ];

    reconcile_cover_reply_records(
        &TgTemplateRules {
            publish_mode: "cover_reply".into(),
            ..Default::default()
        },
        &mut records,
    );

    assert!(records[0].cover_published);
    assert!(records[1].cover_published);
    assert!(records[2].cover_published);
    assert_eq!(records[1].publish_root_message_id, None);
    assert!(records[3].published_message_ids.is_empty());
}

#[test]
fn cover_reply_restore_does_not_fabricate_photo_receipts() {
    let mut records = vec![
        download_record(20, Some(61), "image", vec![]),
        download_record(21, Some(61), "image", vec![]),
    ];

    reconcile_cover_reply_records(
        &TgTemplateRules {
            publish_mode: "cover_reply".into(),
            ..Default::default()
        },
        &mut records,
    );

    assert!(records.iter().all(|record| !record.cover_published));
    assert!(records
        .iter()
        .all(|record| record.published_message_ids.is_empty()));
}

#[test]
fn unknown_legacy_cover_is_not_assumed_complete_and_restore_requires_confirmation() {
    let mut records = vec![
        download_record(30, Some(71), "image", vec![]),
        download_record(31, Some(71), "video", vec![]),
    ];
    reconcile_cover_reply_records(
        &TgTemplateRules {
            publish_mode: "cover_reply".into(),
            ..Default::default()
        },
        &mut records,
    );

    assert!(!records[0].cover_published);
    assert!(!records[1].cover_published);
    assert_eq!(restored_task_status("running", "cover_reply"), "error");
    assert!(!should_schedule_task("error", true));
}

#[test]
fn cover_reply_restore_leaves_interrupted_albums_pending() {
    let mut records = vec![
        download_record(10, Some(51), "image", vec![]),
        download_record(11, Some(51), "image", vec![]),
        download_record(12, Some(52), "video", vec![]),
        download_record(13, Some(52), "image", vec![]),
    ];

    reconcile_cover_reply_records(
        &TgTemplateRules {
            publish_mode: "cover_reply".into(),
            ..Default::default()
        },
        &mut records,
    );

    assert!(!records[0].cover_published);
    assert!(!records[1].cover_published);
    assert!(!records[2].cover_published);
    assert!(!records[3].cover_published);
}

#[test]
fn explicit_order_takes_precedence_and_rejects_unknown_values() {
    assert_eq!(
        scan_ascending(&scan(Some("asc"), Some(false))).unwrap(),
        true
    );
    assert_eq!(normalized_order(Some("desc"), Some(true)).unwrap(), "desc");
    assert!(normalized_order(Some("newest"), None).is_err());
}

#[test]
fn rejects_messages_from_a_different_peer() {
    let requested = PeerId::from_bot_api_dialog_id(-1001234567890).unwrap();
    let same = PeerId::from_bot_api_dialog_id(-1001234567890).unwrap();
    let other = PeerId::from_bot_api_dialog_id(-1001234567891).unwrap();
    assert!(ensure_message_peer(requested, same).is_ok());
    assert!(ensure_message_peer(requested, other).is_err());
}

#[test]
fn task_list_counts_confirmed_forwarded_records_once() {
    let mut task = filter_task();
    task.downloaded_count = 3;
    let records = [
        download_record(1, None, "photo", vec![11, 12]),
        download_record(2, None, "photo", vec![0, -1]),
        download_record(3, None, "photo", vec![]),
    ];
    let local = serde_json::to_value(queries::listed_task(task.clone(), || {
        registry::ReceiptCounts::read(&records)
    }))
    .unwrap();
    assert_eq!(local["downloaded_count"], 3);
    assert!(local.get("forwarded_count").is_none());
    task.rules.publish_mode = "forward".into();
    let forward = serde_json::to_value(queries::listed_task(task, || {
        registry::ReceiptCounts::read(&records)
    }))
    .unwrap();
    assert_eq!(forward["forwarded_count"], 1);
    assert_eq!(forward["task_id"], "1");
    assert!(forward.get("records").is_none());
}

#[test]
fn count_history_pages_past_sparse_messages_and_real_exhaustion() {
    for count in [5000, 5001] {
        let mut task = filter_task();
        task.rules.download_mode = "both".into();
        task.caption_keywords = vec!["match".into()];
        let mut page = scanning::ScanWindow::new(Some(&task), None, None, 1, None).unwrap();
        for id in (1..=count).rev() {
            if !page.wants_more() {
                break;
            }
            let item = match id {
                1 => Some(media_item(id, "match")),
                42 => Some(media_item(id, "filtered")),
                _ => None,
            };
            assert!(page.push(id, 0, None, item).unwrap());
        }
        let mut result = page.finish(false, false).unwrap();
        assert_eq!(result.through, Some(count));
        if count == 5001 {
            assert_eq!(result.before, Some(2));
            let mut state = running_state();
            state.last_scanned_message_id = None;
            records::stage_page(
                &mut state,
                result.items,
                result.through,
                false,
                result.before,
            )
            .unwrap();
            let checkpoint = state::end_snapshot(state.snapshot(), Ok(None), false);
            assert_eq!(checkpoint.task.status, "pending");
            assert!(checkpoint.last_scanned_message_id.is_none());
            let mut next =
                scanning::ScanWindow::new(Some(&task), None, checkpoint.history_scan, 1, None)
                    .unwrap();
            assert!(next.push(1, 0, None, Some(media_item(1, "match"))).unwrap());
            result = next.finish(false, true).unwrap();
        }
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].message_id, 1);
        assert_eq!(result.through, Some(count));
        assert!(result.before.is_none());
    }
    let task = filter_task();
    let mut short = scanning::ScanWindow::new(Some(&task), None, None, 1, None).unwrap();
    short.push(5001, 0, None, None).unwrap();
    let result = short.finish(false, true).unwrap();
    assert_eq!(
        (result.before, result.through, result.items.len()),
        (None, Some(5001), 0)
    );
}

#[test]
fn history_across_album_boundary_is_frozen_before_pause_and_reordered_only_once() {
    use std::num::NonZeroU16;
    let mut state = running_state();
    state.task.order = "asc".into();
    state.task.rules.group_mode = "album".into();
    state.task.rules.publish_mode = "forward".into();
    state.last_scanned_message_id = None;
    let mut window =
        scanning::ScanWindow::new(Some(&state.task), None, None, 3, NonZeroU16::new(3)).unwrap();
    for id in (4..=5003).rev() {
        let item = (id == 4).then(|| TgMediaItem {
            grouped_id: Some(9),
            ..media_item(id, "new")
        });
        window
            .push(id, 0, item.as_ref().and_then(|i| i.grouped_id), item)
            .unwrap();
    }
    assert!(window.wants_more());
    assert!(window
        .push(
            3,
            0,
            Some(9),
            Some(TgMediaItem {
                grouped_id: Some(9),
                ..media_item(3, "album")
            })
        )
        .unwrap());
    assert!(!window
        .push(2, 0, None, Some(media_item(2, "lookahead")))
        .unwrap());
    let result = window.finish(true, false).unwrap();
    assert_eq!(result.before, Some(3));
    assert!(records::stage_page(
        &mut state,
        result.items,
        result.through,
        false,
        result.before
    )
    .unwrap()
    .is_empty());
    assert_eq!(state.task.downloaded_count, 0);
    let mut paused = state.snapshot();
    paused.pause_requested = true;
    let checkpoint = state::end_snapshot(paused, Ok(None), false);
    let mut state = recovery::restore_snapshot(
        serde_json::from_slice(&serde_json::to_vec(&checkpoint).unwrap()).unwrap(),
    );
    assert_eq!(state.task.status, "paused");
    assert!(state
        .records
        .iter()
        .all(|r| r.status == "pending" && r.published_message_ids.is_empty()));
    assert!(state::pause_transition(&state, false).is_ok());
    let mut capped = scanning::ScanWindow::new(
        Some(&state.task),
        None,
        state.history_scan,
        3,
        NonZeroU16::new(2),
    )
    .unwrap();
    assert!(capped
        .push(2, 0, None, Some(media_item(2, "next")))
        .is_err());
    let mut next = scanning::ScanWindow::new(
        Some(&state.task),
        None,
        state.history_scan,
        3,
        NonZeroU16::new(3),
    )
    .unwrap();
    next.push(2, 0, None, Some(media_item(2, "next"))).unwrap();
    let result = next.finish(true, false).unwrap();
    assert_eq!(result.through, Some(5003));
    state.pause_requested = false;
    records::stage_downloads(&mut state, result.items, result.through, false).unwrap();
    assert_eq!(state.pending_scan_through, Some(5003));
    assert_eq!(state.last_scanned_message_id, None);
    assert_eq!(state.task.downloaded_count, 3);
    assert_eq!(
        state
            .records
            .iter()
            .map(|r| r.message_id)
            .collect::<Vec<_>>(),
        [2, 3, 4]
    );
    assert_eq!(state.record_positions[&2], 0);
    records::stage_downloads(&mut state, Vec::new(), Some(5003), false).unwrap();
    assert_eq!(state.records[0].message_id, 2);
    assert_eq!(state.task.downloaded_count, 3);
}

#[test]
fn scan_window_finishes_boundary_album_without_consuming_next_group() {
    use super::scanning::{within_scan_window, MAX_SCAN_MESSAGES};
    let limit = MAX_SCAN_MESSAGES as i32;
    for album_len in [1, 2, 10] {
        let mut task = filter_task();
        task.caption_keywords = vec!["matched".into()];
        let mut group = Vec::new();
        let mut pending = None;
        let mut scanned = MAX_SCAN_MESSAGES - 1;
        let first_next = limit + album_len;
        let mut cursor = limit - 1;
        for id in limit..=first_next {
            let group_id = Some(if id == first_next { 43 } else { 42 });
            if !within_scan_window(scanned, pending, group_id).unwrap() {
                break;
            }
            let mut item = media_item(id, if id == first_next - 1 { "matched" } else { "" });
            item.grouped_id = group_id;
            group.push(item);
            pending = group_id;
            scanned += 1;
            cursor = id;
        }
        let mut selected = Vec::new();
        scanning::append_scan_group(&task, &mut selected, group, None).unwrap();
        assert_eq!(
            selected
                .iter()
                .map(|item| item.message_id)
                .collect::<Vec<_>>(),
            (limit..first_next).collect::<Vec<_>>()
        );
        assert_eq!(cursor + 1, first_next);
        assert!(within_scan_window(0, None, Some(43)).unwrap());
    }
}

#[test]
fn scan_window_does_not_extend_ungrouped_messages_or_truncate_oversized_albums() {
    use super::scanning::{within_scan_window, MAX_SCAN_MESSAGES};
    assert!(!within_scan_window(MAX_SCAN_MESSAGES, None, None).unwrap());
    assert!(!within_scan_window(MAX_SCAN_MESSAGES, None, Some(42)).unwrap());
    assert!(!within_scan_window(MAX_SCAN_MESSAGES, Some(42), None).unwrap());
    assert!(within_scan_window(MAX_SCAN_MESSAGES + 9, Some(42), Some(42)).is_err());
}

#[test]
fn backfill_limit_counts_matches_and_never_splits_an_album_or_advances_on_error() {
    let mut task = filter_task();
    task.rules.keyword_scope = "message".into();
    task.rules.exclude_keywords = vec!["hidden".into()];
    let limit = std::num::NonZeroU16::new(500);
    let mut selected: Vec<_> = (1..=499).map(|id| media_item(id, "public")).collect();
    let mut album = vec![media_item(500, "public"), media_item(501, "public")];
    for item in &mut album {
        item.grouped_id = Some(42);
    }
    let error = scanning::append_scan_group(&task, &mut selected, album, limit).unwrap_err();
    assert_eq!(selected.len(), 499);
    let mut state = running_state();
    state.last_scanned_message_id = None;
    let stopped = state::end_snapshot(state.snapshot(), Err(error), false);
    assert_eq!(stopped.task.status, "error");
    assert_eq!(stopped.last_scanned_message_id, None);
    assert!(stopped.records.is_empty());
    scanning::append_scan_group(
        &task,
        &mut selected,
        vec![media_item(502, "hidden"), media_item(503, "public")],
        limit,
    )
    .unwrap();
    assert_eq!(selected.len(), 500);
    assert_eq!(selected.last().unwrap().message_id, 503);
    scanning::append_scan_group(&task, &mut selected, vec![media_item(504, "public")], None)
        .unwrap();
    assert_eq!(selected.len(), 501);
}

#[test]
fn empty_caption_keywords_downloads_all_media() {
    let task = filter_task();
    let group = vec![media_item(1, "first"), media_item(2, "second")];

    let matched = filter_task_group(&task, group);

    assert_eq!(matched.len(), 2);
}

#[test]
fn exclude_keywords_filter_media_when_caption_keywords_are_empty() {
    let mut task = filter_task();
    task.rules.keyword_scope = "message".into();
    task.rules.exclude_keywords = vec!["spoiler".into()];
    let group = vec![media_item(1, "public release"), media_item(2, "spoiler")];

    let matched = filter_task_group(&task, group);

    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].message_id, 1);
}

#[test]
fn template_filters_media_types_and_caption_keywords() {
    let task = TgDownloadTask {
        task_id: 1,
        account_id: 2,
        peer_id: -1000000000001,
        chat_type: "channel".into(),
        limit: 50,
        order: "desc".into(),
        monitor: true,
        template_id: Some(3),
        template_name: Some("videos".into()),
        rules: Default::default(),
        bot_id: None,
        target_chat_id: None,
        target_chat_type: None,
        upload_mode: "account".into(),
        upload_account_id: None,
        media_types: vec!["video".into()],
        caption_keywords: vec!["release".into()],
        target_count: 0,
        downloaded_count: 0,
        deduplicated_count: 0,
        status: "pending".into(),
        error: None,
        current_message_id: None,
        current_file_name: None,
        transfer_progress: None,
        record_version: None,
        created_at: "now".into(),
    };
    let make_item = |media_type: &str, caption: &str| TgMediaItem {
        direct_forward_restricted: false,
        message_id: 1,
        source_media: None,
        file_name: "clip.mp4".into(),
        media_type: media_type.into(),
        size: None,
        grouped_id: None,
        reply_to_message_id: None,
        caption: caption.into(),
        date: String::new(),
        downloaded: false,
    };
    assert!(task_media_matches(
        &task,
        &make_item("video", "New release"),
        "New release",
        true
    ));
    assert!(!task_media_matches(
        &task,
        &make_item("image", "New release"),
        "New release",
        true
    ));
    assert!(!task_media_matches(
        &task,
        &make_item("video", "teaser"),
        "teaser",
        false
    ));
}

#[test]
fn empty_monitor_seed_is_not_repeated() {
    let mut task = filter_task();
    task.rules.download_mode = "monitor".into();
    assert!(state::needs_monitor_seed(&task, None));
    let cursor = state::seed_cursor(None);
    assert_eq!(cursor, Some(0));
    assert!(!state::needs_monitor_seed(&task, cursor));
    assert_eq!(state::seed_cursor(Some(123)), Some(123));
    task.rules.download_mode = "both".into();
    assert!(!state::needs_monitor_seed(&task, None));
}

#[test]
fn preview_recovery_skips_confirmed_primary_and_non_videos() {
    let mut rules = filter_task().rules;
    rules.preview_enabled = true;
    let mut video = download_record(1, Some(45), "video", vec![]);
    let image = download_record(2, Some(45), "image", vec![]);
    assert!(needs_preview(&video, &rules));
    assert!(!needs_preview(&image, &rules));
    assert!(!needs_primary(&video, &rules));
    rules.publish_mode = "album".into();
    assert!(needs_primary(&video, &rules));
    video.published_message_ids.push(123);
    assert!(!needs_primary(&video, &rules));
    assert!(needs_preview(&video, &rules));
    video.preview_published = true;
    assert!(!needs_preview(&video, &rules));
}

#[test]
fn pending_pause_never_reschedules_after_restart() {
    let mut task = filter_task();
    task.status = "pausing".into();
    recovery::restore_status(&mut task, true, &[]);
    assert_eq!(task.status, "paused");
    assert!(!should_schedule_task(&task.status, task.monitor));
    task.rules.preview_enabled = true;
    task.status = "running".into();
    recovery::restore_status(&mut task, false, &[]);
    assert_eq!(task.status, "error");
    assert!(!should_schedule_task(&task.status, task.monitor));
}

#[tokio::test]
async fn failed_preparation_belongs_only_to_the_unreadable_member() {
    let mut state = running_state();
    state.task.task_id = 904236;
    state.task.rules.publish_mode = "individual".into();
    state.task.rules.group_mode = "album".into();
    let first = download_record(16, Some(8), "video", vec![501]);
    let mut missing = download_record(17, Some(8), "video", vec![]);
    missing.local_path = None;
    let last = download_record(18, Some(8), "video", vec![]);
    state.records = Arc::new(vec![first.clone(), missing, last.clone()]);
    state.record_positions.extend([(16, 0), (17, 1), (18, 2)]);
    let task = state.task.clone();
    registry::DOWNLOAD_TASKS
        .lock()
        .await
        .insert(task.task_id, state);
    let err = delivery::publish_pending(&task).await.unwrap_err();
    let state = registry::DOWNLOAD_TASKS
        .lock()
        .await
        .remove(&task.task_id)
        .unwrap();
    assert!(err.to_string().contains("17"));
    assert_eq!(state.records[0], first);
    assert!(state.records[1].error.as_deref().unwrap().contains("17"));
    assert!(!state.records[1].publish_in_progress);
    assert_eq!(state.records[2], last);
}

#[test]
fn scoped_intents_distinguish_unsent_album_parts_from_unknown_final_results() {
    use crate::service::tg::delivery_error::SendFailure;
    let mut state = running_state();
    state.task.rules.publish_mode = "album".into();
    let rows = vec![
        download_record(16, Some(1), "video", vec![501]),
        download_record(17, Some(1), "video", vec![]),
        download_record(18, Some(1), "video", vec![]),
    ];
    state.records = Arc::new(rows.clone());
    state.record_positions.extend([(16, 0), (17, 1), (18, 2)]);
    assert!(records::merge_batch(&mut state, &rows, &[19]).is_err());
    records::merge_batch(&mut state, &rows, &[17, 18]).unwrap();
    assert!(!state.records[0].publish_in_progress);
    assert!(state.records[1].publish_in_progress && state.records[2].publish_in_progress);
    let missing = SendFailure::preparing(
        1,
        Error::Message("相册第 2/2 个文件 FILE_PART_MISSING 962".into()),
    )
    .for_sources("媒体发布", &[17, 18]);
    records::record_failure(&mut state, &rows, &missing);
    assert_eq!(state.records[0], rows[0]);
    assert_eq!(state.records[1], rows[1]);
    assert!(!state.records[2].publish_in_progress);
    assert!(state.records[2].error.as_deref().unwrap().contains("962"));
    let restored = recovery::restore_snapshot(state.snapshot());
    assert!(restored.task.error.unwrap().contains("962"));
    records::merge_batch(&mut state, &rows, &[17]).unwrap();
    let unknown = SendFailure::submitted(Error::Message("timeout".into()))
        .for_sources("预览帧发送", &[17, 17]);
    records::record_failure(&mut state, &rows, &unknown);
    assert_eq!(state.records[0], rows[0]);
    assert!(state.records[1].publish_in_progress);
    assert!(state.records[1]
        .error
        .as_deref()
        .unwrap()
        .contains("预览帧"));
    assert_eq!(state.records[2], rows[2]);
    assert!(!state::can_start(&recovery::restore_snapshot(
        state.snapshot()
    )));
}

#[test]
fn missing_part_diagnosis_survives_restart_without_scheduling_a_resend() {
    let mut snapshot = running_state().snapshot();
    snapshot.task.status = "error".into();
    snapshot.task.rules.publish_mode = "forward".into();
    let detail = "FILE_PART_MISSING caused by messages.uploadMedia (value: 962)";
    snapshot.task.error = Some(detail.into());
    let mut record = download_record(21, None, "video", vec![]);
    record.forward_via_upload = true;
    record.publish_in_progress = true;
    record.error = Some(detail.into());
    snapshot.records = Arc::new(vec![record.clone()]);
    for _ in 0..2 {
        let state = recovery::restore_snapshot(snapshot);
        assert!(!state::can_start(&state));
        assert_eq!(state.task.status, "error");
        let diagnosis = state.task.error.as_deref().unwrap();
        assert_eq!(diagnosis.matches("缺少分块").count(), 1);
        assert_eq!(diagnosis.matches("962").count(), 1);
        assert!(diagnosis.contains("核对"));
        assert_eq!(state.records[0], record);
        snapshot = state.snapshot();
    }
}

#[test]
fn restored_monitor_blocks_uncertain_sends_and_keeps_confirmed_receipts() {
    for (preview, in_flight, blocked) in [
        (false, false, false),
        (false, true, true),
        (true, false, true),
        (true, true, true),
    ] {
        let mut snapshot = running_state().snapshot();
        snapshot.task.status = "monitoring".into();
        snapshot.task.rules.publish_mode = "album".into();
        snapshot.task.rules.preview_enabled = preview;
        let mut record = download_record(21, None, "video", vec![501]);
        record.publish_in_progress = in_flight;
        if preview {
            record.preview_root_message_id = Some(502);
            record.preview_frames_sent = 3;
        }
        snapshot.records = Arc::new(vec![record.clone()]);
        snapshot.pending_scan_through = Some(25);
        let bytes = serde_json::to_vec(&snapshot).unwrap();
        let state = recovery::restore_snapshot(serde_json::from_slice(&bytes).unwrap());
        assert_eq!(state.records[0], record);
        assert_eq!(state.last_scanned_message_id, Some(15));
        assert_eq!(state.pending_scan_through, Some(25));
        assert_eq!(state::can_start(&state), !blocked);
        if blocked {
            assert_eq!(state.task.status, "error");
            assert!(state.task.error.as_deref().unwrap().contains("核对"));
        } else {
            assert_eq!(state.task.status, "monitoring");
        }
    }
}

pub(super) fn running_state() -> registry::DownloadTaskState {
    let mut task = filter_task();
    task.status = "running".into();
    registry::DownloadTaskState {
        created_instant: None,
        task,
        resources: Arc::default(),
        write_lock: Default::default(),
        download_cancel: Default::default(),
        records: Default::default(),
        next_record_id: 1,
        record_version: Default::default(),
        active_downloads: Default::default(),
        record_positions: Default::default(),
        running: true,
        pause_requested: false,
        last_scanned_message_id: Some(15),
        pending_scan_through: None,
        history_scan: None,
    }
}

#[test]
fn version_covers_receipts_previews_and_errors_but_is_not_checkpointed() {
    let mut state = running_state();
    let mut item = download_record(1, None, "video", vec![]);
    state.records = Arc::new(vec![item.clone()]);
    state.record_positions.insert(1, 0);
    let version = state.task_view().record_version.unwrap();
    assert_eq!(state.task_view().record_version.as_ref(), Some(&version));
    item.published_message_ids.push(19);
    records::merge_batch(&mut state, &[item.clone()], &[]).unwrap();
    let receipt = state.task_view().record_version.unwrap();
    assert_ne!(receipt, version);
    item.preview_frames_sent = 2;
    records::merge_batch(&mut state, &[item], &[]).unwrap();
    let preview = state.task_view().record_version.unwrap();
    assert_ne!(preview, receipt);
    state.record_version.edit(&mut state.records)[0].error = Some("retry".into());
    assert_ne!(state.task_view().record_version.unwrap(), preview);
    assert!(serde_json::to_value(state.snapshot()).unwrap()["task"]
        .get("record_version")
        .is_none());
}

#[test]
fn active_downloads_finish_in_any_order_without_scanning_history() {
    let mut state = running_state();
    state.records = Arc::new(
        (1..=5000)
            .map(|id| download_record(id, None, "video", vec![]))
            .collect(),
    );
    for pos in 0..state.records.len() {
        state.active_downloads.insert(pos);
        records::finish_current_download(&mut state, pos);
        assert!(state.task.current_message_id.is_none());
    }
    for (position, result, next) in [
        (10, "skipped", Some(4000)),
        (3999, "failed", Some(3)),
        (2, "pending", None),
    ] {
        if position == 10 {
            state.active_downloads.extend([2, 10, 3999]);
        }
        Arc::make_mut(&mut state.records)[position].status = result.into();
        records::finish_current_download(&mut state, position);
        assert_eq!(state.task.current_message_id, next);
    }
    assert!(state.task.current_file_name.is_none());
    assert!(recovery::restore_snapshot(state.snapshot())
        .active_downloads
        .is_empty());
}

#[test]
fn journal_rejects_a_bad_second_item_without_changing_the_first() {
    use crate::model::tg::args::atg_download::TgMediaIdentity::{Document, Photo};
    let mut state = running_state();
    let mut first = download_record(20, Some(77), "image", vec![501]);
    first.source_media = Some(Photo(21));
    let mut second = download_record(21, Some(77), "image", vec![]);
    second.source_media = Some(Document(22));
    state.records = Arc::new(vec![first.clone(), second.clone()]);
    state.record_positions = [(20, 0), (21, 1)].into();
    let before = state.snapshot();
    first.publish_root_message_id = Some(501);
    second.published_message_ids.push(502);
    let mut invalid = second.clone();
    invalid.source_media = Some(Photo(22));
    for bad in [invalid, first.clone()] {
        assert!(records::merge_batch(&mut state, &[first.clone(), bad], &[]).is_err());
        assert!(Arc::ptr_eq(&state.records, &before.records));
        assert_eq!(state.records[0].published_message_ids, [501]);
        assert_eq!(state.records[0].publish_root_message_id, None);
        assert!(!state.records[0].publish_in_progress);
        assert!(state.records[1].published_message_ids.is_empty());
    }
    records::merge_batch(&mut state, &[first, second], &[]).unwrap();
    assert_eq!(state.records[0].publish_root_message_id, Some(501));
    assert_eq!(state.records[1].published_message_ids, [502]);
}

#[test]
fn frozen_download_checks_attachment_identity_and_legacy_metadata() {
    use crate::model::tg::args::atg_download::TgMediaIdentity::{Document, Photo};
    let mut record = download_record(21, Some(90), "image", vec![]);
    record.size = Some(4);
    record.source_media = Some(Document(i64::MAX));
    let mut data = serde_json::to_value(&record).unwrap();
    assert_eq!(data["source_media"]["document"], "9223372036854775807");
    let restored: TgDownloadRecord = serde_json::from_value(data.clone()).unwrap();
    let check = |id, group, media, kind, size| {
        source::check_download_source(&restored, id, group, media, kind, size)
    };
    let original = Document(i64::MAX);
    assert!(check(21, Some(90), original, "image", Some(4)).is_ok());
    for replacement in [Document(42), Photo(i64::MAX)] {
        assert!(check(21, Some(90), replacement, "image", Some(4)).is_err());
    }
    assert!(check(22, Some(90), original, "image", Some(4)).is_err());
    assert!(check(21, None, original, "image", Some(4)).is_err());
    assert!(check(21, Some(90), original, "video", Some(4)).is_err());
    assert!(check(21, Some(90), original, "image", None).is_err());
    data.as_object_mut().unwrap().remove("source_media");
    let legacy: TgDownloadRecord = serde_json::from_value(data).unwrap();
    assert!(legacy.source_media.is_none());
    assert!(
        source::check_download_source(&legacy, 21, Some(90), original, "image", Some(4)).is_ok()
    );
    assert!(
        source::check_download_source(&legacy, 21, Some(90), original, "image", Some(3)).is_err()
    );
}

#[test]
fn file_checks_skip_old_history_and_confirmed_cleanup_only() {
    let mut state = running_state();
    let mut records = vec![
        download_record(15, None, "file", vec![]),
        download_record(21, None, "video", vec![501]),
        download_record(26, None, "file", vec![]),
    ];
    for item in &mut records {
        item.local_path = None;
    }
    state.records = Arc::new(records);
    state.task.rules.publish_mode = "album".into();
    state.task.rules.cleanup_local_files = true;
    assert!(delivery::verify_batch_files(&state.snapshot(), 25).is_ok());
    state.task.rules.preview_enabled = true;
    assert!(delivery::verify_batch_files(&state.snapshot(), 25).is_err());
    let video = &mut Arc::make_mut(&mut state.records)[1];
    video.preview_published = true;
    video.preview_root_message_id = Some(901);
    assert!(delivery::verify_batch_files(&state.snapshot(), 25).is_ok());
    state.task.rules.cleanup_local_files = false;
    assert!(delivery::verify_batch_files(&state.snapshot(), 25).is_err());
    state.task.rules.preview_enabled = false;
    state.task.rules.publish_mode = "forward".into();
    assert!(delivery::verify_batch_files(&state.snapshot(), 25).is_ok());
}

#[tokio::test]
async fn journal_rejects_mismatched_receipts_and_updates_the_right_position() {
    let mut state = running_state();
    state.records = Arc::new(vec![
        download_record(92, None, "video", vec![]),
        download_record(8, None, "video", vec![]),
    ]);
    state.record_positions = [(92, 0), (8, 1)].into();
    let before = state.snapshot();
    assert!(Arc::ptr_eq(&before.records, &state.records));
    let mut update = download_record(8, None, "video", vec![501]);
    records::merge_batch(&mut state, &[update.clone()], &[]).unwrap();
    assert!(before.records[1].published_message_ids.is_empty());
    let json = TgDownloadPersistence::encode_state(&state.snapshot())
        .await
        .unwrap();
    let encoded: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(encoded["records"][1]["published_message_ids"][0], 501);
    let restored: DownloadSnapshot = serde_json::from_value(encoded).unwrap();
    assert_eq!(restored.records[1].published_message_ids, [501]);
    assert_eq!(restored.last_scanned_message_id, Some(15));
    assert!(state.records[0].published_message_ids.is_empty());
    assert_eq!(state.records[1].published_message_ids, [501]);
    update.record_id = 92;
    assert!(records::merge_batch(&mut state, &[update], &[]).is_err());
}

#[tokio::test]
async fn sequential_download_waits_for_slow_writer_and_keeps_last_short_chunk() {
    use std::cell::Cell;
    use tokio::io::AsyncReadExt;

    let (writer, mut reader) = tokio::io::duplex(1);
    let requested = Cell::new(0);
    let mut chunks = [b"abcd".to_vec(), b"efgh".to_vec(), b"i".to_vec()].into_iter();
    let stream = futures::stream::poll_fn(|_| {
        requested.set(requested.get() + 1);
        std::task::Poll::Ready(chunks.next().map(Ok))
    });
    let copy = fetch::write_media_chunks(writer, stream);
    tokio::pin!(copy);
    // One byte fits. The remaining three must drain before pulling chunk 2.
    assert!(futures::poll!(&mut copy).is_pending());
    assert_eq!(requested.get(), 1);
    let mut output = [0; 9];
    let (written, read) = tokio::join!(copy, reader.read_exact(&mut output));
    written.unwrap();
    assert_eq!(read.unwrap(), 9);
    assert_eq!(&output, b"abcdefghi");
    assert_eq!(requested.get(), 4); // Three chunks and EOF.
}

#[tokio::test]
async fn sequential_download_stops_on_write_failure_and_cleans_only_partial_file() {
    use tokio::io::AsyncWriteExt;

    let dir = std::env::temp_dir().join(format!(
        "tgdown-io-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    tokio::fs::create_dir(&dir).await.unwrap();
    let path = dir.join("media.mp4");
    let tmp = download_temporary_path(&path, 7, true);
    tokio::fs::write(&path, b"original").await.unwrap();
    let requested = std::cell::Cell::new(0);
    let result = fetch::transfer_media(None, &tmp, || async {
        let mut partial = tokio::fs::File::create(&tmp).await?;
        partial.write_all(b"partial").await?;
        partial.flush().await?;
        drop(partial);
        // A read-only file deterministically fails writes even when running as root.
        let readonly = tokio::fs::File::open(&tmp).await?;
        let stream = futures::stream::poll_fn(|_| {
            requested.set(requested.get() + 1);
            std::task::Poll::Ready(Some(Ok(vec![1, 2, 3])))
        });
        fetch::write_media_chunks(readonly, stream).await
    })
    .await;
    assert!(result.is_err());
    assert_eq!(requested.get(), 1);
    assert!(!tmp.exists());
    assert_eq!(tokio::fs::read(&path).await.unwrap(), b"original");
    tokio::fs::remove_dir_all(&dir).await.unwrap();
}

#[tokio::test]
async fn pause_wins_before_rename_for_both_download_modes_without_touching_completed_media() {
    let dir = std::env::temp_dir().join(format!("tgdown-pause-{}", rand::random::<u64>()));
    tokio::fs::create_dir(&dir).await.unwrap();
    let path = dir.join("media.mp4");
    tokio::fs::write(&path, b"original").await.unwrap();
    for sequential in [false, true] {
        let tmp = download_temporary_path(&path, 7, sequential);
        tokio::fs::write(&tmp, b"partial").await.unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let done = fetch::commit_download(&tmp, &path, Some(7), Ok(true), &cancel)
            .await
            .unwrap();
        assert!(!done);
        assert!(!tmp.exists());
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"original");
    }
    let tmp = download_temporary_path(&path, 7, false);
    tokio::fs::write(&tmp, b"partial").await.unwrap();
    let cancel = CancellationToken::new();
    let error = Err(Error::Message("network failure".into()));
    assert!(fetch::commit_download(&tmp, &path, None, error, &cancel)
        .await
        .is_err());
    assert_eq!(tokio::fs::read(&tmp).await.unwrap(), b"partial");
    tokio::fs::write(&tmp, b"complete").await.unwrap();
    assert!(
        fetch::commit_download(&tmp, &path, Some(8), Ok(true), &cancel)
            .await
            .unwrap()
    );
    assert_eq!(tokio::fs::read(&path).await.unwrap(), b"complete");
    tokio::fs::remove_dir_all(dir).await.unwrap();
}

#[tokio::test]
async fn transfer_retries_only_transient_download_failures_and_honors_pause() {
    use grammers_mtsender::{InvocationError, RpcError};
    use std::io::{Error as IoError, ErrorKind};
    let rpc = |code| {
        InvocationError::Rpc(RpcError {
            code,
            name: "TEST".into(),
            value: None,
            caused_by: None,
        })
    };
    for code in [400, 401, 403, 420, 429] {
        assert!(!fetch::transient_transfer_error(&rpc(code)));
    }
    assert!(fetch::transient_transfer_error(&InvocationError::Io(
        IoError::other(rpc(503))
    )));
    assert!(!fetch::transient_transfer_error(&InvocationError::Io(
        ErrorKind::PermissionDenied.into()
    )));
    let mut state = running_state();
    state.task.task_id = -3211;
    state.task.rules.retry_limit = 1;
    let mut task = state.task.clone();
    let id = task.task_id;
    registry::DOWNLOAD_TASKS.lock().await.insert(id, state);
    let tmp =
        std::env::temp_dir().join(format!("tgdown-transfer-{}-test.part", std::process::id()));
    let mut calls = 0;
    let completed = fetch::transfer_media(Some(&task), &tmp, || {
        calls += 1;
        std::future::ready(if calls == 1 {
            std::fs::write(&tmp, b"partial").unwrap();
            Err(InvocationError::Io(ErrorKind::ConnectionReset.into()))
        } else {
            assert!(!tmp.exists());
            Ok(())
        })
    })
    .await
    .unwrap();
    assert!(completed);
    assert_eq!(calls, 2);
    for (limit, code, expected) in [(0, 500, 1), (1, 500, 2), (3, 403, 1)] {
        task.rules.retry_limit = limit;
        let mut attempts = 0;
        let result = fetch::transfer_media(Some(&task), &tmp, || {
            attempts += 1;
            std::future::ready(Err(rpc(code)))
        })
        .await;
        assert!(result.is_err());
        assert_eq!(attempts, expected);
    }
    let mut attempts = 0;
    let completed = fetch::transfer_media(Some(&task), &tmp, || {
        attempts += 1;
        async move {
            registry::DOWNLOAD_TASKS
                .lock()
                .await
                .get_mut(&id)
                .unwrap()
                .pause_requested = true;
            Err(rpc(503))
        }
    })
    .await
    .unwrap();
    assert!(!completed);
    assert_eq!(attempts, 1);
    registry::DOWNLOAD_TASKS.lock().await.remove(&id);
}

#[tokio::test]
async fn queued_starts_recheck_pause_and_delete_after_admission() {
    let scheduler = DownloadScheduler::new(std::num::NonZeroU16::new(1));
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = tokio::sync::oneshot::channel();
    let holder = scheduler
        .schedule(-1, move |_, _| async move {
            started.send(()).unwrap();
            wait.await.unwrap();
        })
        .unwrap();
    ready.await.unwrap();
    let paused_id = -2001;
    let deleted_id = -2002;
    for id in [paused_id, deleted_id] {
        let mut state = running_state();
        state.task.task_id = id;
        state.task.status = "pending".into();
        state.running = false;
        registry::DOWNLOAD_TASKS.lock().await.insert(id, state);
    }
    let first = scheduler
        .schedule(paused_id, runner::run_task_once)
        .unwrap();
    let second = scheduler
        .schedule(deleted_id, runner::run_task_once)
        .unwrap();
    {
        let mut tasks = registry::DOWNLOAD_TASKS.lock().await;
        let state = tasks.get_mut(&paused_id).unwrap();
        state.pause_requested = true;
        state.task.status = "paused".into();
        tasks.remove(&deleted_id);
    }
    release.send(()).unwrap();
    holder.await.unwrap();
    first.await.unwrap();
    second.await.unwrap();
    let mut tasks = registry::DOWNLOAD_TASKS.lock().await;
    assert!(!tasks.contains_key(&deleted_id));
    let mut state = tasks.remove(&paused_id).unwrap();
    assert!(!state.running);
    assert_eq!(state.task.status, "paused");
    let pending = state::pause_transition(&state, false).unwrap();
    state.task = pending.task;
    state.pause_requested = pending.pause_requested;
    assert!(state::can_start(&state));
}

#[test]
#[ignore = "local snapshot size/time probe, no network or database"]
fn profile_monitor_snapshots() {
    let mut state = running_state();
    for size in [100, 1_000, 5_000] {
        state.records = Arc::new(
            (1..=size)
                .map(|i| download_record(i, None, "video", vec![i]))
                .collect(),
        );
        let start = std::time::Instant::now();
        for _ in 0..5 {
            std::hint::black_box(state.records.as_ref().clone());
        }
        let deep_ns = start.elapsed().as_nanos() / 5;
        let start = std::time::Instant::now();
        for _ in 0..5 {
            std::hint::black_box(state.snapshot());
        }
        let shared_ns = start.elapsed().as_nanos() / 5;
        let start = std::time::Instant::now();
        let mut bytes = 0;
        for _ in 0..5 {
            bytes = serde_json::to_string(&state.snapshot()).unwrap().len();
        }
        let snapshot_us = start.elapsed().as_micros() / 5;
        let start = std::time::Instant::now();
        for _ in 0..5 {
            state.running = true;
            state.task.status = "running".into();
            assert!(state::finish_idle_monitor(&mut state));
        }
        eprintln!(
            "records={size} JSON_bytes={bytes} deep_records_ns={deep_ns} shared_snapshot_ns={shared_ns} clone_encode_us={snapshot_us} idle_us={}",
            start.elapsed().as_micros() / 5
        );
    }
}

#[test]
fn idle_monitor_preserves_pause_and_pending_delivery() {
    let mut state = running_state();
    state.task.rules.publish_mode = "forward".into();
    Arc::make_mut(&mut state.records).push(download_record(1, None, "video", vec![]));
    assert!(!state::finish_idle_monitor(&mut state));
    Arc::make_mut(&mut state.records)[0]
        .published_message_ids
        .push(10);
    Arc::make_mut(&mut state.records)[0].publish_in_progress = true;
    assert!(!state::finish_idle_monitor(&mut state));
    Arc::make_mut(&mut state.records)[0].publish_in_progress = false;
    state.pause_requested = true;
    assert!(!state::finish_idle_monitor(&mut state));
    state.pause_requested = false;
    assert!(state::finish_idle_monitor(&mut state));
    assert!(!state.running);
    assert_eq!(state.task.status, "monitoring");
    assert_eq!(state.last_scanned_message_id, Some(15));
    assert_eq!(state.records[0].published_message_ids, [10]);
}

#[test]
fn partially_pending_album_keeps_context_and_first_position() {
    let mut task = filter_task();
    task.rules.publish_mode = "forward".into();
    let records = vec![
        download_record(1, Some(11), "video", vec![8]),
        download_record(2, None, "video", vec![]),
        download_record(3, Some(11), "video", vec![]),
        download_record(4, Some(12), "video", vec![9]),
    ];
    let batches = delivery::publish_batches(&task, &records);
    assert_eq!(batches.len(), 2);
    assert_eq!(
        batches[0].iter().map(|r| r.message_id).collect::<Vec<_>>(),
        [1, 3]
    );
    assert_eq!(batches[1][0].message_id, 2);
}

#[test]
fn pause_or_checkpoint_failure_keeps_cursor_and_blocks_worker() {
    let mut state = running_state();
    let pending = state::pause_transition(&state, true).unwrap();
    assert_eq!(pending.task.status, "pausing");
    let paused = state::end_snapshot(pending, Ok(Some(31)), false);
    assert_eq!(paused.task.status, "paused");
    assert_eq!(paused.last_scanned_message_id, Some(15));
    let finished = state::end_snapshot(state.snapshot(), Ok(Some(31)), false);
    assert_eq!(finished.task.status, "monitoring");
    assert_eq!(finished.last_scanned_message_id, Some(31));
    state::apply_completion(&mut state, finished, Err(Error::Message("offline".into())));
    assert_eq!(state.last_scanned_message_id, Some(15));
    assert_eq!(state.task.status, "error");
    assert!(!state.running && !state::can_start(&state));
    assert!(state.task.error.as_deref().unwrap().contains("offline"));
    let pending = state::pause_transition(&state, false).unwrap();
    assert_eq!(pending.task.status, "pending");
    assert!(!state::can_start(&state));
}

#[test]
fn frozen_album_resumes_original_selection_before_new_arrivals() {
    let mut state = running_state();
    state.last_scanned_message_id = None;
    state.task.limit = 2;
    let mut items = vec![media_item(24, "first"), media_item(23, "second")];
    for item in &mut items {
        item.grouped_id = Some(789);
    }
    assert_eq!(
        records::stage_downloads(&mut state, items, Some(25), false).unwrap(),
        [0, 1]
    );
    assert_eq!(state.task.target_count, 2);
    let records = Arc::make_mut(&mut state.records);
    records[0].status = "downloaded".into();
    records[0].local_path = Some("24.mp4".into());
    state.task.downloaded_count = 1;
    records[1].status = "downloading".into();
    let paused = state::end_snapshot(
        state::pause_transition(&state, true).unwrap(),
        Ok(Some(25)),
        false,
    );
    let bytes = serde_json::to_vec(&paused).unwrap();
    let mut restored = recovery::restore_snapshot(serde_json::from_slice(&bytes).unwrap());
    assert_eq!(restored.pending_scan_through, Some(25));
    assert_eq!(restored.last_scanned_message_id, None);
    assert_eq!(restored.task.status, "paused");
    assert_eq!(restored.records[1].status, "pending");
    assert_eq!(restored.records[1].grouped_id, Some(789));
    assert!(records::stage_downloads(
        &mut restored,
        vec![media_item(100, "new")],
        Some(101),
        false
    )
    .is_err());
    restored.pause_requested = false;
    assert_eq!(
        records::stage_downloads(&mut restored, Vec::new(), Some(25), false).unwrap(),
        [1]
    );
    assert_eq!(restored.records.len(), 2);
    assert_eq!(restored.records[1].message_id, 23);
    assert_eq!(restored.task.downloaded_count, 1);
    let incomplete = state::end_snapshot(restored.snapshot(), Ok(Some(25)), false);
    assert_eq!(incomplete.task.status, "error");
    assert_eq!(incomplete.last_scanned_message_id, None);
    assert_eq!(incomplete.pending_scan_through, Some(25));
    Arc::make_mut(&mut restored.records)[1].status = "downloaded".into();
    let completed = state::end_snapshot(restored.snapshot(), Ok(Some(25)), false);
    state::apply_completion(&mut restored, completed, Ok(()));
    assert_eq!(restored.last_scanned_message_id, Some(25));
    assert_eq!(restored.pending_scan_through, None);
    assert_eq!(
        records::stage_downloads(
            &mut restored,
            vec![media_item(100, "new")],
            Some(101),
            false
        )
        .unwrap(),
        [2]
    );
    assert_eq!(restored.records[2].record_id, 3);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
#[ignore = "run alone with the lowmem test config and TGDOWN_DATABASE_URL=sqlite::memory:"]
async fn sqlite_worker_resumes_frozen_files_across_failed_cursor_commit() {
    use crate::model::tg::download_persistence::TgDownloadPersistence as Storage;
    use sea_orm::ConnectionTrait;
    let databases = &crate::config::APPCOFIG.databases;
    assert!(databases.len() == 1 && databases[0].uri == "sqlite::memory:");
    let db = crate::db::DB_WRITE().await;
    assert_eq!(db.get_database_backend(), sea_orm::DbBackend::Sqlite);
    assert!(Storage::load_all().await.unwrap().is_empty());
    let mut state = running_state();
    let id = -10_000_000 - i64::from(std::process::id());
    state.task.task_id = id;
    state.task.account_id = id;
    let dir = source_directory(id, state.task.peer_id, None);
    assert!(!dir.exists());
    std::fs::create_dir_all(&dir).unwrap();
    let mut items = vec![media_item(21, "a"), media_item(22, "b")];
    for item in &mut items {
        item.size = Some(4);
        item.grouped_id = Some(90);
        if item.message_id == 21 {
            item.source_media = Some(TgMediaIdentity::Document(i64::MAX));
        }
        let folder = media_directory(&dir, item.source_media);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join(format!("{0}-{0}.mp4", item.message_id)),
            b"test",
        )
        .unwrap();
    }
    let replaced = media_directory(&dir, Some(TgMediaIdentity::Document(90)));
    std::fs::create_dir_all(&replaced).unwrap();
    let other = replaced.join("21-21.mp4");
    std::fs::write(&other, b"edit").unwrap();

    // Round-trip a legacy row without the new field before starting the batch.
    Storage::save_state(&state.snapshot()).await.unwrap();
    let mut state = recovery::restore_snapshot(Storage::load_all().await.unwrap().pop().unwrap());
    assert_eq!(state.pending_scan_through, None);
    assert_eq!(state.last_scanned_message_id, Some(15));
    records::stage_downloads(&mut state, items, Some(25), false).unwrap();
    Storage::save_state(&state::pause_transition(&state, true).unwrap())
        .await
        .unwrap();
    super::restore_tasks().await.unwrap();
    assert_eq!(
        registry::task_snapshot(id).await.unwrap().task.status,
        "paused"
    );
    super::commands::change_pause(id, false).await.unwrap();
    db.execute_unprepared(
        r#"CREATE TRIGGER stop_cursor BEFORE UPDATE ON tg_download_task_state
        WHEN instr(NEW.snapshot_json, '"status":"monitoring"') > 0
        BEGIN SELECT RAISE(ABORT, 'simulated cursor failure'); END;"#,
    )
    .await
    .unwrap();
    let scheduler = DownloadScheduler::new(std::num::NonZeroU16::new(1));
    scheduler
        .schedule(id, runner::run_task_once)
        .unwrap()
        .await
        .unwrap();
    let stopped = registry::task_snapshot(id).await.unwrap();
    assert_eq!(stopped.task.status, "error");
    assert!(stopped
        .task
        .error
        .unwrap()
        .contains("simulated cursor failure"));
    assert_eq!(stopped.last_scanned_message_id, Some(15));
    assert_eq!(stopped.pending_scan_through, Some(25));
    db.execute_unprepared("DROP TRIGGER stop_cursor")
        .await
        .unwrap();

    // Lose all in-memory changes, re-admit the durable batch and verify that
    // completed transfers are not counted twice or looked up on Telegram.
    registry::DOWNLOAD_TASKS.lock().await.remove(&id);
    let durable = Storage::load_all().await.unwrap().pop().unwrap();
    assert_eq!(durable.last_scanned_message_id, Some(15));
    assert_eq!(durable.pending_scan_through, Some(25));
    assert_eq!(durable.task.deduplicated_count, 2);
    assert_eq!(
        durable.records[0].source_media,
        Some(TgMediaIdentity::Document(i64::MAX))
    );
    let missing = durable.records[0].local_path.clone().unwrap();
    assert_eq!(std::fs::read(&missing).unwrap(), b"test");
    std::fs::remove_file(&missing).unwrap();
    let restored = recovery::restore_snapshot(durable);
    assert!(state::can_start(&restored));
    registry::DOWNLOAD_TASKS.lock().await.insert(id, restored);
    for bytes in [b"bad".as_slice(), b"test".as_slice()] {
        scheduler
            .schedule(id, runner::run_task_once)
            .unwrap()
            .await
            .unwrap();
        let blocked = Storage::load_all().await.unwrap().pop().unwrap();
        assert_eq!(blocked.last_scanned_message_id, Some(15));
        assert_eq!(blocked.pending_scan_through, Some(25));
        assert_eq!(blocked.task.status, "error");
        assert!(blocked.task.error.as_deref().unwrap().contains("21"));
        assert_eq!(std::fs::read(&other).unwrap(), b"edit");
        std::fs::write(&missing, bytes).unwrap();
        super::commands::change_pause(id, false).await.unwrap();
    }
    scheduler
        .schedule(id, runner::run_task_once)
        .unwrap()
        .await
        .unwrap();
    let finished = Storage::load_all().await.unwrap().pop().unwrap();
    assert_eq!(finished.last_scanned_message_id, Some(25));
    assert_eq!(finished.pending_scan_through, None);
    assert_eq!(finished.task.status, "monitoring");
    assert_eq!(finished.task.target_count, 2);
    assert_eq!(finished.task.deduplicated_count, 2);
    assert_eq!(finished.records.len(), 2);
    super::commands::delete(id).await.unwrap();
    assert!(Storage::load_all().await.unwrap().is_empty());
    for record in finished.records.iter() {
        let path = record.local_path.as_ref().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"test");
        std::fs::remove_file(path).unwrap();
    }
    assert_eq!(std::fs::read(&other).unwrap(), b"edit");
    std::fs::remove_file(other).unwrap();
    std::fs::remove_dir(replaced).unwrap();
    std::fs::remove_dir(std::path::Path::new(&missing).parent().unwrap()).unwrap();
    std::fs::remove_dir(dir.join("media")).unwrap();
    std::fs::remove_dir(&dir).unwrap();
    std::fs::remove_dir(dir.parent().unwrap()).unwrap();
}

#[test]
fn failed_checkpoint_or_transfer_never_abandons_the_frozen_batch() {
    let mut state = running_state();
    assert!(
        records::stage_downloads(&mut state, vec![media_item(16, "test")], None, false).is_err()
    );
    assert!(state.records.is_empty());
    records::stage_downloads(&mut state, vec![media_item(16, "test")], Some(18), false).unwrap();
    assert!(!state::finish_idle_monitor(&mut state));
    Arc::make_mut(&mut state.records)[0].status = "failed".into();
    let failed = state::end_snapshot(
        state.snapshot(),
        Err(Error::Message("offline".into())),
        false,
    );
    assert_eq!(failed.last_scanned_message_id, Some(15));
    assert_eq!(failed.pending_scan_through, Some(18));
    let mut restored = recovery::restore_snapshot(failed);
    assert_eq!(restored.task.status, "error");
    assert_eq!(
        records::stage_downloads(&mut restored, Vec::new(), Some(18), false).unwrap(),
        [0]
    );
    Arc::make_mut(&mut restored.records)[0].status = "skipped".into();
    let finished = state::end_snapshot(restored.snapshot(), Ok(Some(18)), false);
    state::apply_completion(
        &mut restored,
        finished,
        Err(Error::Message("storage offline".into())),
    );
    assert_eq!(restored.last_scanned_message_id, Some(15));
    assert_eq!(restored.pending_scan_through, Some(18));
    assert_eq!(restored.task.status, "error");
    assert!(
        records::stage_downloads(&mut restored, Vec::new(), Some(18), false)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn unsafe_monitor_destinations_are_blocked_before_staging_and_after_restart() {
    for mode in ["individual", "album", "cover_reply", "none"] {
        let mut state = running_state();
        state.task.status = "monitoring".into();
        state.task.rules.publish_mode = mode.into();
        let source = state.task.peer_id.to_string();
        if mode == "none" {
            state.task.rules.preview_enabled = true;
            state.task.rules.preview_target_chat_id = Some(source.clone());
        } else {
            state.task.target_chat_id = Some(source.clone());
        }
        assert!(state::check_monitor_destinations(&state.task).is_err());
        assert!(records::stage_downloads(
            &mut state,
            vec![media_item(16, "copy")],
            Some(16),
            false
        )
        .is_err());
        assert!(state.records.is_empty());
        let restored = recovery::restore_snapshot(state.snapshot());
        assert!(!state::can_start(&restored));
        assert_eq!(restored.task.status, "error");
        assert!(restored.task.error.as_ref().unwrap().contains("来源会话"));
        assert!(state::pause_transition(&restored, false).is_err());
        state.task.monitor = false;
        state::check_monitor_destinations(&state.task).unwrap();
        state.task.monitor = true;
        state.task.target_chat_id = Some((state.task.peer_id - 1).to_string());
        state.task.rules.preview_target_chat_id = state.task.target_chat_id.clone();
        records::stage_downloads(&mut state, vec![media_item(16, "new")], Some(16), false).unwrap();
        assert_eq!(state.records[0].message_id, 16);
    }
}

#[test]
fn monitored_forward_skips_its_own_receipts_only_in_the_destination_chat() {
    let mut state = running_state();
    state.task.rules.publish_mode = "forward".into();
    state.task.target_chat_id = Some(state.task.peer_id.to_string());
    state.records = Arc::new(vec![download_record(12, None, "message", vec![16])]);
    state.record_positions.insert(12, 0);
    state.next_record_id = 2;
    state.task.target_count = 1;
    let mut other = recovery::restore_snapshot(state.snapshot());
    other.task.target_chat_id = Some((state.task.peer_id - 1).to_string());
    let items = vec![media_item(16, "copy"), media_item(17, "new")];
    records::stage_downloads(&mut other, items.clone(), Some(17), false).unwrap();
    assert_eq!(other.task.target_count, 3);

    records::stage_downloads(&mut state, items, Some(17), false).unwrap();
    assert_eq!(state.task.target_count, 2);
    assert_eq!(state.records[1].message_id, 17);
    assert_eq!(state.pending_scan_through, Some(17));
}

#[test]
fn restricted_album_uses_file_downloads_without_changing_the_next_post() {
    let mut state = running_state();
    state.task.rules.publish_mode = "forward".into();
    state.task.rules.group_mode = "auto".into();
    let mut group = vec![media_item(16, "a"), media_item(17, "b")];
    for item in &mut group {
        item.grouped_id = Some(889);
    }
    group[1].direct_forward_restricted = true;
    let mut selected = Vec::new();
    scanning::append_scan_group(&state.task, &mut selected, group, None).unwrap();
    scanning::append_scan_group(&state.task, &mut selected, vec![media_item(18, "c")], None)
        .unwrap();
    assert_eq!(
        records::stage_downloads(&mut state, selected, Some(18), false).unwrap(),
        [0, 1]
    );
    let plans = delivery::plan_batches(&state.task, &state.records);
    assert_eq!(plans.len(), 2);
    assert_eq!(plans[0].downloads, [0, 1]);
    assert_eq!(plans[0].members, [0, 1]);
    assert_eq!(plans[1].members, [2]);
    assert!(plans[1].downloads.is_empty());
    assert!(!state.records[2].forward_via_upload);
    assert_eq!(state.records[0].status, "pending");
}

#[test]
fn relay_two_albums_resume_only_unfinished_files_and_keep_confirmed_receipts() {
    let mut state = running_state();
    state.task.rules.publish_mode = "forward".into();
    state.task.rules.group_mode = "auto".into();
    let items = (0..10)
        .map(|i| {
            let mut video = media_item(16 + i, "caption");
            video.direct_forward_restricted = true;
            video.grouped_id = Some(if i < 5 { 990 } else { 991 });
            video
        })
        .collect();
    assert_eq!(
        records::stage_downloads(&mut state, items, Some(25), true)
            .unwrap()
            .len(),
        10
    );
    let plans = delivery::plan_batches(&state.task, &state.records);
    assert_eq!(plans.len(), 2);
    assert_eq!(plans[0].downloads, [0, 1, 2, 3, 4]);
    assert_eq!(plans[1].downloads, [5, 6, 7, 8, 9]);
    let records = Arc::make_mut(&mut state.records);
    for (i, record) in records[..5].iter_mut().enumerate() {
        record.status = "downloaded".into();
        record.published_message_ids = vec![100 + i as i32];
    }
    records[5].status = "downloaded".into();
    records[6].status = "failed".into();
    let mut restored = recovery::restore_snapshot(state.snapshot());
    assert_eq!(restored.pending_scan_through, Some(25));
    assert_eq!(restored.last_scanned_message_id, Some(15));
    let plans = delivery::plan_batches(&restored.task, &restored.records);
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].members, [5, 6, 7, 8, 9]);
    assert_eq!(plans[0].downloads, [6, 7, 8, 9]);
    assert!(delivery::verify_batch_files(&restored.snapshot(), 25).is_err());
    restored.task.rules.group_mode = "message".into();
    let plans = delivery::plan_batches(&restored.task, &restored.records);
    assert_eq!(plans.len(), 5);
    assert!(plans[0].downloads.is_empty());
    assert_eq!(plans[1].downloads, [6]);
    assert_eq!(restored.records[4].published_message_ids, [104]);
}

#[test]
fn retry_after_saved_forward_receipts_only_plans_cleanup_and_the_next_album() {
    let mut snapshot = running_state().snapshot();
    snapshot.task.status = "error".into();
    snapshot.task.rules.publish_mode = "forward".into();
    snapshot.task.rules.group_mode = "auto".into();
    snapshot.task.error = Some(state::INCOMPLETE_DELIVERY.into());
    snapshot.pending_scan_through = Some(25);
    let dir = source_directory(
        snapshot.task.account_id,
        snapshot.task.peer_id,
        Some(snapshot.task.task_id),
    );
    snapshot.records = Arc::new(
        (16..26)
            .map(|id| {
                let mut r =
                    download_record(id, Some(if id < 21 { 91 } else { 92 }), "video", vec![]);
                r.forward_via_upload = true;
                if id < 21 {
                    r.published_message_ids.push(100 + id);
                    r.local_path = Some(record_path(&dir, &r).display().to_string());
                } else {
                    r.status = "pending".into();
                    r.local_path = None;
                }
                r
            })
            .collect(),
    );
    let state = recovery::restore_snapshot(snapshot.clone());
    assert!(!state::can_start(&state));
    assert_eq!(state.task.status, "error");
    assert!(state.task.error.as_deref().unwrap().contains("跳过已确认"));
    let retry = state::pause_transition(&state, false).unwrap();
    assert_eq!(retry.records, snapshot.records);
    assert_eq!(retry.pending_scan_through, Some(25));
    let plans = delivery::plan_batches(&retry.task, &retry.records);
    assert_eq!(plans.len(), 2);
    assert!(plans[0].downloads.is_empty());
    assert!(plans[0]
        .members
        .iter()
        .all(|&i| !needs_primary(&retry.records[i], &retry.task.rules)));
    assert_eq!(plans[1].downloads, [5, 6, 7, 8, 9]);
    for kind in 0..5 {
        let mut bad = snapshot.clone();
        let first = &mut Arc::make_mut(&mut bad.records)[0];
        match kind {
            0 => first.publish_in_progress = true,
            1 => first.published_message_ids.clear(),
            2 => first.published_message_ids = vec![117],
            3 => first.published_message_ids = vec![0],
            _ => first.error = Some("uncertain".into()),
        }
        let state = recovery::restore_snapshot(bad);
        assert!(!state::can_start(&state));
        assert!(!state.task.error.as_deref().unwrap().contains("跳过已确认"));
    }
}

#[test]
fn failed_pre_scan_protection_check_can_retry_but_does_not_auto_send() {
    let mut snapshot = running_state().snapshot();
    snapshot.task.rules.publish_mode = "forward".into();
    snapshot.task.status = "error".into();
    snapshot.task.error =
        Some("来源群或消息已开启内容保护，不能转发或下载。请联系来源管理员确认权限。".into());
    snapshot.last_scanned_message_id = None;
    let restored = recovery::restore_snapshot(snapshot.clone());
    assert!(!state::can_start(&restored));
    assert!(restored.task.error.as_deref().unwrap().contains("重试"));
    let retry = state::pause_transition(&restored, false).unwrap();
    assert_eq!(retry.task.status, "pending");
    assert!(retry.task.error.is_none());
    assert!(retry.last_scanned_message_id.is_none());
    assert!(retry.records.is_empty());
    snapshot.task.error = Some("实际文件下载失败".into());
    let restored = recovery::restore_snapshot(snapshot);
    assert_eq!(restored.task.error.as_deref(), Some("实际文件下载失败"));
}

#[test]
fn forward_upload_stages_only_media_and_preserves_the_route_on_resume() {
    let mut state = running_state();
    state.task.rules.publish_mode = "forward".into();
    let video = media_item(16, "original");
    let mut text = media_item(17, "text");
    text.media_type = "message".into();
    assert_eq!(
        records::stage_downloads(&mut state, vec![video, text], Some(17), true).unwrap(),
        [0]
    );
    assert_eq!(state.task.target_count, 2);
    assert_eq!(state.task.downloaded_count, 1);
    assert_eq!(state.records[0].status, "pending");
    assert_eq!(state.records[1].status, "downloaded");
    let json = serde_json::to_value(state.snapshot()).unwrap();
    assert_eq!(json["records"][0]["forward_via_upload"], true);
    assert!(json["records"][1].get("forward_via_upload").is_none());
    let mut restored = recovery::restore_snapshot(serde_json::from_value(json).unwrap());
    assert!(restored.records[0].forward_via_upload);
    assert!(!restored.records[1].forward_via_upload);
    assert_eq!(
        records::stage_downloads(&mut restored, Vec::new(), Some(17), false).unwrap(),
        [0]
    );
    assert_eq!(restored.task.downloaded_count, 1);
    assert_eq!(restored.last_scanned_message_id, Some(15));
    let mut changed = restored.records[0].clone();
    changed.forward_via_upload = false;
    assert!(records::merge_batch(&mut restored, &[changed], &[]).is_err());
    let upload = &mut Arc::make_mut(&mut restored.records)[0];
    upload.status = "downloaded".into();
    assert!(delivery::verify_batch_files(&restored.snapshot(), 17).is_err());
    let upload = &mut Arc::make_mut(&mut restored.records)[0];
    upload.published_message_ids.push(931);
    upload.publish_in_progress = true;
    assert!(delivery::verify_batch_files(&restored.snapshot(), 17).is_err());
    Arc::make_mut(&mut restored.records)[0].publish_in_progress = false;
    assert!(delivery::verify_batch_files(&restored.snapshot(), 17).is_ok());
    let batches = delivery::publish_batches(&restored.task, &restored.records);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0][0].message_id, 17);
}

#[test]
fn staged_forward_counts_once_and_restarts_with_outstanding_receipts_only() {
    let mut state = running_state();
    state.task.rules.publish_mode = "forward".into();
    let items = vec![
        media_item(16, "a"),
        media_item(16, "a"),
        media_item(17, "b"),
    ];
    assert!(records::stage_downloads(&mut state, items, Some(17), false)
        .unwrap()
        .is_empty());
    assert_eq!(state.task.target_count, 2);
    assert_eq!(state.task.downloaded_count, 2);
    Arc::make_mut(&mut state.records)[0]
        .published_message_ids
        .push(999);
    let mut recovered = recovery::restore_snapshot(state.snapshot());
    assert_eq!(recovered.task.status, "error");
    assert!(recovered
        .task
        .error
        .as_deref()
        .unwrap()
        .contains("转发目标"));
    assert!(!state::can_start(&recovered));
    assert!(
        records::stage_downloads(&mut recovered, Vec::new(), Some(17), false)
            .unwrap()
            .is_empty()
    );
    assert_eq!(recovered.task.downloaded_count, 2);
    let remaining = delivery::publish_batches(&recovered.task, &recovered.records);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0][0].message_id, 17);
    assert_eq!(recovered.records[0].published_message_ids, [999]);
}

#[test]
fn old_empty_monitor_snapshots_only_seed_after_a_completed_scan() {
    let mut state = running_state();
    state.last_scanned_message_id = None;
    for status in ["pending", "paused", "error", "monitoring"] {
        state.task.status = status.into();
        let data = serde_json::to_value(state.snapshot()).unwrap();
        assert!(data.get("pending_scan_through").is_none());
        let restored = recovery::restore_snapshot(serde_json::from_value(data).unwrap());
        assert_eq!(
            restored.last_scanned_message_id,
            (status == "monitoring").then_some(0)
        );
    }
}

#[test]
fn empty_history_then_monitor_switches_to_incremental_without_skipping_a_burst() {
    let mut state = running_state();
    state.task.rules.download_mode = "both".into();
    state.task.limit = 2;
    state.last_scanned_message_id = None;
    let empty = state::end_snapshot(state.snapshot(), Ok(None), false);
    state::apply_completion(&mut state, empty, Ok(()));
    assert_eq!(state.task.status, "monitoring");
    assert_eq!(state.last_scanned_message_id, Some(0));
    let next = state::end_snapshot(state.snapshot(), Ok(Some(200)), false);
    state::apply_completion(&mut state, next, Ok(()));
    let quiet = state::end_snapshot(state.snapshot(), Ok(None), false);
    assert_eq!(quiet.last_scanned_message_id, Some(200));

    state.last_scanned_message_id = None;
    state.pause_requested = true;
    let interrupted = state::end_snapshot(state.snapshot(), Ok(None), false);
    assert_eq!(interrupted.last_scanned_message_id, None);
    state.pause_requested = false;
    state.task.monitor = false;
    let history = state::end_snapshot(state.snapshot(), Ok(None), false);
    assert_eq!(history.last_scanned_message_id, None);
    assert_eq!(history.task.status, "completed");
}

#[test]
fn empty_dialog_advances_on_first_message_and_date_only_applies_in_date_mode() {
    let mut state = running_state();
    let seed = state::end_snapshot(state.snapshot(), Ok(state::seed_cursor(None)), true);
    state::apply_completion(&mut state, seed, Ok(()));
    assert_eq!(state.last_scanned_message_id, Some(0));
    assert!(state::can_start(&state));
    let first = state::end_snapshot(state.snapshot(), Ok(Some(1)), false);
    assert_eq!(first.last_scanned_message_id, Some(1));
    state.task.rules.backfill_date = Some("1970-01-02".into());
    assert_eq!(
        scanning::backfill_timestamp(&state.task.rules).unwrap(),
        None
    );
    state.task.rules.backfill_mode = "date".into();
    assert_eq!(
        scanning::backfill_timestamp(&state.task.rules).unwrap(),
        Some(86400)
    );
}

#[test]
fn restored_batches_include_preview_only_and_honor_message_group_mode() {
    let mut task = filter_task();
    let mut records = vec![
        download_record(1, Some(11), "video", vec![]),
        download_record(2, Some(11), "video", vec![]),
    ];
    task.rules.preview_enabled = true;
    assert_eq!(delivery::publish_batches(&task, &records).len(), 1);
    task.rules.group_mode = "message".into();
    assert_eq!(delivery::publish_batches(&task, &records).len(), 2);
    records[0].preview_published = true;
    let batches = delivery::publish_batches(&task, &records);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0][0].message_id, 2);
    records[1].preview_published = true;
    assert!(delivery::publish_batches(&task, &records).is_empty());
    task.rules.publish_mode = "forward".into();
    assert!(task.rules.validate_rules().is_err());
}

#[test]
fn deduplication_requires_a_regular_complete_file() {
    let path = std::env::temp_dir().join(format!("tgdown-length-{}", std::process::id()));
    assert!(!file_complete(&std::env::temp_dir(), None));
    std::fs::write(&path, b"").unwrap();
    assert!(!file_complete(&path, None));
    std::fs::write(&path, b"123").unwrap();
    assert!(!file_complete(&path, Some(4)));
    assert!(file_complete(&path, Some(3)));
    std::fs::remove_file(&path).unwrap();
    assert!(!file_complete(&path, Some(3)));
}

#[tokio::test]
async fn cleanup_preserves_unselected_and_legacy_cover_files_without_requeue() {
    struct Save;
    impl Journal for Save {
        async fn begin(&self, _: &[TgDownloadRecord], _: &[i32], _: u16) -> Result<bool> {
            unreachable!()
        }
        async fn confirm(&self, _: &[TgDownloadRecord]) -> Result<()> {
            Ok(())
        }
    }
    let mut task = filter_task();
    task.task_id = -i64::from(std::process::id()) - 1;
    task.account_id = task.task_id;
    task.rules.publish_mode = "cover_reply".into();
    task.rules.cleanup_local_files = true;
    let dir = source_directory(task.account_id, task.peer_id, Some(task.task_id));
    std::fs::create_dir_all(&dir).unwrap();
    let mut records = vec![
        download_record(1, Some(42), "image", vec![100]),
        download_record(2, Some(42), "image", vec![]),
        download_record(3, Some(42), "image", vec![100]),
        download_record(4, Some(42), "file", vec![100]),
    ];
    for record in &mut records {
        let path = dir.join(format!(
            "{}-{}",
            record.message_id, record.original_file_name
        ));
        std::fs::write(&path, b"original").unwrap();
        record.local_path = Some(path.display().to_string());
        record.cover_published = true;
        record.publish_root_message_id = Some(100);
    }
    records[0].cover_image_confirmed = true;
    delivery::cleanup_batch(&task, &mut records, &Save)
        .await
        .unwrap();
    assert!(!dir.join("1-1.bin").exists());
    for id in 2..=4 {
        let path = dir.join(format!("{id}-{id}.bin"));
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        std::fs::remove_file(path).unwrap();
    }
    assert!(delivery::publish_batches(&task, &records).is_empty());
    for path in dir.ancestors().take(4) {
        let _ = std::fs::remove_dir(path);
    }
}

#[test]
fn only_a_task_owned_video_has_a_deletable_cover() {
    let task = filter_task();
    let mut record = download_record(104, None, "video", vec![401]);
    record.source_media = Some(TgMediaIdentity::Document(26));
    let base = source_directory(task.account_id, task.peer_id, Some(task.task_id));
    let source = record_path(&base, &record);
    record.local_path = Some(source.to_string_lossy().into_owned());
    let cover = video_cover_path(&source, task.task_id, record.message_id);
    assert_ne!(
        cover,
        video_cover_path(&source, task.task_id + 1, record.message_id)
    );
    assert_ne!(
        cover,
        video_cover_path(&source, task.task_id, record.message_id + 1)
    );
    assert_eq!(
        owned_paths(&task, &record).collect::<Vec<_>>(),
        [source, cover]
    );
    record.local_path = Some("/shared/104.bin".into());
    assert!(owned_paths(&task, &record).next().is_none());
}

#[tokio::test]
async fn unfinished_preview_preserves_original_and_processed_copy_across_restart() {
    #[derive(Default)]
    struct Save(std::sync::Mutex<Vec<Vec<TgDownloadRecord>>>);
    impl Journal for Save {
        async fn begin(&self, _: &[TgDownloadRecord], _: &[i32], _: u16) -> Result<bool> {
            unreachable!()
        }
        async fn confirm(&self, records: &[TgDownloadRecord]) -> Result<()> {
            self.0.lock().unwrap().push(records.to_vec());
            Ok(())
        }
    }
    let mut task = filter_task();
    task.task_id = -i64::from(std::process::id()) - 2;
    task.account_id = task.task_id;
    task.rules.publish_mode = "individual".into();
    task.rules.cleanup_local_files = true;
    task.rules.preview_enabled = true;
    task.rules.preview_frame_count = 12;
    let dir = source_directory(task.account_id, task.peer_id, Some(task.task_id));
    let mut video = download_record(7, None, "video", vec![501]);
    video.source_media = Some(TgMediaIdentity::Document(177));
    video.publish_root_message_id = Some(501);
    video.preview_root_message_id = Some(502);
    video.preview_frames_sent = 10;
    let source = record_path(&dir, &video);
    let processed = source
        .parent()
        .unwrap()
        .join("processed")
        .join(format!("{}", task.task_id))
        .join(format!("{}", video.message_id))
        .join("video.mp4");
    std::fs::create_dir_all(processed.parent().unwrap()).unwrap();
    std::fs::write(&source, b"original video").unwrap();
    std::fs::write(&processed, b"processed copy").unwrap();
    video.local_path = Some(format!("{}", source.display()));
    video.processed_path = Some(format!("{}", processed.display()));
    let snapshot = serde_json::to_vec(&[video]).unwrap();
    let mut restored: Vec<TgDownloadRecord> = serde_json::from_slice(&snapshot).unwrap();
    let journal = Save::default();
    assert!(delivery::cleanup_batch(&task, &mut restored, &journal)
        .await
        .is_err());
    assert!(journal.0.lock().unwrap().is_empty());
    assert_eq!(serde_json::to_vec(&restored).unwrap(), snapshot);
    assert_eq!(std::fs::read(&source).unwrap(), b"original video");
    assert_eq!(std::fs::read(&processed).unwrap(), b"processed copy");

    restored[0].preview_frames_sent = 12;
    restored[0].preview_published = true;
    delivery::cleanup_batch(&task, &mut restored, &journal)
        .await
        .unwrap();
    let saved = journal.0.lock().unwrap();
    assert_eq!(saved.len(), 2);
    let before = &saved[0][0];
    assert!(before.local_path.is_some() && before.processed_path.is_some());
    assert!(before.preview_published);
    assert_eq!(before.preview_frames_sent, 12);
    assert_eq!(before.preview_root_message_id, Some(502));
    assert_eq!(before.published_message_ids, [501]);
    let after = &saved[1][0];
    assert!(after.local_path.is_none() && after.processed_path.is_none());
    assert!(!source.exists() && !processed.exists());
    for path in processed.ancestors().skip(1).take(9) {
        let _ = std::fs::remove_dir(path);
    }
}

#[tokio::test]
async fn cleanup_requires_durable_receipts_and_ignores_unowned_files() {
    struct Save(bool);
    impl Journal for Save {
        async fn begin(&self, _: &[TgDownloadRecord], _: &[i32], _: u16) -> Result<bool> {
            unreachable!()
        }
        async fn confirm(&self, _: &[TgDownloadRecord]) -> Result<()> {
            if self.0 {
                Ok(())
            } else {
                Err(Error::Message("database offline".into()))
            }
        }
    }
    let mut task = filter_task();
    task.task_id = -(std::process::id() as i64);
    task.account_id = task.task_id;
    task.rules.publish_mode = "album".into();
    task.rules.cleanup_local_files = true;
    let dir = source_directory(task.account_id, task.peer_id, Some(task.task_id));
    let source = dir.join("1-1.bin");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&source, b"original").unwrap();
    let mut records = vec![
        download_record(1, Some(42), "video", vec![10]),
        download_record(2, Some(42), "video", vec![]),
    ];
    records[0].local_path = Some(source.to_string_lossy().into_owned());
    assert!(delivery::cleanup_batch(&task, &mut records, &Save(true))
        .await
        .is_err());
    assert!(source.is_file());
    records[1].published_message_ids.push(11);
    assert!(delivery::cleanup_batch(&task, &mut records, &Save(false))
        .await
        .is_err());
    assert_eq!(std::fs::read(&source).unwrap(), b"original");
    task.rules.preview_enabled = true;
    assert!(delivery::cleanup_batch(&task, &mut records, &Save(true))
        .await
        .is_err());
    assert!(source.is_file());
    task.rules.preview_enabled = false;
    delivery::cleanup_batch(&task, &mut records, &Save(true))
        .await
        .unwrap();
    assert!(!source.exists());
    assert!(records[0].local_path.is_none());
    assert!(records[1].local_path.is_some());
    for path in dir.ancestors().take(4) {
        let _ = std::fs::remove_dir(path);
    }
}
