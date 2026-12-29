use super::super::recovery::{reconcile_cover_reply_records, restored_task_status};
use super::super::state::should_schedule_task;
use super::super::{delivery, recovery, scanning, state};
use super::{restored_album, running_state};
use crate::model::tg::args::atg_download_template::TgTemplateRules;
use crate::service::tg::media_pipeline::{needs_preview, needs_primary};
use crate::service::tg::test_fixtures::{download_record, filter_task};
use std::sync::Arc;

#[test]
fn task_download_threads_survive_snapshot_restart_with_legacy_defaults() {
    use crate::model::tg::download_persistence::DownloadSnapshot;
    use serde_json::{json, Value};

    let mut state = running_state();
    state.task.status = "paused".into();
    state.pause_requested = true;
    for (stored, expected) in [
        (None, 4),
        (Some(0), 4),
        (Some(1), 1),
        (Some(4), 4),
        (Some(16), 16),
        (Some(17), 4),
        (Some(255), 4),
    ] {
        let mut payload = serde_json::to_value(state.snapshot()).unwrap();
        match stored {
            Some(value) => payload["task"]["download_threads"] = json!(value),
            None => {
                payload["task"]
                    .as_object_mut()
                    .unwrap()
                    .remove("download_threads");
            }
        }
        let saved: DownloadSnapshot = serde_json::from_value(payload).unwrap();
        let restored = recovery::restore_snapshot(saved);
        assert_eq!(restored.task.download_threads, expected);
        assert_eq!(restored.task.status, "paused");
        assert_eq!(restored.last_scanned_message_id, Some(15));
        assert!(!state::can_start(&restored));
        let persisted: Value = serde_json::to_value(restored.snapshot()).unwrap();
        assert_eq!(persisted["task"]["download_threads"], expected);
        let resumed = state::pause_transition(&restored, false).unwrap();
        let restarted = recovery::restore_snapshot(
            serde_json::from_slice(&serde_json::to_vec(&resumed).unwrap()).unwrap(),
        );
        assert_eq!(restarted.task.download_threads, expected);
        assert!(state::can_start(&restarted));
    }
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
    let mut records: crate::model::tg::record_history::RecordHistory = vec![
        download_record(1, Some(42), "image", vec![]),
        download_record(2, Some(42), "image", vec![]),
        download_record(3, Some(42), "video", vec![900]),
        download_record(4, Some(43), "image", vec![]),
    ]
    .into();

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
    let mut records: crate::model::tg::record_history::RecordHistory = vec![
        download_record(20, Some(61), "image", vec![]),
        download_record(21, Some(61), "image", vec![]),
    ]
    .into();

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
    let mut records: crate::model::tg::record_history::RecordHistory = vec![
        download_record(30, Some(71), "image", vec![]),
        download_record(31, Some(71), "video", vec![]),
    ]
    .into();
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
    let mut records: crate::model::tg::record_history::RecordHistory = vec![
        download_record(10, Some(51), "image", vec![]),
        download_record(11, Some(51), "image", vec![]),
        download_record(12, Some(52), "video", vec![]),
        download_record(13, Some(52), "image", vec![]),
    ]
    .into();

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
    recovery::restore_status(&mut task, true, &Default::default());
    assert_eq!(task.status, "paused");
    assert!(!should_schedule_task(&task.status, task.monitor));
    task.rules.preview_enabled = true;
    task.status = "running".into();
    recovery::restore_status(&mut task, false, &Default::default());
    assert_eq!(task.status, "error");
    assert!(!should_schedule_task(&task.status, task.monitor));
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
    snapshot.records = Arc::new(vec![record.clone()].into());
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
fn missing_part_detail_is_taken_from_the_unfinished_member_only() {
    let mut task = filter_task();
    task.status = "error".into();
    task.rules.publish_mode = "album".into();
    task.error = Some("FILE_PART_MISSING".into());
    let mut confirmed = download_record(16, Some(1), "video", vec![501]);
    confirmed.error = Some("FILE_PART_MISSING 123".into());
    let mut current = download_record(17, Some(1), "video", vec![]);
    current.error = Some("相册第 2/2 个文件 FILE_PART_MISSING 962".into());
    let records = vec![confirmed, current].into();
    for _ in 0..2 {
        recovery::restore_status(&mut task, false, &records);
        let diagnosis = task.error.as_deref().unwrap();
        assert!(!diagnosis.contains("123"), "{diagnosis}");
        assert_eq!(diagnosis.matches("962").count(), 1);
        assert!(diagnosis.contains("核对"));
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
        snapshot.records = Arc::new(vec![record.clone()].into());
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
    state::apply_completion(&mut state, empty, &Ok(()));
    assert_eq!(state.task.status, "monitoring");
    assert_eq!(state.last_scanned_message_id, Some(0));
    let next = state::end_snapshot(state.snapshot(), Ok(Some(200)), false);
    state::apply_completion(&mut state, next, &Ok(()));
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
    state::apply_completion(&mut state, seed, &Ok(()));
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
    let mut records: crate::model::tg::record_history::RecordHistory = vec![
        download_record(1, Some(11), "video", vec![]),
        download_record(2, Some(11), "video", vec![]),
    ]
    .into();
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
