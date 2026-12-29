//! Replay commit acknowledgement loss through the real control boundary.
use super::*;

struct LoseCommitReply;

impl SnapshotStore for LoseCommitReply {
    async fn load(&self, id: i64) -> Result<DownloadSnapshot> {
        TgDownloadPersistence::load_one(id).await
    }

    async fn save(&self, _: Write, snapshot: &DownloadSnapshot) -> Result<()> {
        TgDownloadPersistence::save_state(snapshot).await?;
        Err(Error::Message("commit reply lost".into()))
    }

    async fn delete(&self, id: i64) -> Result<()> {
        TgDownloadPersistence::delete_state(id).await?;
        Err(Error::Message("delete reply lost".into()))
    }
}

#[tokio::test]
#[ignore = "requires a dedicated empty in-memory SQLite database"]
async fn sqlite_lost_control_replies_preserve_admission_and_deletion() {
    let databases = &crate::config::APPCOFIG.databases;
    assert_eq!(databases.len(), 1);
    assert_eq!(databases[0].uri, "sqlite::memory:");
    assert!(TgDownloadPersistence::load_all().await.unwrap().is_empty());
    let cp = Checkpoints(LoseCommitReply);
    let mut task = filter_task();
    task.monitor = false;
    task.task_id = 210901;
    let id = task.task_id;
    cp.create(&task).await.unwrap();
    for (operation, status, eligible) in [
        (None, "pending", true),
        (Some(true), "paused", false),
        (Some(false), "pending", true),
    ] {
        if let Some(pause) = operation {
            assert_eq!(cp.control(id, pause).await.unwrap().status, status);
        }
        assert_eq!(runner::ready_ids().await.contains(&id), eligible);
        let live = registry::task_snapshot(id).await.unwrap();
        let durable = cp.0.load(id).await.unwrap();
        assert_eq!(live.fingerprint().unwrap(), durable.fingerprint().unwrap());
        assert_eq!(live.task.status, status);
        let restored = restore_snapshot(durable);
        assert_eq!(state::can_start(&restored), eligible);
        remove(id).await;
        registry::register(restored).await.unwrap();
    }
    // Both queued operations have already captured the old writer identity.
    let owner = lock_task(id).await.unwrap();
    let mut delete = Box::pin(cp.delete(id));
    let mut delayed = Box::pin(cp.progress(id));
    assert!(futures::poll!(&mut delete).is_pending());
    assert!(futures::poll!(&mut delayed).is_pending());
    drop(owner);
    delete.await.unwrap();
    cp.reconcile_pending().await;
    assert!(!runner::ready_ids().await.contains(&id));
    assert!(cp
        .freeze(id, vec![media_item(16, "frozen")], Some(25), false, None)
        .await
        .is_err());
    assert!(TgDownloadPersistence::load_all().await.unwrap().is_empty());
    task.created_at = "2026-12-27T00:00:00Z".into();
    task.status = "paused".into();
    cp.create(&task).await.unwrap();
    assert!(delayed.await.is_err());
    assert!(cp.progress(id).await.is_err());
    assert!(cp.confirm(id, &[]).await.is_err());
    assert!(cp
        .finish(id, Ok(Some(25)), false, |_, _| Ok(()))
        .await
        .is_err());
    let replacement = cp.0.load(id).await.unwrap();
    assert_eq!(replacement.task.created_at, task.created_at);
    assert_eq!(replacement.task.status, "paused");
    assert!(replacement.records.is_empty());
    assert_eq!(replacement.pending_scan_through, None);
    cp.delete(id).await.unwrap();
    assert!(TgDownloadPersistence::load_all().await.unwrap().is_empty());
}

async fn blocked(cp: &Checkpoints<Store>, id: i64) {
    assert!(!runner::ready_ids().await.contains(&id));
    assert!(!registry::is_running(id).await);
    registry::update(id, |s| {
        assert_eq!(s.summary_status(), "error");
        assert!(s.task_view().error.unwrap().contains("待核对"));
        assert!(state::admit(s).is_none());
        assert!(s.writable_snapshot().is_err());
        Ok(())
    })
    .await
    .unwrap();
    let attempts = cp.0.attempts();
    assert!(cp.progress(id).await.is_err());
    assert!(cp
        .freeze(id, vec![media_item(16, "new")], Some(25), false, None)
        .await
        .unwrap()
        .is_none());
    assert!(!cp.before_send(id, &[], &[]).await.unwrap());
    assert!(!cp.sync_template(id).await.unwrap());
    assert_eq!(cp.0.attempts(), attempts);
}

#[tokio::test]
async fn unresolved_creation_reuses_the_first_id_or_releases_a_rejected_request() {
    for (id, fault) in [(-21101, Fault::LoseReply), (-21102, Fault::Reject)] {
        let cp = Checkpoints(Store::default());
        let mut task = filter_task();
        task.task_id = id;
        task.peer_id = id;
        task.download_threads = 7;
        cp.0.fail(Write::Create, fault);
        cp.0.disk.lock().unwrap().unreadable = true;
        let error = cp.create(&task).await.unwrap_err().to_string();
        assert!(error.contains(&id.to_string()));
        blocked(&cp, id).await;
        let mut retry = task.clone();
        retry.task_id = id - 100;
        retry.created_at = "later".into();
        assert!(cp.retry_create(&retry).await.is_err());
        let mut other = retry.clone();
        other.limit += 1;
        assert!(cp.retry_create(&other).await.unwrap().is_none());
        let mut other_threads = retry.clone();
        other_threads.download_threads = 8;
        assert!(cp.retry_create(&other_threads).await.unwrap().is_none());
        cp.0.disk.lock().unwrap().unreadable = false;
        let recovered = cp.retry_create(&retry).await.unwrap();
        assert_eq!(cp.0.attempts(), [Write::Create]);
        if fault == Fault::LoseReply {
            let recovered = recovered.unwrap();
            assert_eq!(recovered.task_id, id);
            assert_eq!(recovered.download_threads, 7);
            assert_eq!(cp.0.durable().task.download_threads, 7);
            assert!(runner::ready_ids().await.contains(&id));
            assert!(cp.create(&task).await.is_err());
            assert_eq!(cp.0.attempts(), [Write::Create]);
            remove(id).await;
        } else {
            assert!(recovered.is_none());
            assert!(lock_task(id).await.is_err());
        }
    }
}

#[tokio::test]
async fn inconsistent_create_readback_cannot_enable_a_second_creation() {
    let id = -21124;
    let cp = Checkpoints(Store::default());
    let mut task = filter_task();
    task.task_id = id;
    let expected = DownloadTaskState::new(task.clone()).snapshot();
    let mut other = expected.clone();
    other.task.limit += 1;
    cp.0.save(Write::Create, &other).await.unwrap();
    cp.0.fail(Write::Create, Fault::Reject);
    assert!(cp.create(&task).await.is_err());
    blocked(&cp, id).await;
    assert!(cp.retry_create(&task).await.is_err());
    assert_eq!(cp.0.attempts(), [Write::Create, Write::Create]);
    cp.0.save(Write::Create, &expected).await.unwrap();
    assert_eq!(cp.retry_create(&task).await.unwrap().unwrap().task_id, id);
    assert!(runner::ready_ids().await.contains(&id));
    remove(id).await;
}

#[tokio::test]
async fn blocked_pause_resume_and_delete_recheck_disk_before_allowing_new_work() {
    for (index, (pause, fault)) in [
        (Some(true), Fault::LoseReply),
        (Some(true), Fault::Reject),
        (Some(false), Fault::LoseReply),
        (Some(false), Fault::Reject),
        (None, Fault::LoseReply),
        (None, Fault::Reject),
    ]
    .into_iter()
    .enumerate()
    {
        let id = -21110 - index as i64;
        let cp = Checkpoints(Store::default());
        let mut snapshot = stopped(id, "monitoring");
        snapshot.pending_scan_through = Some(69);
        if pause == Some(false) {
            snapshot.pause_requested = true;
            snapshot.task.status = "paused".into();
        }
        cp.0.save(Write::Create, &snapshot).await.unwrap();
        insert(id, DownloadTaskState::from_snapshot(snapshot.clone())).await;
        cp.0.disk.lock().unwrap().unreadable = true;
        if let Some(pause) = pause {
            cp.0.fail(Write::Control, fault);
            assert!(cp.control(id, pause).await.is_err());
        } else {
            cp.0.disk.lock().unwrap().lose_delete_reply = fault == Fault::LoseReply;
            cp.0.disk.lock().unwrap().reject_delete = fault == Fault::Reject;
            assert!(cp.delete(id).await.is_err());
        }
        blocked(&cp, id).await;
        assert!(cp.control(id, false).await.is_err());
        assert!(cp.delete(id).await.is_err());
        cp.0.disk.lock().unwrap().unreadable = false;
        let result = cp.reconcile(lock_task(id).await.unwrap()).await.unwrap();
        if pause.is_none() && fault == Fault::LoseReply {
            assert!(result.is_none());
            assert!(lock_task(id).await.is_err());
            assert!(cp.0.disk.lock().unwrap().durable.is_none());
            continue;
        }
        drop(result.unwrap());
        let live = registry::task_snapshot(id).await.unwrap();
        assert_eq!(
            live.fingerprint().unwrap(),
            cp.0.durable().fingerprint().unwrap()
        );
        assert_eq!(live.records, snapshot.records);
        assert_eq!(live.last_scanned_message_id, Some(65));
        assert_eq!(live.pending_scan_through, Some(69));
        assert_eq!(
            runner::ready_ids().await.contains(&id),
            !live.pause_requested
        );
        remove(id).await;
    }
}

#[tokio::test]
async fn delayed_pause_archives_only_after_confirming_the_full_idle_history() {
    let id = -21123;
    let cp = Checkpoints(Store::default());
    let initial = stopped(id, "monitoring");
    cp.0.save(Write::Create, &initial).await.unwrap();
    insert(id, DownloadTaskState::from_snapshot(initial.clone())).await;
    cp.0.fail(Write::Control, Fault::LoseReply);
    cp.0.disk.lock().unwrap().unreadable = true;
    assert!(cp.control(id, true).await.is_err());
    blocked(&cp, id).await;
    registry::read(id, |s| {
        assert!(s.archived.is_none());
        assert_eq!(s.records, initial.records);
    })
    .await
    .unwrap();
    cp.0.disk.lock().unwrap().unreadable = false;
    let writes = cp.0.attempts();
    assert_eq!(cp.control(id, true).await.unwrap().status, "paused");
    assert_eq!(cp.0.attempts(), writes);
    registry::read(id, |s| {
        assert_eq!(s.archived.unwrap().record_count, 65);
        assert!(s.records.is_empty() && s.pending_control.is_none());
    })
    .await
    .unwrap();
    assert_eq!(cp.control(id, false).await.unwrap().status, "pending");
    assert_eq!(
        registry::task_snapshot(id).await.unwrap().records,
        initial.records
    );
    remove(id).await;
}

#[tokio::test]
async fn resume_of_an_archived_monitor_requires_every_receipt_before_admission() {
    let id = -21120;
    let cp = Checkpoints(Store {
        delay_control: true,
        ..Default::default()
    });
    let original = stopped(id, "paused");
    cp.0.save(Write::Finish, &original).await.unwrap();
    insert(id, restore_snapshot(original.clone())).await;
    cp.0.fail(Write::Control, Fault::LoseReply);
    let mut resume = Box::pin(cp.control(id, false));
    tokio::select! {
        _ = cp.0.entered.notified() => (),
        result = &mut resume => panic!("resume completed before the simulated outage: {result:?}"),
    }
    cp.0.disk.lock().unwrap().unreadable = true;
    cp.0.release.notify_one();
    assert!(resume.await.is_err());
    blocked(&cp, id).await;
    let committed = cp.0.durable();
    let mut wrong = committed.clone();
    Arc::make_mut(&mut wrong.records)[52].published_message_ids = vec![9999];
    cp.0.disk.lock().unwrap().unreadable = false;
    cp.0.save(Write::Finish, &wrong).await.unwrap();
    assert!(cp.control(id, false).await.is_err());
    assert!(
        registry::read(id, |s| s.archived.is_some() && s.records.is_empty())
            .await
            .unwrap()
    );
    cp.0.save(Write::Finish, &committed).await.unwrap();
    let writes = cp.0.attempts();
    assert_eq!(cp.control(id, false).await.unwrap().status, "pending");
    assert_eq!(
        cp.0.attempts(),
        writes,
        "a confirmed retry must not write again"
    );
    registry::read(id, |s| {
        assert!(state::can_start(s) && s.archived.is_none());
        assert_eq!(s.records, original.records);
        assert_eq!(s.record_positions[&65], 64);
    })
    .await
    .unwrap();
    remove(id).await;
}

#[tokio::test]
async fn uncertain_running_pause_keeps_late_receipts_without_reopening_the_batch() {
    let id = -21121;
    let cp = Checkpoints(Store::default());
    let mut running = running_state();
    running.task.rules.publish_mode = "individual".into();
    running.pending_scan_through = Some(25);
    let mut rows = vec![
        download_record(16, Some(8), "video", vec![501]),
        download_record(17, Some(8), "video", vec![]),
    ];
    running.records = Arc::new(rows.clone().into());
    running.record_positions.extend([(16, 0), (17, 1)]);
    let cancel = running.download_cancel.clone();
    insert(id, running).await;
    assert!(cp.before_send(id, &rows, &[17]).await.unwrap());
    cp.0.fail(Write::Control, Fault::LoseReply);
    cp.0.disk.lock().unwrap().unreadable = true;
    assert!(cp.control(id, true).await.is_err());
    assert!(!cancel.is_cancelled());
    blocked(&cp, id).await;
    rows[1].published_message_ids = vec![502];
    assert!(cp.confirm(id, &rows).await.is_err());
    assert!(cp
        .finish(id, Ok(Some(25)), false, |_, _| panic!(
            "unexpected cursor commit"
        ))
        .await
        .is_err());
    assert_eq!(cp.0.attempts(), [Write::BeforeSend, Write::Control]);
    let restored = restore_snapshot(cp.0.durable());
    assert!(!state::can_start(&restored));
    assert!(restored.records[1].publish_in_progress);
    cp.0.disk.lock().unwrap().unreadable = false;
    drop(cp.reconcile(lock_task(id).await.unwrap()).await.unwrap());
    assert!(cancel.is_cancelled());
    let live = registry::task_snapshot(id).await.unwrap();
    assert_eq!(live.task.status, "error");
    let reason = live.task.error.unwrap();
    assert!(reason.contains("核对") && !reason.contains("待核对"));
    assert_eq!(live.records[0].published_message_ids, [501]);
    assert_eq!(live.records[1].published_message_ids, [502]);
    assert_eq!(live.last_scanned_message_id, Some(15));
    assert_eq!(live.pending_scan_through, Some(25));
    assert!(!runner::ready_ids().await.contains(&id));
    cp.control(id, false).await.unwrap();
    assert_eq!(cp.0.durable().records[1].published_message_ids, [502]);
    remove(id).await;
}

#[tokio::test]
async fn failed_delete_cannot_clear_the_guard_for_another_instance() {
    let cp = Checkpoints(Store::default());
    let mut task = filter_task();
    task.task_id = -21122;
    let id = task.task_id;
    cp.create(&task).await.unwrap();
    cp.0.disk.lock().unwrap().reject_delete = true;
    let mut replacement = cp.0.durable();
    replacement.task.created_at = "different".into();
    cp.0.save(Write::Create, &replacement).await.unwrap();
    assert!(cp.delete(id).await.is_err());
    blocked(&cp, id).await;
    cp.0.disk.lock().unwrap().reject_delete = false;
    assert!(cp.delete(id).await.is_err());
    assert_eq!(cp.0.durable().task.created_at, "different");
    remove(id).await;
}
