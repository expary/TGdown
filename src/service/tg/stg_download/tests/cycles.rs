use super::super::state::should_schedule_task;
use super::super::{records, recovery, registry, runner, source, state};
use super::running_state;
use crate::common::error::Error;
use crate::model::tg::args::atg_download::TgMediaIdentity;
use crate::service::tg::download_scheduler::DownloadScheduler;
use crate::service::tg::media_files::{media_directory, source_directory};
use crate::service::tg::test_fixtures::{download_record, media_item};
use std::sync::Arc;

#[test]
fn failed_monitor_tasks_are_not_retried_without_confirmation() {
    assert!(should_schedule_task("pending", true));
    assert!(should_schedule_task("monitoring", true));
    assert!(!should_schedule_task("error", true));
    assert!(!should_schedule_task("paused", true));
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
        registry::test_tasks().await.insert(id, state);
    }
    let first = scheduler
        .schedule(paused_id, runner::run_task_once)
        .unwrap();
    let second = scheduler
        .schedule(deleted_id, runner::run_task_once)
        .unwrap();
    {
        let mut tasks = registry::test_tasks().await;
        let state = tasks.get_mut(&paused_id).unwrap();
        state.pause_requested = true;
        state.task.status = "paused".into();
        tasks.remove(&deleted_id);
    }
    release.send(()).unwrap();
    holder.await.unwrap();
    first.await.unwrap();
    second.await.unwrap();
    let mut tasks = registry::test_tasks().await;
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
            std::hint::black_box(state.records.iter().cloned().collect::<Vec<_>>());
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
    state::apply_completion(&mut state, finished, &Err(Error::Message("offline".into())));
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
    state::apply_completion(&mut restored, completed, &Ok(()));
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
    super::super::restore_tasks().await.unwrap();
    assert_eq!(
        registry::task_snapshot(id).await.unwrap().task.status,
        "paused"
    );
    super::super::checkpoint::CHECKPOINTS
        .control(id, false)
        .await
        .unwrap();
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
    registry::test_tasks().await.remove(&id);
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
    registry::test_tasks().await.insert(id, restored);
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
        super::super::checkpoint::CHECKPOINTS
            .control(id, false)
            .await
            .unwrap();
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
    super::super::commands::delete(id).await.unwrap();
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
        &Err(Error::Message("storage offline".into())),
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
        assert!(source::check_monitor_destinations(&state.task).is_err());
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
        source::check_monitor_destinations(&state.task).unwrap();
        state.task.monitor = true;
        state.task.target_chat_id = Some((state.task.peer_id - 1).to_string());
        state.task.rules.preview_target_chat_id = state.task.target_chat_id.clone();
        records::stage_downloads(&mut state, vec![media_item(16, "new")], Some(16), false).unwrap();
        assert_eq!(state.records[0].message_id, 16);
    }
}

#[cfg(all(feature = "sqlite", unix))]
#[tokio::test]
#[ignore = "run alone with lowmem, sqlite::memory: and FFmpeg"]
async fn sqlite_pause_interrupts_stalled_ffmpeg_and_releases_only_slot() {
    use super::super::checkpoint::CHECKPOINTS;
    use crate::model::tg::download_persistence::TgDownloadPersistence as Storage;
    use std::{env, fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command};
    use tokio::time::{timeout, Duration};
    // Give only the child test process a private PATH, without changing the
    // parent test runner's environment or injecting hooks into the worker.
    const FIXTURE: &str = "TGDOWN_PAUSE_TEST_DIR";
    let Some(base) = env::var_os(FIXTURE) else {
        // Run both FFmpeg phases in independent processes. The decode check
        // writes to a null muxer, and only the remux produces a partial file.
        for stage in ["validation", "remux"] {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path();
            let wrapper = dir.join("ffmpeg");
            assert!(Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-nostdin",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=red:s=96x64:d=1:r=10",
                    "-c:v",
                    "libx264",
                    "-threads",
                    "1"
                ])
                .arg(dir.join("source.mp4"))
                .status()
                .unwrap()
                .success());
            fs::write(
                &wrapper,
                r#"#!/bin/sh
set -eu
stage=validation
for arg do
  case "$arg" in
    */.tgdown-copy-*.part.*) stage=remux; output=$arg ;;
  esac
done
echo "$stage" >> "$TGDOWN_PAUSE_TEST_DIR/events"
if [ "$stage" = "$TGDOWN_PAUSE_STAGE" ] && [ ! -f "$TGDOWN_PAUSE_TEST_DIR/resume" ]; then
  if [ "$stage" = remux ]; then printf partial > "$output"; fi
  echo $$ > "$TGDOWN_PAUSE_TEST_DIR/pid"
  exec sleep 60
fi
PATH="$TGDOWN_PAUSE_ORIGINAL_PATH" exec ffmpeg "$@"
"#,
            )
            .unwrap();
            fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
            let path = env::var_os("PATH").unwrap();
            let paths = std::iter::once(dir.to_owned()).chain(env::split_paths(&path));
            let output = Command::new(env::current_exe().unwrap())
                .args([
                    "sqlite_pause_interrupts_stalled_ffmpeg_and_releases_only_slot",
                    "--ignored",
                    "--test-threads=1",
                ])
                .env(FIXTURE, dir)
                .env("TGDOWN_PAUSE_STAGE", stage)
                .env("PATH", env::join_paths(paths).unwrap())
                .env("TGDOWN_PAUSE_ORIGINAL_PATH", path)
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return;
    };
    let stage = env::var("TGDOWN_PAUSE_STAGE").unwrap();
    let dir = PathBuf::from(base);
    let id = -7400000 - i64::from(std::process::id());
    let databases = &crate::config::APPCOFIG.databases;
    assert!(databases.len() == 1 && databases[0].uri == "sqlite::memory:");
    assert!(Storage::load_all().await.unwrap().is_empty());
    let mut state = running_state();
    state.task.task_id = id;
    state.task.account_id = id;
    state.task.rules.video_mode = "remux".into();
    state.task.rules.group_mode = "album".into();
    let items = (21..24)
        .map(|n| {
            let mut item = media_item(n, "test");
            item.grouped_id = Some(74);
            item
        })
        .collect();
    records::stage_downloads(&mut state, items, Some(25), false).unwrap();
    let original = fs::read(dir.join("source.mp4")).unwrap();
    for row in Arc::make_mut(&mut state.records).iter_mut() {
        let file = dir.join(&row.file_name);
        fs::write(&file, &original).unwrap();
        row.local_path = Some(file.display().to_string());
        row.size = Some(original.len() as u64);
        row.status = "downloaded".into();
    }
    state.task.downloaded_count = 3;
    state.task.status = "pending".into();
    state.running = false;
    Storage::save_state(&state.snapshot()).await.unwrap();
    registry::test_tasks().await.insert(id, state);
    let scheduler = DownloadScheduler::new(std::num::NonZeroU16::new(1));
    let first = scheduler.schedule(id, runner::run_task_once).unwrap();
    timeout(Duration::from_secs(8), async {
        while !dir.join("pid").is_file() {
            assert!(
                !first.is_finished(),
                "{:?}",
                registry::task_snapshot(id).await.unwrap().task.error
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let queued = scheduler.schedule(id - 1, |_, _| async {}).unwrap();
    assert!(!queued.is_finished());
    assert_eq!(
        CHECKPOINTS.control(id, true).await.unwrap().status,
        "pausing"
    );
    timeout(Duration::from_secs(5), queued)
        .await
        .unwrap()
        .unwrap();
    first.await.unwrap();
    let before_pause = fs::read_to_string(dir.join("events")).unwrap();
    assert_eq!(
        before_pause,
        if stage == "validation" {
            "validation\n"
        } else {
            "validation\nremux\n"
        }
    );
    let paused = Storage::load_all().await.unwrap().pop().unwrap();
    assert_eq!(paused.task.status, "paused", "{:?}", paused.task.error);
    assert_eq!(
        (paused.last_scanned_message_id, paused.pending_scan_through),
        (Some(15), Some(25))
    );
    for row in paused.records.iter() {
        assert!(row.processed_path.is_none() && row.error.is_none());
        assert_eq!(
            fs::read(row.local_path.as_ref().unwrap()).unwrap(),
            original
        );
    }
    let interrupted = dir.join("processed").join(id.to_string()).join("21");
    assert_eq!(fs::read_dir(interrupted).unwrap().count(), 0);
    // Rebuild the task from the durable snapshot and finish all three items.
    registry::test_tasks()
        .await
        .insert(id, recovery::restore_snapshot(paused));
    fs::write(dir.join("resume"), b"ok").unwrap();
    CHECKPOINTS.control(id, false).await.unwrap();
    scheduler
        .schedule(id, runner::run_task_once)
        .unwrap()
        .await
        .unwrap();
    let done = Storage::load_all().await.unwrap().pop().unwrap();
    assert_eq!(done.task.status, "monitoring", "{:?}", done.task.error);
    assert_eq!(
        (done.last_scanned_message_id, done.pending_scan_through),
        (Some(25), None)
    );
    assert_eq!(
        fs::read_to_string(dir.join("events")).unwrap(),
        before_pause + &"validation\nremux\n".repeat(3)
    );
    for row in done.records.iter() {
        assert!(std::path::Path::new(row.processed_path.as_ref().unwrap()).is_file());
        assert_eq!(
            fs::read(row.local_path.as_ref().unwrap()).unwrap(),
            original
        );
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
#[ignore = "isolated lowmem-multi config and sqlite::memory:"]
async fn sqlite_turn_rotation_preserves_pause_restart_and_exact_progress() {
    use super::super::checkpoint::CHECKPOINTS;
    use crate::model::tg::download_persistence::TgDownloadPersistence as Storage;
    use crate::service::tg::media_files::record_path;
    use tokio::sync::oneshot;
    use tokio::time::{timeout, Duration};
    let cfg = &crate::config::APPCOFIG;
    assert!(cfg.databases.len() == 1 && cfg.databases[0].uri == "sqlite::memory:");
    assert_eq!(cfg.workers.tg_files_per_turn.unwrap().get(), 4);
    assert!(Storage::load_all().await.unwrap().is_empty());
    let id = -42_000_000 - i64::from(std::process::id());
    let mut state = running_state();
    state.task.account_id = id;
    state.task.task_id = id;
    let base = source_directory(id, state.task.peer_id, None);
    assert!(!base.exists());
    let items = (21..=31)
        .map(|n| {
            let mut item = media_item(n, "a");
            item.size = Some(4);
            item
        })
        .collect();
    records::stage_downloads(&mut state, items, Some(31), false).unwrap();
    for row in state.records.iter() {
        let path = record_path(&base, row);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, row.message_id.to_le_bytes()).unwrap();
    }
    state.task.status = "pending".into();
    state.running = false;
    Storage::save_state(&state.snapshot()).await.unwrap();
    registry::register(state).await.unwrap();
    let q = DownloadScheduler::new(std::num::NonZeroU16::new(1));
    let (ready, started) = oneshot::channel();
    let (start, go) = oneshot::channel();
    let first = q
        .schedule(id, move |id, slot| async move {
            ready.send(()).unwrap();
            go.await.unwrap();
            runner::run_task_once(id, slot).await;
        })
        .unwrap();
    started.await.unwrap();
    let (release, hold) = oneshot::channel();
    let (taken, occupied) = oneshot::channel();
    let other = q
        .schedule(id - 1, move |_, _| async move {
            taken.send(()).unwrap();
            hold.await.unwrap();
        })
        .unwrap();
    tokio::task::yield_now().await;
    start.send(()).unwrap();
    timeout(Duration::from_secs(5), occupied)
        .await
        .unwrap()
        .unwrap();
    first.await.unwrap();
    let partial = Storage::load_one(id).await.unwrap();
    assert_eq!(partial.task.deduplicated_count, 4);
    assert_eq!(partial.last_scanned_message_id, Some(15));
    assert_eq!(partial.pending_scan_through, Some(31));
    assert_eq!(
        registry::task_snapshot(id).await.unwrap().task.status,
        "pending"
    );
    assert!(q.schedule(id, runner::run_task_once).is_none());
    assert_eq!(
        CHECKPOINTS.control(id, true).await.unwrap().status,
        "paused"
    );
    release.send(()).unwrap();
    other.await.unwrap();
    // A later waiter runs after the requeued (now paused) task has drained.
    q.schedule(id - 2, |_, _| async {}).unwrap().await.unwrap();
    let paused = Storage::load_one(id).await.unwrap();
    assert!(paused.pause_requested && paused.task.deduplicated_count == 4);
    assert_eq!(paused.task.status, "paused");
    registry::test_tasks()
        .await
        .insert(id, recovery::restore_snapshot(paused));
    CHECKPOINTS.control(id, false).await.unwrap();
    q.schedule(id, runner::run_task_once)
        .unwrap()
        .await
        .unwrap();
    let done = Storage::load_one(id).await.unwrap();
    assert_eq!(done.task.status, "monitoring", "{:?}", done.task.error);
    assert_eq!(
        (done.last_scanned_message_id, done.pending_scan_through),
        (Some(31), None)
    );
    assert_eq!(done.task.deduplicated_count, 11);
    assert_eq!(done.records.len(), 11);
    for row in done.records.iter() {
        assert!(row.deduplicated && row.published_message_ids.is_empty());
        assert_eq!(
            std::fs::read(row.local_path.as_ref().unwrap()).unwrap(),
            row.message_id.to_le_bytes()
        );
    }
    registry::test_tasks().await.remove(&id);
    std::fs::remove_dir_all(base).unwrap();
}
