use super::super::{delivery, queries, records, recovery, registry, state};
use super::running_state;
use crate::common::error::Error;
use crate::model::tg::download_persistence::{DownloadSnapshot, TgDownloadPersistence};
use crate::service::tg::test_fixtures::{download_record, filter_task};
use std::sync::Arc;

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
    registry::test_tasks().await.insert(task.task_id, state);
    let err = delivery::publish_pending(&task).await.unwrap_err();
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
