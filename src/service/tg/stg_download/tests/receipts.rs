use super::super::{delivery, queries, records, recovery, registry, state};
use super::running_state;
use crate::common::error::Error;
use crate::model::tg::download_persistence::{DownloadSnapshot, TgDownloadPersistence};
use crate::service::tg::test_fixtures::{download_record, filter_task};
use std::sync::Arc;

#[test]
fn cover_image_replies_need_independent_receipts_after_restart() {
    use crate::service::tg::receipts;
    let mut task = filter_task();
    task.rules.publish_mode = "cover_reply".into();
    task.rules.cover_source = "video_reply".into();
    let mut batch = vec![
        download_record(16, Some(8), "video", vec![501]),
        download_record(17, Some(8), "image", vec![502]),
        download_record(18, Some(8), "image", vec![]),
        download_record(19, Some(8), "image", vec![]),
    ];
    for r in &mut batch {
        r.publish_root_message_id = Some(500);
        r.cover_published = true;
    }
    batch[0].cover_message_ids = vec![500];
    batch[1].cover_image_reply = true;
    batch[2].cover_image_reply = true;
    let mut restored = super::restored_album(&task, &batch);
    let counts = registry::ReceiptCounts::read(&restored.clone().into(), &task);
    assert_eq!((counts.confirmed, counts.excluded), (2, 1));
    assert!(records::has_cleanup_receipt(&task.rules, &restored[1]));
    assert!(!records::has_cleanup_receipt(&task.rules, &restored[2]));
    assert!(records::needs_batch(&task, &restored[2]));
    assert!(!records::needs_batch(&task, &restored[3]));
    for invalid in [500, 501, 502] {
        restored[2].published_message_ids = vec![invalid];
        assert!(receipts::validate(&task, &restored).is_err());
    }
    restored[2].published_message_ids = vec![503];
    receipts::validate(&task, &restored).unwrap();
    assert!(delivery::publish_batches(&task, &restored.clone().into()).is_empty());
    let counts = registry::ReceiptCounts::read(&restored.into(), &task);
    assert_eq!((counts.confirmed, counts.excluded), (3, 1));
}

#[test]
fn task_list_counts_confirmed_forwarded_records_once() {
    let mut task = filter_task();
    task.downloaded_count = 3;
    let records: crate::model::tg::record_history::RecordHistory = vec![
        download_record(1, None, "photo", vec![11, 12]),
        download_record(2, None, "photo", vec![0, -1]),
        download_record(3, None, "photo", vec![]),
    ]
    .into();
    let local = serde_json::to_value(queries::listed_task(task.clone(), || {
        registry::ReceiptCounts::read(&records, &task)
    }))
    .unwrap();
    assert_eq!(local["downloaded_count"], 3);
    assert!(local.get("forwarded_count").is_none());
    task.rules.publish_mode = "forward".into();
    let forward = serde_json::to_value(queries::listed_task(task.clone(), || {
        registry::ReceiptCounts::read(&records, &task)
    }))
    .unwrap();
    assert_eq!(forward["forwarded_count"], 1);
    assert_eq!(forward["task_id"], "1");
    assert!(forward.get("records").is_none());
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
    state.records = Arc::new(vec![first.clone(), missing, last.clone()].into());
    state.record_positions.extend([(16, 0), (17, 1), (18, 2)]);
    let task = state.task.clone();
    registry::test_tasks().await.insert(task.task_id, state);
    let err = delivery::publish_pending(&task, 0, |_, _| false)
        .await
        .unwrap_err();
    let state = registry::test_tasks().await.remove(&task.task_id).unwrap();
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
    state.records = Arc::new(rows.clone().into());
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

// Exercise the same member attribution, end-of-cycle snapshot and recovery
// as the worker, using the error produced by the mock album RPCs.
pub(crate) async fn check_repair_recovery(
    failure: crate::service::tg::delivery_error::DeliveryFailure,
    cause: &str,
) {
    let databases = &crate::config::APPCOFIG.databases;
    assert_eq!(databases.len(), 1);
    assert_eq!(databases[0].uri, "sqlite::memory:");
    assert!(TgDownloadPersistence::load_all().await.unwrap().is_empty());
    let mut current = running_state();
    let id = 290001;
    current.task.task_id = id;
    current.task.monitor = false;
    current.task.rules.publish_mode = "album".into();
    current.task.target_count = 3;
    current.task.downloaded_count = 3;
    current.pending_scan_through = Some(25);
    let rows = vec![
        download_record(16, Some(1), "video", vec![501]),
        download_record(17, Some(1), "video", vec![]),
        download_record(18, Some(1), "video", vec![]),
    ];
    current.records = Arc::new(rows.clone().into());
    current.record_positions.extend([(16, 0), (17, 1), (18, 2)]);
    records::merge_batch(&mut current, &rows, &[17, 18]).unwrap();
    records::record_failure(&mut current, &rows, &failure);
    let mut saved = state::end_snapshot(current.snapshot(), Err(failure.error), false);
    if cause == "补读" {
        // Some old headers have a generic error while the record is specific.
        saved.task.error = Some("保存任务失败".into());
    }
    for round in 1..=2 {
        TgDownloadPersistence::save_state(&saved).await.unwrap();
        let restored =
            recovery::restore_snapshot(TgDownloadPersistence::load_one(id).await.unwrap());
        assert!(!state::can_start(&restored));
        assert_eq!(restored.task.status, "error");
        assert_eq!(restored.last_scanned_message_id, Some(15));
        assert_eq!(restored.pending_scan_through, Some(25));
        assert_eq!(restored.records[0], rows[0]);
        assert_eq!(restored.records[1], rows[1]);
        assert!(!restored.records[2].publish_in_progress);
        assert_eq!(restored.records[2].local_path, rows[2].local_path);
        let message = restored.task.error.as_deref().unwrap();
        assert!(message.contains("核对"));
        if cause == "补读" {
            assert!(message.contains("保存任务失败"));
        }
        for detail in [message, restored.records[2].error.as_deref().unwrap()] {
            assert!(
                detail.contains("FILE_PART_MISSING") && detail.contains(cause),
                "{detail}"
            );
            assert_eq!(detail.matches("962").count(), 1);
            assert_eq!(detail.matches("2/2").count(), 1);
        }
        if round == 2 {
            assert_eq!(restored.task.error, saved.task.error);
        }
        saved = restored.snapshot();
    }
    TgDownloadPersistence::delete_state(id).await.unwrap();
}

#[test]
fn version_covers_receipts_previews_and_errors_but_is_not_checkpointed() {
    let mut state = running_state();
    let mut item = download_record(1, None, "video", vec![]);
    state.records = Arc::new(vec![item.clone()].into());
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
fn journal_rejects_a_bad_second_item_without_changing_the_first() {
    use crate::model::tg::args::atg_download::TgMediaIdentity::{Document, Photo};
    let mut state = running_state();
    let mut first = download_record(20, Some(77), "image", vec![501]);
    first.source_media = Some(Photo(21));
    let mut second = download_record(21, Some(77), "image", vec![]);
    second.source_media = Some(Document(22));
    state.records = Arc::new(vec![first.clone(), second.clone()].into());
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

#[tokio::test]
async fn journal_rejects_mismatched_receipts_and_updates_the_right_position() {
    let mut state = running_state();
    state.records = Arc::new(
        vec![
            download_record(92, None, "video", vec![]),
            download_record(8, None, "video", vec![]),
        ]
        .into(),
    );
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
    let batches = delivery::publish_batches(&task, &records.into());
    assert_eq!(batches.len(), 2);
    assert_eq!(
        batches[0].iter().map(|r| r.message_id).collect::<Vec<_>>(),
        [1, 3]
    );
    assert_eq!(batches[1][0].message_id, 2);
}

#[test]
fn contradictory_receipts_stop_recovery_resume_and_cursor_commit() {
    for (mode, upload) in [("forward", false), ("forward", true), ("individual", false)] {
        for ids in [vec![0], vec![-1], vec![701, 0], vec![701, 701]] {
            let mut snapshot = running_state().snapshot();
            snapshot.pending_scan_through = Some(25);
            snapshot.task.rules.publish_mode = mode.into();
            let mut record = download_record(21, None, "video", ids.clone());
            record.forward_via_upload = upload;
            snapshot.records = Arc::new(vec![record].into());
            let state = recovery::restore_snapshot(snapshot);
            assert_eq!(state.task.status, "error");
            assert!(state.task.error.as_ref().unwrap().contains("核对"));
            assert!(!state::can_start(&state));
            assert!(state::pause_transition(&state, false).is_err());
            assert_eq!(state.records[0].published_message_ids, ids);
            assert!(!records::has_cleanup_receipt(
                &state.task.rules,
                &state.records[0]
            ));
            assert_eq!(
                registry::ReceiptCounts::read(&state.records, &state.task).confirmed,
                0
            );
            let snapshot = state.snapshot();
            let outcome = delivery::verify_batch_files(&snapshot, 25).map(|()| Some(25));
            let result = state::end_snapshot(snapshot, outcome, false);
            assert_eq!(result.task.status, "error");
            assert_eq!(result.last_scanned_message_id, Some(15));
            assert_eq!(result.pending_scan_through, Some(25));
        }
    }
    for (ids, ready) in [(vec![], false), (vec![701], true), (vec![701, 702], true)] {
        let mut snapshot = running_state().snapshot();
        snapshot.pending_scan_through = Some(25);
        snapshot.task.rules.publish_mode = "forward".into();
        snapshot.records = Arc::new(vec![download_record(21, None, "video", ids)].into());
        let state = recovery::restore_snapshot(snapshot);
        let retry = state::pause_transition(&state, false).unwrap();
        assert_eq!(delivery::verify_batch_files(&retry, 25).is_ok(), ready);
        assert_eq!(
            delivery::publish_batches(&retry.task, &retry.records).is_empty(),
            ready
        );
    }
}

#[test]
fn destination_scopes_ignore_shared_roots_and_reject_repeated_sends_across_batches() {
    use crate::service::tg::receipts;
    let mut snapshot = running_state().snapshot();
    snapshot.task.rules.publish_mode = "individual".into();
    snapshot.task.target_chat_id = Some("-123".into());
    snapshot.task.rules.preview_enabled = true;
    snapshot.task.rules.preview_target_chat_id = Some("-321".into());
    let mut a = download_record(16, None, "video", vec![701]);
    a.publish_root_message_id = Some(701);
    a.preview_published = true;
    a.preview_root_message_id = Some(701);
    let mut b = download_record(17, None, "video", vec![]);
    b.publish_root_message_id = Some(701);
    snapshot.records = Arc::new(vec![a, b.clone()].into());
    receipts::validate(&snapshot.task, snapshot.records.iter()).unwrap();
    let mut wrong = snapshot.task.clone();
    wrong.rules.preview_target_chat_id = Some("-123".into());
    assert!(receipts::validate(&wrong, snapshot.records.iter()).is_err());
    let mut state = recovery::restore_snapshot(snapshot);
    b.published_message_ids.push(701);
    assert!(records::merge_batch(&mut state, &[b.clone()], &[]).is_err());
    assert!(state.records[1].published_message_ids.is_empty());
    b.published_message_ids = vec![702];
    b.preview_published = true;
    for root in [None, Some(0), Some(701)] {
        b.preview_root_message_id = root;
        assert!(records::merge_batch(&mut state, &[b.clone()], &[]).is_err());
    }
    b.preview_root_message_id = Some(702);
    records::merge_batch(&mut state, &[b], &[]).unwrap();
}
