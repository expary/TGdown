//! Synthetic Telegram windows. Only the SQLite test touches storage, and it
//! requires a private, in-memory application database.
use super::super::{
    checkpoint::CHECKPOINTS,
    daily, delivery, records, recovery,
    registry::{self, DownloadTaskState},
    scanning, state, template_sync,
};
use super::running_state;
use crate::model::tg::{
    args::{
        atg_download::TgMediaItem,
        atg_download_template::{TgDownloadTemplate, TgTemplateRules},
    },
    download_persistence::TgDownloadPersistence,
};
use crate::service::tg::test_fixtures::media_item;
use chrono::{DateTime, FixedOffset, NaiveDate};

fn source(limit: u16, monitor: bool) -> DownloadTaskState {
    let mut s = running_state();
    s.last_scanned_message_id = None;
    s.task.monitor = monitor;
    s.task.target_chat_id = Some("-22".into());
    s.task.target_chat_type = Some("group".into());
    s.task.rules.publish_mode = "forward".into();
    s.task.rules.daily_forward_limit = Some(limit);
    s.task.rules.download_mode = if monitor { "both" } else { "history" }.into();
    s.task.rules.backfill_mode = "all".into();
    s
}

fn time(day: NaiveDate) -> DateTime<FixedOffset> {
    day.and_hms_opt(12, 0, 0).unwrap().and_utc().fixed_offset()
}

fn items(ids: impl Iterator<Item = i32>) -> Vec<TgMediaItem> {
    ids.map(|id| media_item(id, "capture")).collect()
}

fn stage(
    s: &mut DownloadTaskState,
    day: NaiveDate,
    incoming: Vec<TgMediaItem>,
    through: i32,
) -> Vec<usize> {
    records::stage_page_at(s, incoming, Some(through), false, None, &time(day)).unwrap()
}

fn send(s: &mut DownloadTaskState) -> Vec<i32> {
    let mut sent = vec![];
    for mut batch in delivery::publish_batches(&s.task, &s.records) {
        for r in &mut batch {
            assert!(r.published_message_ids.is_empty());
            assert_eq!(r.status, "downloaded");
            r.published_message_ids.push(100_000 + r.message_id);
            sent.push(r.message_id);
        }
        records::merge_batch(s, &batch, &[]).unwrap();
    }
    if let Some(through) = s.pending_scan_through {
        delivery::verify_batch_files(&s.snapshot(), through).unwrap();
    }
    let candidate = state::end_snapshot(s.snapshot(), Ok(None), false);
    state::apply_completion(s, candidate, &Ok(()));
    sent
}

fn restart(s: &DownloadTaskState) -> DownloadTaskState {
    recovery::restore_snapshot(
        serde_json::from_slice(&serde_json::to_vec(&s.snapshot()).unwrap()).unwrap(),
    )
}

#[test]
fn ten_thousand_history_items_are_paged_and_only_the_daily_prefix_is_sent() {
    let mut s = source(50, true);
    let day = daily::today();
    s.task.order = "asc".into();
    for high in [10000, 5000] {
        let mut scan = scanning::ScanWindow::new(
            Some(&s.task),
            None,
            s.history_scan,
            50,
            std::num::NonZeroU16::new(500),
        )
        .unwrap();
        for n in (high - 4999..=high).rev() {
            assert!(scan.push(n, 0, None, Some(media_item(n, ""))).unwrap());
        }
        assert!(!scan.wants_more());
        let window = scan.finish(true, false).unwrap();
        assert_eq!(window.through, Some(10000));
        assert_eq!(window.before, (high > 5000).then_some(5001));
        records::stage_page_at(
            &mut s,
            window.items,
            window.through,
            false,
            window.before,
            &time(day),
        )
        .unwrap();
        if high > 5000 {
            assert!(delivery::plan_batches(&s.task, &s.records).is_empty());
            let page = state::end_snapshot(s.snapshot(), Ok(None), false);
            s = recovery::restore_snapshot(page);
            assert_eq!(s.task.status, "pending");
            assert!(state::admit(&mut s).is_some());
        }
    }
    assert_eq!(s.task.target_count, 10000);
    assert_eq!(s.task.downloaded_count, 50);
    assert_eq!(send(&mut s), (1..=50).collect::<Vec<_>>());
    assert_eq!(s.task.daily.unwrap().queued, 9950);
    s = restart(&s);
    assert_eq!(s.task.status, "monitoring");
    let cycle = state::admit(&mut s).unwrap();
    assert_eq!(cycle.after_message_id, Some(10000));
    assert_eq!(cycle.pending_scan_through, None);
    stage(&mut s, day, items(10000..=10003), 10004);
    assert!(send(&mut s).is_empty());
    assert_eq!(s.task.target_count, 10003);
    assert_eq!(s.task.daily.unwrap().queued, 9953);
    assert_eq!(daily::cursor(&s.task), Some(10004));
    assert_eq!(s.last_scanned_message_id, None);
    let tomorrow = day.succ_opt().unwrap();
    assert!(daily::ready(&s.task, tomorrow));
    stage(&mut s, tomorrow, vec![], 10004);
    assert_eq!(send(&mut s), (51..=100).collect::<Vec<_>>());
    assert_eq!(s.task.daily.unwrap().queued, 9903);
    assert_eq!(s.task.daily.unwrap().used, 50);
}

#[test]
fn daily_history_resumes_an_old_backfill_cap_error_from_its_saved_page() {
    let mut s = source(2, false);
    s.task.order = "asc".into();
    let day = daily::today();
    let cap = std::num::NonZeroU16::new(500);
    let mut scan = scanning::ScanWindow::new(Some(&s.task), None, None, 50, cap).unwrap();
    for id in (1001..=6000).rev() {
        let item = (id % 10 == 0).then(|| media_item(id, "capture"));
        assert!(scan.push(id, 0, None, item).unwrap());
    }
    let page = scan.finish(true, false).unwrap();
    assert_eq!(page.items.len(), 500);
    assert_eq!(page.before, Some(1001));
    records::stage_page_at(
        &mut s,
        page.items,
        page.through,
        false,
        page.before,
        &time(day),
    )
    .unwrap();
    assert!(delivery::publish_batches(&s.task, &s.records).is_empty());
    // The old scanner could save a sparse first page, then fail when the next
    // page brought the cumulative selection over the server's 500-item cap.
    let failed = state::end_snapshot(
        s.snapshot(),
        Err(crate::common::error::Error::bad_request(
            "首次回溯匹配超过 500 条，本轮未下载",
        )),
        false,
    );
    s = recovery::restore_snapshot(failed);
    assert_eq!(s.task.status, "error");
    assert_eq!(s.history_scan.unwrap().selected, 500);
    let resume = state::pause_transition(&s, false).unwrap();
    state::apply_control(&mut s, resume);
    let cycle = state::admit(&mut s).unwrap();
    assert_eq!(cycle.history_scan.unwrap().before, 1001);
    let mut scan =
        scanning::ScanWindow::new(Some(&s.task), None, cycle.history_scan, 50, cap).unwrap();
    for id in (1..=1000).rev() {
        let item = (id % 10 == 0).then(|| media_item(id, "capture"));
        assert!(scan.push(id, 0, None, item).unwrap());
    }
    let page = scan.finish(true, true).unwrap();
    assert_eq!(page.items.len(), 100);
    assert_eq!(page.before, None);
    records::stage_page_at(
        &mut s,
        page.items,
        page.through,
        false,
        page.before,
        &time(day),
    )
    .unwrap();
    assert!(s.history_scan.is_none());
    assert_eq!(s.task.target_count, 600);
    assert_eq!(send(&mut s), [10, 20]);
    assert_eq!(s.task.daily.unwrap().used, 2);
    assert_eq!(s.task.daily.unwrap().queued, 598);
    s = restart(&s);
    stage(&mut s, day.succ_opt().unwrap(), vec![], 6000);
    assert_eq!(send(&mut s), [30, 40]);
    assert_eq!(s.task.daily.unwrap().queued, 596);
}

#[test]
fn download_publish_and_bot_never_start_deferred_files_or_double_charge_retries() {
    for mode in ["account", "bot"] {
        let mut s = source(2, true);
        s.task.rules.publish_mode = "album".into();
        s.task.rules.upload_mode = mode.into();
        s.task.rules.preview_enabled = true;
        let day = daily::today();
        assert_eq!(stage(&mut s, day, items((1..=5).rev()), 5), [0, 1]);
        assert_eq!(s.task.daily.unwrap().used, 2);
        assert_eq!(stage(&mut s, day, vec![], 5), [0, 1]);
        assert_eq!(s.task.daily.unwrap().used, 2);
        assert_eq!(s.records[2].status, "queued");
        assert!(s.records[2].local_path.is_none());
        assert!(delivery::verify_batch_files(&s.snapshot(), 5).is_err());
        let records = s.record_version.edit(&mut s.records);
        records[0].published_message_ids.push(700);
        daily::before_send(&mut s, day.succ_opt().unwrap()).unwrap();
        assert_eq!(s.task.daily.unwrap().used, 1);
        daily::before_send(&mut s, day.succ_opt().unwrap()).unwrap();
        assert_eq!(s.task.daily.unwrap().used, 1);
        assert_eq!(s.task.daily.unwrap().queued, 3);
    }
    let mut local = source(1, false);
    local.task.rules.publish_mode = "none".into();
    assert_eq!(
        stage(&mut local, daily::today(), items(1..=3), 3),
        [0, 1, 2]
    );
    assert!(local.task.daily.is_none());
}

#[test]
fn history_only_sleeps_without_a_slot_and_drains_without_a_new_scan() {
    let mut s = source(2, false);
    let day = daily::today();
    stage(&mut s, day, items((1..=5).rev()), 5);
    assert_eq!(send(&mut s), [5, 4]);
    s = restart(&s);
    assert_eq!(s.task.status, "pending");
    assert!(!state::can_start(&s));
    let paused = state::pause_transition(&s, true).unwrap();
    state::apply_control(&mut s, paused);
    s = restart(&s);
    s.task.daily.as_mut().unwrap().day = day.pred_opt().unwrap();
    assert!(!state::can_start(&s));
    let resume = state::pause_transition(&s, false).unwrap();
    state::apply_control(&mut s, resume);
    let cycle = state::admit(&mut s).unwrap();
    assert_eq!(cycle.pending_scan_through, Some(5));
    assert!(cycle.after_message_id.is_none());
    stage(&mut s, day, vec![], 5);
    assert_eq!(send(&mut s), [3, 2]);
    assert!(!state::can_start(&s));
    stage(&mut s, day.succ_opt().unwrap(), vec![], 5);
    assert_eq!(send(&mut s), [1]);
    assert_eq!(s.task.status, "completed");
    assert_eq!(s.last_scanned_message_id, Some(5));
    assert_eq!(daily::cursor(&s.task), None);
    assert!(!state::can_start(&s));
}

#[test]
fn albums_wait_for_room_and_a_template_edit_uses_only_the_extra_allowance() {
    let mut s = source(2, true);
    let day = daily::today();
    let mut data = items(1..=5);
    for r in &mut data[1..4] {
        r.grouped_id = Some(111);
    }
    stage(&mut s, day, data, 5);
    assert_eq!(send(&mut s), [1]);
    assert_eq!(s.task.daily.unwrap().next_group, 3);
    assert!(!daily::ready(&s.task, day));
    assert!(daily::ready(&s.task, day.succ_opt().unwrap()));
    let mut snap = s.snapshot();
    let mut rule = s.task.rules.clone();
    rule.daily_forward_limit = Some(4);
    let template = TgDownloadTemplate {
        id: s.task.template_id.unwrap(),
        revision: "v2".into(),
        name: "new".into(),
        remark: None,
        media_types: vec![],
        caption_keywords: vec![],
        unavailable_reason: None,
        order: "desc".into(),
        initial_limit: 50,
        rules: rule,
        created_at: String::new(),
        updated_at: String::new(),
    };
    assert!(!template_sync::apply(&mut snap, &template).unwrap());
    s = recovery::restore_snapshot(snap);
    assert_eq!(s.task.daily.unwrap().used, 1);
    assert_eq!(state::admit(&mut s).unwrap().pending_scan_through, Some(5));
    stage(&mut s, day, vec![], 5);
    assert_eq!(send(&mut s), [2, 3, 4]);
    assert_eq!(s.task.daily.unwrap().queued, 1);
    assert_eq!(s.task.daily.unwrap().used, 4);
    assert_eq!(s.records[0].published_message_ids, [100001]);
}

#[test]
fn oversized_album_is_delivered_in_daily_slices_without_reopening_previous_days() {
    let mut s = source(2, false);
    let mut day = daily::today();
    let mut album = items(1..=6);
    for item in &mut album[..5] {
        item.grouped_id = Some(42);
    }
    for expected in [[1, 2], [3, 4], [5, 6]] {
        stage(&mut s, day, std::mem::take(&mut album), 6);
        assert_eq!(send(&mut s), expected);
        assert_eq!(s.task.daily.unwrap().used, 2);
        assert!(!daily::ready(&s.task, day));
        s = restart(&s);
        day = day.succ_opt().unwrap();
    }
    assert_eq!(s.task.status, "completed");
    assert_eq!(s.task.daily.unwrap().queued, 0);
}

#[test]
fn normal_album_waits_for_a_full_day_and_new_arrivals_cannot_jump_ahead() {
    let mut s = source(3, true);
    let day = daily::today();
    let mut data = items(1..=5);
    for r in &mut data[2..] {
        r.grouped_id = Some(42);
    }
    stage(&mut s, day, data, 5);
    assert_eq!(send(&mut s), [1, 2]);
    stage(&mut s, day, items(6..=6), 6);
    assert!(send(&mut s).is_empty());
    assert_eq!(s.task.daily.unwrap().queued, 4);
    stage(&mut s, day.succ_opt().unwrap(), vec![], 6);
    assert_eq!(send(&mut s), [3, 4, 5]);
    assert_eq!(s.task.daily.unwrap().queued, 1);
}

#[test]
fn legacy_rules_keep_their_wire_format_and_corrupt_queues_cannot_be_resumed() {
    let mut rules: TgTemplateRules = serde_json::from_str(r#"{"publish_mode":"forward"}"#).unwrap();
    assert_eq!(rules.daily_limit(), Some(50));
    assert!(serde_json::to_value(&rules)
        .unwrap()
        .get("daily_forward_limit")
        .is_none());
    for n in [0, 1, 50, 10000, 10001] {
        rules.daily_forward_limit = Some(n);
        assert_eq!(rules.validate_rules().is_ok(), (1..=10000).contains(&n));
    }
    let mut s = source(1, true);
    stage(&mut s, daily::today(), items(1..=3), 3);
    send(&mut s);
    s.task.daily.as_mut().unwrap().queued = 4;
    let saved = restart(&s);
    assert_eq!(saved.task.status, "error");
    assert!(state::pause_transition(&saved, false).is_err());
    assert!(!state::can_start(&saved));
}

#[tokio::test]
#[ignore = "uses isolated application SQLite storage and task registry"]
async fn sqlite_daily_queue_survives_restart_and_intake_after_the_cap() {
    let databases = &crate::config::APPCOFIG.databases;
    assert!(databases.len() == 1 && databases[0].uri == "sqlite::memory:");
    assert!(TgDownloadPersistence::load_all().await.unwrap().is_empty());
    let mut s = source(2, true);
    let id = -313001;
    s.task.task_id = id;
    registry::register(s).await.unwrap();
    CHECKPOINTS
        .freeze(id, items(1..=10000), Some(10000), false, None)
        .await
        .unwrap();
    let stored = TgDownloadPersistence::load_one(id).await.unwrap();
    assert!(CHECKPOINTS
        .before_send(id, &[stored.records[2].clone()], &[3])
        .await
        .is_err());
    assert_eq!(stored.records.len(), 10000);
    assert_eq!(stored.task.daily.unwrap().queued, 9998);
    assert_eq!(stored.records[2].status, "queued");
    assert!(stored
        .records
        .iter()
        .all(|r| r.published_message_ids.is_empty()));
    for n in 0..2 {
        let mut batch = vec![stored.records[n].clone()];
        let message = batch[0].message_id;
        assert!(CHECKPOINTS
            .before_send(id, &batch, &[message])
            .await
            .unwrap());
        batch[0].published_message_ids = vec![message + 100];
        CHECKPOINTS.confirm(id, &batch).await.unwrap();
    }
    CHECKPOINTS
        .finish(id, Ok(Some(10000)), false, delivery::verify_batch_files)
        .await
        .unwrap();
    registry::test_tasks().await.remove(&id);
    let mut reloaded =
        recovery::restore_snapshot(TgDownloadPersistence::load_one(id).await.unwrap());
    assert_eq!(reloaded.task.status, "monitoring");
    assert_eq!(
        state::admit(&mut reloaded).unwrap().after_message_id,
        Some(10000)
    );
    registry::register(reloaded).await.unwrap();
    assert!(CHECKPOINTS
        .freeze(id, items(10001..=10002), Some(10002), false, None)
        .await
        .unwrap()
        .is_none());
    let saved = registry::task_snapshot(id).await.unwrap();
    assert!(delivery::plan_batches(&saved.task, &saved.records).is_empty());
    CHECKPOINTS
        .finish(id, Ok(Some(10002)), false, delivery::verify_batch_files)
        .await
        .unwrap();
    registry::test_tasks().await.remove(&id);
    let mut after = recovery::restore_snapshot(TgDownloadPersistence::load_one(id).await.unwrap());
    assert_eq!(after.task.daily.unwrap().queued, 10000);
    assert_eq!(after.records[10001].message_id, 10002);
    assert_eq!(after.records[10001].status, "queued");
    assert_eq!(after.records[0].published_message_ids, [101]);
    assert_eq!(after.records[1].published_message_ids, [102]);
    after.task.daily.as_mut().unwrap().day = daily::today().pred_opt().unwrap();
    let ready = state::admit(&mut after).unwrap();
    assert_eq!(ready.pending_scan_through, Some(10002));
    registry::register(after).await.unwrap();
    CHECKPOINTS
        .freeze(id, vec![], ready.pending_scan_through, false, None)
        .await
        .unwrap();
    let next = TgDownloadPersistence::load_one(id).await.unwrap();
    assert_eq!(next.task.daily.unwrap().used, 2);
    assert_eq!(next.task.daily.unwrap().queued, 9998);
    let next_queue = delivery::publish_batches(&next.task, &next.records);
    assert_eq!(
        next_queue
            .iter()
            .flatten()
            .map(|r| r.message_id)
            .collect::<Vec<_>>(),
        [3, 4]
    );
    registry::test_tasks().await.remove(&id);
    TgDownloadPersistence::delete_state(id).await.unwrap();
}
