use super::super::scanning::{
    filter_task_group, normalized_order, scan_ascending, task_media_matches, task_order,
};
use super::super::source::ensure_message_peer;
use super::super::{records, recovery, scanning, state};
use super::running_state;
use crate::model::tg::args::atg_download::{TgDownloadTask, TgMediaItem, TgMediaScan};
use crate::service::tg::test_fixtures::{filter_task, media_item};
use grammers_session::types::PeerId;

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
fn task_order_uses_the_template_even_when_an_older_form_sent_its_own_order() {
    assert_eq!(task_order(Some("desc"), None, Some("asc")).unwrap(), "asc");
    assert_eq!(task_order(None, Some(true), Some("desc")).unwrap(), "desc");
    assert!(task_order(Some("asc"), None, Some("bad")).is_err());
    assert_eq!(task_order(None, None, None).unwrap(), "desc");
    assert_eq!(task_order(None, Some(true), None).unwrap(), "asc");
    assert_eq!(task_order(Some("asc"), None, None).unwrap(), "asc");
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
    let mut download_only = state.task.clone();
    download_only.rules.publish_mode = "none".into();
    let mut capped = scanning::ScanWindow::new(
        Some(&download_only),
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
    use super::super::scanning::{within_scan_window, MAX_SCAN_MESSAGES};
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
    use super::super::scanning::{within_scan_window, MAX_SCAN_MESSAGES};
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
fn daily_history_scans_all_matches_in_bounded_pages_and_resumes_complete_albums() {
    use super::super::daily;
    use std::num::NonZeroU16;

    let start = 1_767_225_600; // 2026-01-01 00:00:00 UTC.
    for publish_mode in ["forward", "album"] {
        for scope in ["all", "date"] {
            let mut state = running_state();
            state.last_scanned_message_id = None;
            state.task.order = "asc".into();
            state.task.rules.publish_mode = publish_mode.into();
            state.task.rules.group_mode = "album".into();
            state.task.rules.backfill_mode = scope.into();
            state.task.rules.backfill_date = Some("2026-01-01".into());
            state.task.rules.daily_forward_limit = Some(50);
            let mut window =
                scanning::ScanWindow::new(Some(&state.task), None, None, 50, NonZeroU16::new(500))
                    .unwrap();
            for id in (1..=6001).rev() {
                if !window.wants_more() {
                    break;
                }
                // The album starts at the 5000th source message in this page.
                let group = (1000..=1002).contains(&id).then_some(42);
                let mut item = media_item(id, "");
                item.grouped_id = group;
                if !window.push(id, start, group, Some(item)).unwrap() {
                    break;
                }
            }
            let page = window.finish(true, false).unwrap();
            assert_eq!(page.items.len(), 5002);
            assert_eq!(page.before, Some(1000));
            assert_eq!(page.through, Some(6001));
            assert_eq!(
                page.items
                    .iter()
                    .filter(|i| i.grouped_id == Some(42))
                    .count(),
                3
            );
            assert!(
                records::stage_page(&mut state, page.items, page.through, false, page.before,)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(state.task.downloaded_count, 0);
            assert!(state.task.daily.is_none());
            assert!(state.records.iter().all(|r| r.local_path.is_none()));

            let saved = state::end_snapshot(state.snapshot(), Ok(None), false);
            let mut state = recovery::restore_snapshot(
                serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap(),
            );
            assert_eq!(state.task.status, "pending");
            assert_eq!(state.history_scan.unwrap().selected, 5002);
            assert_eq!(state.last_scanned_message_id, None);
            let mut next = scanning::ScanWindow::new(
                Some(&state.task),
                None,
                state.history_scan,
                50,
                NonZeroU16::new(500),
            )
            .unwrap();
            for id in (1..=999).rev() {
                assert!(next.wants_more());
                assert!(next
                    .push(id, start, None, Some(media_item(id, "")))
                    .unwrap());
            }
            if scope == "date" {
                // The earlier date terminates the history scope without taking
                // another item or replacing the original newest-message cursor.
                assert!(!next
                    .push(0, start - 1, None, Some(media_item(0, "too old")))
                    .unwrap());
            }
            let page = next.finish(true, scope == "all").unwrap();
            assert_eq!(page.items.len(), 999);
            assert_eq!(page.before, None);
            assert_eq!(page.through, Some(6001));
            records::stage_page(&mut state, page.items, page.through, false, page.before).unwrap();
            assert_eq!(state.records.len(), 6001);
            assert!(state.records.iter().map(|r| r.message_id).eq(1..=6001));
            assert_eq!(state.history_scan, None);
            assert_eq!(state.last_scanned_message_id, None);
            assert_eq!(state.pending_scan_through, Some(6001));
            assert_eq!(daily::active(&state.task, state.records.len()).len(), 50);
            let queue = state.task.daily.unwrap();
            assert_eq!((queue.used, queue.admitted, queue.queued), (50, 50, 5951));
            assert!(state.records.iter().skip(50).all(|r| {
                r.status == "queued" && r.local_path.is_none() && r.published_message_ids.is_empty()
            }));
        }
    }
}

#[test]
fn daily_count_history_respects_explicit_count_and_the_final_album() {
    let mut task = filter_task();
    task.rules.publish_mode = "album".into();
    task.rules.group_mode = "album".into();
    task.rules.backfill_mode = "count".into();
    task.rules.daily_forward_limit = Some(50);
    let mut window =
        scanning::ScanWindow::new(Some(&task), None, None, 600, std::num::NonZeroU16::new(500))
            .unwrap();
    for id in (400..=1000).rev() {
        let group = (400..=401).contains(&id).then_some(42);
        let mut item = media_item(id, "");
        item.grouped_id = group;
        assert!(window.push(id, 0, group, Some(item)).unwrap());
    }
    assert!(!window
        .push(399, 0, None, Some(media_item(399, "lookahead")))
        .unwrap());
    assert!(!window.wants_more());
    let page = window.finish(false, false).unwrap();
    assert_eq!(page.before, None);
    assert_eq!(page.through, Some(1000));
    assert_eq!(page.items.len(), 601); // The 600th match belongs to a 2-item album.
    assert_eq!(page.items.last().unwrap().message_id, 400);
}

#[test]
fn download_only_history_still_rejects_more_than_the_initial_match_cap() {
    for scope in ["count", "all", "date"] {
        let mut task = filter_task();
        task.rules.backfill_mode = scope.into();
        task.rules.backfill_date = Some("1970-01-01".into());
        assert!(task.rules.daily_limit().is_none());
        let mut window =
            scanning::ScanWindow::new(Some(&task), None, None, 600, std::num::NonZeroU16::new(500))
                .unwrap();
        for id in (2..=501).rev() {
            assert!(window.push(id, 0, None, Some(media_item(id, ""))).unwrap());
        }
        let error = window
            .push(1, 0, None, Some(media_item(1, "")))
            .unwrap_err();
        assert!(error.to_string().contains("首次回溯匹配超过 500 条"));
    }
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
        download_threads: 4,
        order: "desc".into(),
        monitor: true,
        template_id: Some(3),
        account_name: None,
        template_revision: None,
        template_history: Vec::new(),
        daily: None,
        template_update: None,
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
        source_tg_video: false,
        file_name: "clip.mp4".into(),
        media_type: media_type.into(),
        size: None,
        grouped_id: None,
        reply_to_message_id: None,
        caption: caption.into(),
        caption_entities: Vec::new(),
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
fn caption_entities_stay_with_the_original_message_across_a_frozen_scan() {
    use crate::model::tg::args::atg_caption::{TgCaptionEntity, TgCaptionKind};
    let mut state = running_state();
    let mut item = media_item(50, "🌏 COPY");
    let code = TgCaptionEntity {
        offset: 3,
        length: 4,
        kind: TgCaptionKind::Code,
    };
    item.caption_entities.push(code.clone());
    records::stage_downloads(&mut state, vec![item], Some(50), false).unwrap();
    let bytes = serde_json::to_vec(&state.snapshot()).unwrap();
    let restored: crate::model::tg::download_persistence::DownloadSnapshot =
        serde_json::from_slice(&bytes).unwrap();
    let record = restored
        .records
        .iter()
        .find(|r| r.message_id == 50)
        .unwrap();
    assert_eq!(record.caption, "🌏 COPY");
    assert_eq!(record.caption_entities, [code]);
}
