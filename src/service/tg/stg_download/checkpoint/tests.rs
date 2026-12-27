//! Faults at the real writer/Journal boundary. Never talk to a remote publisher.
use super::*;
use crate::service::tg::{
    media_files::{record_path, source_directory},
    media_pipeline::{needs_primary, Journal},
    stg_download::{
        delivery::{cleanup_batch, TaskJournal},
        records,
        recovery::restore_snapshot,
        runner,
        tests::running_state,
    },
    test_fixtures::{download_record, filter_task, media_item},
};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use tokio::time::{timeout, Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    Reject,
    LoseReply,
}

#[derive(Default)]
struct Disk {
    durable: Option<Vec<u8>>,
    attempts: Vec<Write>,
    fault: Option<(Write, Fault)>,
    reject_delete: bool,
    lose_delete_reply: bool,
    unreadable: bool,
}

#[derive(Default)]
struct Store {
    disk: Mutex<Disk>,
    delay_control: bool,
    entered: Notify,
    release: Notify,
}

impl Store {
    fn fail(&self, write: Write, fault: Fault) {
        self.disk.lock().unwrap().fault = Some((write, fault));
    }
    fn durable(&self) -> DownloadSnapshot {
        serde_json::from_slice(self.disk.lock().unwrap().durable.as_deref().unwrap()).unwrap()
    }
    fn attempts(&self) -> Vec<Write> {
        self.disk.lock().unwrap().attempts.clone()
    }
}

impl SnapshotStore for Store {
    async fn load(&self, id: i64) -> Result<DownloadSnapshot> {
        let disk = self.disk.lock().unwrap();
        if disk.unreadable {
            return Err(Error::Message("read failed".into()));
        }
        let bytes = disk
            .durable
            .as_deref()
            .ok_or_else(|| Error::not_found("no snapshot"))?;
        let saved: DownloadSnapshot = serde_json::from_slice(bytes).unwrap();
        assert_eq!(id, saved.task.task_id);
        Ok(saved)
    }
    async fn save(&self, reason: Write, snapshot: &DownloadSnapshot) -> Result<()> {
        if self.delay_control && reason == Write::Control {
            self.entered.notify_one();
            self.release.notified().await;
        }
        let mut disk = self.disk.lock().unwrap();
        disk.attempts.push(reason);
        let fault = disk
            .fault
            .take_if(|(write, _)| *write == reason)
            .map(|(_, fault)| fault);
        if fault != Some(Fault::Reject) {
            disk.durable = Some(serde_json::to_vec(snapshot).unwrap());
        }
        if fault.is_some() {
            return Err(Error::Message("injected checkpoint failure".into()));
        }
        Ok(())
    }

    async fn delete(&self, _: i64) -> Result<()> {
        let mut disk = self.disk.lock().unwrap();
        if disk.reject_delete {
            return Err(Error::Message("delete failed".into()));
        }
        disk.durable = None;
        if disk.lose_delete_reply {
            return Err(Error::Message("delete reply lost".into()));
        }
        Ok(())
    }
}

async fn insert(id: i64, mut state: DownloadTaskState) {
    state.task.task_id = id;
    registry::register(state).await.unwrap();
}

async fn remove(id: i64) {
    registry::test_tasks().await.remove(&id).unwrap();
}

#[tokio::test]
async fn failed_create_resume_pause_and_delete_do_not_expose_uncommitted_control() {
    let cp = Checkpoints(Store::default());
    let mut task = filter_task();
    task.task_id = -21001;
    let id = task.task_id;
    cp.0.fail(Write::Create, Fault::Reject);
    assert!(cp.create(&task).await.is_err());
    assert!(registry::task_snapshot(id).await.is_err());
    assert!(!runner::ready_ids().await.contains(&id));
    cp.create(&task).await.unwrap();
    let cancel = registry::read(id, |s| s.download_cancel.clone())
        .await
        .unwrap();
    cp.0.fail(Write::Control, Fault::Reject);
    assert!(cp.control(id, true).await.is_err());
    assert!(!cancel.is_cancelled());
    assert_eq!(cp.0.durable().task.status, "pending");
    cp.control(id, true).await.unwrap();
    assert!(cancel.is_cancelled());
    for status in ["paused", "error"] {
        registry::update(id, |s| {
            s.task.status = status.into();
            Ok(())
        })
        .await
        .unwrap();
        cp.0.fail(Write::Control, Fault::Reject);
        assert!(cp.control(id, false).await.is_err());
        assert!(!runner::ready_ids().await.contains(&id));
        assert!(registry::update(id, |s| Ok(state::admit(s)))
            .await
            .unwrap()
            .is_none());
        let current = registry::task_snapshot(id).await.unwrap();
        assert_eq!(current.task.status, status);
        assert!(current.pause_requested);
        assert_eq!(cp.0.durable().task.status, "paused");
    }
    cp.control(id, false).await.unwrap();
    assert!(runner::ready_ids().await.contains(&id));
    cp.0.disk.lock().unwrap().reject_delete = true;
    assert!(cp.delete(id).await.is_err());
    assert_eq!(
        registry::task_snapshot(id).await.unwrap().task.status,
        "pending"
    );
    cp.0.disk.lock().unwrap().reject_delete = false;
    cp.delete(id).await.unwrap();
    assert!(lock_task(id).await.is_err());
}

#[tokio::test]
async fn slow_pause_allows_reads_and_keeps_downloads_completed_during_save() {
    let cp = Arc::new(Checkpoints(Store {
        delay_control: true,
        ..Default::default()
    }));
    let id = -21002;
    let mut s = running_state();
    records::stage_downloads(&mut s, vec![media_item(16, "")], Some(25), false).unwrap();
    let (expected, cancel) = records::start_download(&mut s, 0).unwrap().unwrap();
    insert(id, s).await;
    let writer = cp.clone();
    let pause = tokio::spawn(async move { writer.control(id, true).await });
    timeout(Duration::from_secs(5), cp.0.entered.notified())
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        assert!(registry::is_running(id).await);
        assert!(!cancel.is_cancelled());
        registry::update(id, |s| {
            records::end_download(
                s,
                0,
                &expected,
                records::DownloadOutcome::Cached {
                    path: "already-downloaded".into(),
                    size: 42,
                },
            )
        })
        .await
        .unwrap();
        let mut other = filter_task();
        other.task_id = -21003;
        cp.create(&other).await.unwrap();
        cp.delete(other.task_id).await.unwrap();
    })
    .await
    .expect("database I/O held the global registry");
    let next_writer = cp.clone();
    let progress = tokio::spawn(async move { next_writer.progress(id).await });
    cp.0.release.notify_one();
    assert_eq!(pause.await.unwrap().unwrap().status, "pausing");
    progress.await.unwrap().unwrap();
    assert!(cancel.is_cancelled());
    let durable = cp.0.durable();
    assert_eq!(durable.task.status, "pausing");
    assert_eq!(durable.records[0].status, "skipped");
    assert_eq!(durable.task.deduplicated_count, 1);
    assert_eq!(durable.task.current_message_id, None);
    assert!(durable.pause_requested);
    assert_eq!(
        cp.0.attempts(),
        [Write::Create, Write::Control, Write::Progress]
    );
    remove(id).await;
}

#[tokio::test]
async fn rejected_freeze_or_progress_stops_work_without_advancing_the_window() {
    for (id, failure) in [(-21004, Write::Freeze), (-21005, Write::Progress)] {
        let cp = Checkpoints(Store::default());
        insert(id, running_state()).await;
        cp.0.fail(failure, Fault::Reject);
        let mut transfers = 0;
        let mut sends = 0;
        let result = async {
            let positions = cp
                .freeze(id, vec![media_item(16, "frozen")], Some(25), false, None)
                .await?
                .unwrap();
            transfers += positions.len();
            cp.progress(id).await?;
            sends += 1;
            Ok(Some(25))
        }
        .await;
        assert!(result.is_err());
        cp.finish(id, result, false, |_, _| {
            panic!("failed cycle must not verify files")
        })
        .await
        .unwrap();
        assert_eq!(transfers, usize::from(failure == Write::Progress));
        assert_eq!(sends, 0);
        let stopped = restore_snapshot(cp.0.durable());
        assert_eq!(stopped.task.status, "error");
        assert_eq!(stopped.last_scanned_message_id, Some(15));
        assert_eq!(stopped.pending_scan_through, Some(25));
        assert_eq!(stopped.records[0].message_id, 16);
        assert!(!state::can_start(&stopped));
        remove(id).await;
    }
}

#[tokio::test]
async fn send_intent_must_be_durable_for_each_transport() {
    for (i, (mode, preview, ids)) in [
        ("individual", false, vec![16]),
        ("album", false, vec![16, 17]),
        ("none", true, vec![16]),
        ("forward", false, vec![16, 17]),
    ]
    .into_iter()
    .enumerate()
    {
        let id = -21010 - i as i64;
        let mut state = running_state();
        state.task.rules.publish_mode = mode.into();
        state.task.rules.preview_enabled = preview;
        let batch = vec![
            download_record(16, Some(60), "video", vec![]),
            download_record(17, Some(60), "video", vec![]),
        ];
        state.records = Arc::new(batch.clone().into());
        state.record_positions.extend([(16, 0), (17, 1)]);
        state.pending_scan_through = Some(25);
        insert(id, state).await;
        let cp = Checkpoints(Store::default());
        let journal = TaskJournal {
            task_id: id,
            checkpoints: &cp,
        };
        cp.progress(id).await.unwrap();
        cp.0.fail(Write::BeforeSend, Fault::Reject);
        let mut sends = 0;
        let mut attempt = |admitted: Result<bool>| {
            if matches!(admitted, Ok(true)) {
                sends += 1;
            }
            admitted
        };
        assert!(attempt(journal.begin(&batch, &ids, 0).await).is_err());
        assert_eq!(
            registry::task_snapshot(id)
                .await
                .unwrap()
                .records
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            batch
        );
        assert_eq!(
            cp.0.durable().records.iter().cloned().collect::<Vec<_>>(),
            batch
        );
        assert!(attempt(journal.begin(&batch, &ids, 0).await).unwrap());
        assert_eq!(sends, 1);
        let durable = cp.0.durable();
        for record in durable.records.iter() {
            assert_eq!(record.publish_in_progress, ids.contains(&record.message_id));
        }
        // A simulated remote has accepted this request but no reply arrived.
        let stopped = restore_snapshot(durable);
        assert_eq!(stopped.task.status, "error");
        assert!(!state::can_start(&stopped));
        assert_eq!(stopped.last_scanned_message_id, Some(15));
        assert_eq!(stopped.pending_scan_through, Some(25));
        assert_eq!(
            cp.0.attempts(),
            [Write::Progress, Write::BeforeSend, Write::BeforeSend]
        );
        remove(id).await;
    }
}

#[tokio::test]
async fn interrupted_second_receipt_never_replays_the_first_or_releases_files_early() {
    for (id, fault) in [(-21021, Fault::Reject), (-21022, Fault::LoseReply)] {
        let mut state = running_state();
        state.task.task_id = id;
        state.task.account_id = id;
        state.task.rules.publish_mode = "individual".into();
        state.task.rules.cleanup_local_files = true;
        let task = state.task.clone();
        let cp = Checkpoints(Store::default());
        let dir = source_directory(id, task.peer_id, Some(id));
        assert!(!dir.exists());
        std::fs::create_dir_all(&dir).unwrap();
        let mut batch = vec![
            download_record(16, Some(50), "video", vec![]),
            download_record(17, Some(50), "video", vec![]),
        ];
        let paths = batch
            .iter_mut()
            .map(|r| {
                let path = record_path(&dir, r);
                r.local_path = Some(path.to_string_lossy().into_owned());
                std::fs::write(&path, b"saved").unwrap();
                path
            })
            .collect::<Vec<_>>();
        state.pending_scan_through = Some(25);
        state.records = Arc::new(batch.clone().into());
        state.record_positions.extend([(16, 0), (17, 1)]);
        insert(id, state).await;
        let journal = TaskJournal {
            task_id: id,
            checkpoints: &cp,
        };
        let mut sends = Vec::new();
        for (pos, message, receipt) in [(0, 16, 501), (1, 17, 502)] {
            assert!(journal.begin(&batch, &[message], 0).await.unwrap());
            assert!(cp.0.durable().records[pos].publish_in_progress);
            sends.push(message);
            batch[pos].published_message_ids.push(receipt);
            if pos == 1 {
                cp.0.fail(Write::Confirm, fault);
            }
            let confirmed = journal.confirm_delivery(&mut batch, &[message]).await;
            assert_eq!(confirmed.is_ok(), pos == 0);
        }
        let memory = registry::task_snapshot(id).await.unwrap();
        assert_eq!(memory.records[1].published_message_ids, [502]);
        assert!(paths.iter().all(|p| p.is_file()));
        let restored = restore_snapshot(cp.0.durable());
        assert_eq!(restored.task.status, "error");
        assert!(!state::can_start(&restored));
        assert_eq!(restored.last_scanned_message_id, Some(15));
        assert_eq!(restored.pending_scan_through, Some(25));
        assert_eq!(restored.records[0].published_message_ids, [501]);
        assert!(!needs_primary(&restored.records[0], &task.rules));
        assert_eq!(
            needs_primary(&restored.records[1], &task.rules),
            fault == Fault::Reject
        );
        assert_eq!(
            restored.records[1].publish_in_progress,
            fault == Fault::Reject
        );
        // After operator verification the original in-memory receipts can be
        // retried without sending again. Fail the pre-cleanup barrier once.
        cp.0.fail(Write::Confirm, Fault::Reject);
        assert!(cleanup_batch(&task, &mut batch, &journal).await.is_err());
        assert!(paths.iter().all(|p| p.is_file()));
        cleanup_batch(&task, &mut batch, &journal).await.unwrap();
        assert!(paths.iter().all(|p| !p.exists()));
        let durable = cp.0.durable();
        assert_eq!(durable.records[1].published_message_ids, [502]);
        assert!(durable.records.iter().all(|r| r.local_path.is_none()));
        assert_eq!(sends, [16, 17]);
        cp.finish(
            id,
            Ok(Some(25)),
            false,
            super::super::delivery::verify_batch_files,
        )
        .await
        .unwrap();
        let finished = cp.0.durable();
        assert_eq!(finished.last_scanned_message_id, Some(25));
        assert_eq!(finished.pending_scan_through, None);
        assert_eq!(
            cp.0.attempts(),
            [
                Write::BeforeSend,
                Write::Confirm,
                Write::BeforeSend,
                Write::Confirm,
                Write::Confirm,
                Write::Confirm,
                Write::Confirm,
                Write::Finish
            ]
        );
        remove(id).await;
        std::fs::remove_dir(dir).unwrap();
    }
}

#[tokio::test]
async fn cursor_requires_both_verification_and_a_successful_commit_reply() {
    for (id, fault) in [
        (-21031, None),
        (-21032, Some(Fault::Reject)),
        (-21033, Some(Fault::LoseReply)),
    ] {
        let cp = Checkpoints(Store::default());
        let mut s = running_state();
        s.pending_scan_through = Some(25);
        insert(id, s).await;
        cp.progress(id).await.unwrap();
        if let Some(f) = fault {
            cp.0.fail(Write::Finish, f);
        }
        let saved = cp
            .finish(id, Ok(Some(25)), false, move |snapshot, through| {
                assert_eq!(snapshot.last_scanned_message_id, Some(15));
                assert_eq!(through, 25);
                if fault.is_none() {
                    Err(Error::Message("unverified file".into()))
                } else {
                    Ok(())
                }
            })
            .await;
        assert_eq!(saved.is_err(), fault.is_some());
        let memory = registry::task_snapshot(id).await.unwrap();
        assert_eq!(memory.task.status, "error");
        assert_eq!(memory.last_scanned_message_id, Some(15));
        assert_eq!(memory.pending_scan_through, Some(25));
        assert!(!runner::ready_ids().await.contains(&id));
        let restart = restore_snapshot(cp.0.durable());
        let committed = fault == Some(Fault::LoseReply);
        assert_eq!(
            restart.last_scanned_message_id,
            Some(if committed { 25 } else { 15 })
        );
        assert_eq!(restart.pending_scan_through, (!committed).then_some(25));
        remove(id).await;
    }
}

#[tokio::test]
async fn only_a_confirmed_one_shot_completion_releases_the_record_index() {
    for (id, fault) in [
        (-21041, None),
        (-21042, Some(Fault::Reject)),
        (-21043, Some(Fault::LoseReply)),
    ] {
        let cp = Checkpoints(Store::default());
        let mut s = running_state();
        s.task.monitor = false;
        s.task.rules.publish_mode = "forward".into();
        s.records = Arc::new(vec![download_record(16, None, "video", vec![501])].into());
        s.record_positions.insert(16, 0);
        s.pending_scan_through = Some(25);
        insert(id, s).await;
        cp.progress(id).await.unwrap();
        if let Some(fault) = fault {
            cp.0.fail(Write::Finish, fault);
        }
        let result = cp.finish(id, Ok(Some(25)), false, |_, _| Ok(())).await;
        assert_eq!(result.is_ok(), fault.is_none());
        registry::read(id, |s| {
            assert!(!s.running);
            if fault.is_none() {
                assert_eq!(s.task.status, "completed");
                assert!(s.records.is_empty() && s.record_positions.is_empty());
                let summary = s.archived.unwrap();
                assert_eq!(summary.record_count, 1);
                assert_eq!(summary.receipts.confirmed, 1);
                assert!(s.writable_snapshot().is_err());
            } else {
                assert_eq!(s.task.status, "error");
                assert!(s.archived.is_none());
                assert_eq!(
                    s.records[s.record_positions[&16]].published_message_ids,
                    [501]
                );
                assert_eq!(s.last_scanned_message_id, Some(15));
            }
        })
        .await
        .unwrap();
        if fault.is_none() {
            assert!(cp.progress(id).await.is_err());
            assert!(cp.control(id, false).await.is_err());
            assert_eq!(cp.0.attempts(), [Write::Progress, Write::Finish]);
        }
        assert_eq!(cp.0.durable().records[0].published_message_ids, [501]);
        remove(id).await;
    }
}

fn stopped(id: i64, status: &str) -> DownloadSnapshot {
    let mut snapshot = running_state().snapshot();
    snapshot.task.task_id = id;
    snapshot.task.monitor = true;
    snapshot.task.rules.publish_mode = "individual".into();
    snapshot.task.target_count = 65;
    snapshot.task.downloaded_count = 65;
    snapshot.task.status = status.into();
    snapshot.task.error = (status == "error").then(|| "source unavailable".into());
    snapshot.pause_requested = status == "paused";
    snapshot.last_scanned_message_id = Some(65);
    snapshot.records = Arc::new(
        (1..=65)
            .map(|n| download_record(n, None, "video", vec![n + 500]))
            .collect(),
    );
    snapshot
}

#[test]
fn frozen_or_unconfirmed_stopped_history_is_never_retired() {
    for case in 0..10 {
        let mut snapshot = stopped(881, "paused");
        let record = &mut Arc::make_mut(&mut snapshot.records)[53];
        match case {
            0 => record.published_message_ids.clear(),
            1 => record.publish_in_progress = true,
            2 => snapshot.pending_scan_through = Some(68),
            3 => record.preview_frames_sent = 1,
            4 => snapshot.task.rules.preview_enabled = true,
            5 => record.published_message_ids = vec![501],
            6 => record.status = "failed".into(),
            7 => record.message_id = 40,
            8 => record.record_id = 20,
            _ => snapshot.last_scanned_message_id = Some(64),
        }
        let restored = restore_snapshot(snapshot);
        assert!(restored.archived.is_none(), "case {case}");
        assert_eq!(restored.records.len(), 65);
    }
}

#[tokio::test]
async fn paused_and_failed_monitors_validate_the_whole_history_before_manual_resume() {
    for (id, status) in [(-88001, "paused"), (-88002, "error")] {
        let cp = Checkpoints(Store::default());
        let original = stopped(id, status);
        cp.0.save(Write::Finish, &original).await.unwrap();
        let restored = restore_snapshot(original.clone());
        assert!(restored.archived.is_some() && restored.records.is_empty());
        let version = restored.record_version.token;
        insert(id, restored).await;
        assert!(cp.progress(id).await.is_err());
        if status == "paused" {
            assert_eq!(cp.control(id, true).await.unwrap().status, "paused");
        }
        for case in 0..6 {
            let mut changed = original.clone();
            match case {
                0 => changed.task.account_id += 1,
                1 => changed.last_scanned_message_id = Some(66),
                2 => Arc::make_mut(&mut changed.records).reverse_from(1),
                3 => Arc::make_mut(&mut changed.records)[55].published_message_ids = vec![9911],
                4 => changed.task.target_chat_id = Some("-10123".into()),
                _ => changed.task.created_at = "another time".into(),
            }
            cp.0.save(Write::Finish, &changed).await.unwrap();
            assert!(cp.control(id, false).await.is_err(), "{case}");
            assert_eq!(cp.0.durable().records, changed.records);
            registry::read(id, |s| {
                assert!(s.archived.is_some() && s.records.is_empty());
                assert_eq!(s.task.status, status);
                assert_eq!(s.task.error, original.task.error);
                assert_eq!(s.record_version.token, version);
                assert!(!state::can_start(s));
            })
            .await
            .unwrap();
        }
        cp.0.save(Write::Finish, &original).await.unwrap();
        cp.0.fail(Write::Control, Fault::Reject);
        assert!(cp.control(id, false).await.is_err());
        assert!(registry::read(id, |s| s.archived.is_some()).await.unwrap());
        assert_eq!(cp.control(id, false).await.unwrap().status, "pending");
        registry::read(id, |s| {
            assert!(s.archived.is_none() && state::can_start(s));
            assert_eq!(s.record_version.token, version);
            assert_eq!(s.records, original.records);
            assert_eq!(s.record_positions[&65], 64);
            assert_eq!(s.next_record_id, 66);
            assert_eq!(s.last_scanned_message_id, Some(65));
            assert!(s.records.iter().all(|r| !needs_primary(r, &s.task.rules)));
        })
        .await
        .unwrap();
        assert_eq!(cp.0.durable().records, original.records);
        cp.delete(id).await.unwrap();
    }
}

#[tokio::test]
async fn only_successfully_saved_idle_pauses_and_monitor_errors_release_history() {
    for (id, fail, pause) in [
        (-88003, false, true),
        (-88004, true, true),
        (-88005, false, false),
        (-88006, true, false),
    ] {
        let cp = Checkpoints(Store::default());
        let original = stopped(id, if pause { "monitoring" } else { "running" });
        let mut state = DownloadTaskState::from_snapshot(original.clone());
        state.running = !pause;
        insert(id, state).await;
        if fail {
            cp.0.fail(
                if pause { Write::Control } else { Write::Finish },
                Fault::Reject,
            );
        }
        let result = if pause {
            cp.control(id, true).await.map(drop)
        } else {
            cp.finish(
                id,
                Err(Error::Message("source unavailable".into())),
                false,
                |_, _| Ok(()),
            )
            .await
        };
        assert_eq!(result.is_err(), fail);
        registry::read(id, |s| {
            assert_eq!(s.archived.is_none(), fail);
            if fail {
                assert_eq!(s.records, original.records);
            } else {
                assert!(s.records.is_empty());
            }
        })
        .await
        .unwrap();
        remove(id).await;
    }
}

mod control;
mod template_sync;
