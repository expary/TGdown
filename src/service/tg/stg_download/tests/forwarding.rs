use super::super::{delivery, records, recovery, scanning, state};
use super::running_state;
use crate::service::tg::media_files::{record_path, source_directory};
use crate::service::tg::media_pipeline::needs_primary;
use crate::service::tg::test_fixtures::{download_record, media_item};
use std::sync::Arc;

#[test]
fn monitored_forward_skips_its_own_receipts_only_in_the_destination_chat() {
    let mut state = running_state();
    state.task.rules.publish_mode = "forward".into();
    state.task.target_chat_id = Some(state.task.peer_id.to_string());
    state.records = Arc::new(vec![download_record(12, None, "message", vec![16])].into());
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
    for (i, record) in records.iter_mut().take(5).enumerate() {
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
    assert!(delivery::verify_batch_files(&restored.snapshot(), 17).is_err());
    let batches = delivery::publish_batches(&restored.task, &restored.records);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0][0].message_id, 17);
    Arc::make_mut(&mut restored.records)[1]
        .published_message_ids
        .push(932);
    assert!(delivery::verify_batch_files(&restored.snapshot(), 17).is_ok());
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
