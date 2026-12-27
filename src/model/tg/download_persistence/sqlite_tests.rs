use super::tests::monitor_snapshot;
use super::TgDownloadPersistence as Storage;
use super::*;

#[tokio::test]
async fn sqlite_large_snapshot_recovers_cursor_and_receipts_amid_bad_rows() {
    let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
    Storage::ensure_schema_on(&db).await.unwrap();
    let caption = "中文🌍".repeat(450_000);
    let snapshot = serde_json::json!({
        "task": {
            "task_id":"1", "account_id":"2", "peer_id":"-1000000000001", "chat_type":"channel",
            "limit":50,"order":"desc","monitor":true,"template_id":null,"bot_id":null,
            "rules":{"preview_enabled":true},"media_types":[],"caption_keywords":[caption],
            "target_count":1,"downloaded_count":1,"deduplicated_count":0,"status":"paused","created_at":"now"
        },
        "records":[{
            "record_id":1,"message_id":12,"file_name":"file.mp4","original_file_name":"file.mp4",
            "published_message_ids":[110],"preview_root_message_id":220,"preview_frames_sent":10,
            "media_type":"video","caption":"样例","grouped_id":null,"date":"now","status":"downloaded",
            "deduplicated":false,"created_at":"now"
        }],
        "last_scanned_message_id":0, "pause_requested":true
    });
    let large = serde_json::to_string(&snapshot).unwrap();
    assert!(large.len() > 4 * 1024 * 1024);
    Storage::save_json(&db, 1, large.clone()).await.unwrap();
    Storage::save_json(&db, 2, "broken".into()).await.unwrap();
    Storage::save_json(&db, 3, large).await.unwrap();
    let mut recovered = Storage::load_on(&db).await.unwrap();
    assert_eq!(recovered.len(), 1);
    let mut restored = recovered.pop().unwrap();
    assert!(restored.pause_requested);
    assert_eq!(restored.task.caption_keywords[0], caption);
    assert_eq!(restored.last_scanned_message_id, Some(0));
    assert_eq!(restored.records[0].published_message_ids, [110]);
    assert_eq!(restored.records[0].preview_root_message_id, Some(220));
    assert_eq!(restored.records[0].preview_frames_sent, 10);
    assert!(!restored.records[0].preview_published);
    restored.task.caption_keywords.clear();
    std::sync::Arc::make_mut(&mut restored.records)[0].preview_published = true;
    Storage::save_json(&db, 1, serde_json::to_string(&restored).unwrap())
        .await
        .unwrap();
    assert!(Storage::load_on(&db).await.unwrap()[0].records[0].preview_published);
}

async fn observe_writes(db: &DatabaseConnection) {
    db.execute_unprepared("CREATE TABLE observed_writes (kind TEXT, bytes INT)")
        .await
        .unwrap();
    for (table, bytes) in [
        ("state", "length(CAST(NEW.snapshot_json AS BLOB))"),
        ("part", "length(NEW.payload) + length(NEW.digest)"),
    ] {
        for op in ["INSERT", "UPDATE"] {
            db.execute_unprepared(&format!(
                "CREATE TRIGGER observed_{table}_{op} AFTER {op} ON tg_download_task_{table}
                 BEGIN INSERT INTO observed_writes VALUES ('{table}', {bytes}); END;"
            ))
            .await
            .unwrap();
        }
    }
}

async fn write_totals(db: &DatabaseConnection) -> (i64, i64, i64) {
    let row = db.query_one_raw(Statement::from_string(DbBackend::Sqlite,
        "SELECT SUM(kind='state') AS heads, SUM(kind='part') AS parts, SUM(bytes) AS bytes FROM observed_writes"
    )).await.unwrap().unwrap();
    (
        row.try_get("", "heads").unwrap(),
        row.try_get("", "parts").unwrap(),
        row.try_get("", "bytes").unwrap(),
    )
}

#[tokio::test]
#[ignore = "local write size/time probe, one size per process for peak RSS"]
async fn profile_sqlite_receipt_writes() {
    let count = std::env::var("TGDOWN_BENCH_RECORDS")
        .ok()
        .map(|n| n.parse::<usize>().unwrap())
        .unwrap_or(5000);
    assert!([100, 1000, 5000].contains(&count));
    let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
    Storage::ensure_schema_on(&db).await.unwrap();
    let mut state = monitor_snapshot(count);
    state.task.rules.publish_mode = "individual".to_owned();
    Storage::save_on(&db, &state).await.unwrap();
    observe_writes(&db).await;
    let start = std::time::Instant::now();
    for i in 0..12 {
        std::sync::Arc::make_mut(&mut state.records)[count - 12 + i].published_message_ids =
            vec![601 + i as i32];
        Storage::save_on(&db, &state).await.unwrap();
    }
    let us = start.elapsed().as_micros();
    let (heads, parts, bytes) = write_totals(&db).await;
    let memory = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let peak = memory
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|s| s.split_whitespace().next())
        .unwrap_or("n/a");
    eprintln!(
        "SQLITE records={count} heads={heads} parts={parts} bytes={bytes} us={us} peak_KiB={peak}"
    );
    assert_eq!((heads, parts), (12, 12));
    assert!(bytes < 300_000);
    let restored = Storage::load_on(&db).await.unwrap().pop().unwrap();
    assert_eq!(restored.records, state.records);
}

async fn test_db() -> DatabaseConnection {
    let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
    Storage::ensure_schema_on(&db).await.unwrap();
    Storage::ensure_schema_on(&db).await.unwrap();
    db
}

async fn group_count(db: &DatabaseConnection) -> i64 {
    db.query_one_raw(Statement::from_string(
        DbBackend::Sqlite,
        "SELECT COUNT(*) AS n FROM tg_download_task_part WHERE task_id = 10",
    ))
    .await
    .unwrap()
    .unwrap()
    .try_get("", "n")
    .unwrap()
}

async fn assert_stored(db: &DatabaseConnection, snapshot: &DownloadSnapshot) {
    let mut restored = Storage::load_on(db).await.unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(
        serde_json::to_value(restored.pop().unwrap()).unwrap(),
        serde_json::to_value(snapshot).unwrap()
    );
}

#[tokio::test]
async fn sqlite_upgrades_on_save_then_writes_only_changed_groups_and_removes_old_tails() {
    let db = test_db().await;
    let mut snapshot = monitor_snapshot(101);
    Storage::save_json(&db, 10, serde_json::to_string(&snapshot).unwrap())
        .await
        .unwrap();
    assert_stored(&db, &snapshot).await;
    assert_eq!(group_count(&db).await, 0);
    Storage::save_on(&db, &snapshot).await.unwrap();
    assert_eq!(group_count(&db).await, 4);
    observe_writes(&db).await;
    snapshot.pause_requested = true;
    Storage::save_on(&db, &snapshot).await.unwrap();
    let (heads, parts, _) = write_totals(&db).await;
    assert_eq!((heads, parts), (1, 0));
    for idx in [0, 32, 100] {
        std::sync::Arc::make_mut(&mut snapshot.records)[idx].published_message_ids = vec![512];
        Storage::save_on(&db, &snapshot).await.unwrap();
    }
    let (heads, parts, _) = write_totals(&db).await;
    assert_eq!((heads, parts), (4, 3));
    assert_stored(&db, &snapshot).await;
    for (size, expected) in [(64, 2), (33, 2), (32, 0), (0, 0)] {
        std::sync::Arc::make_mut(&mut snapshot.records).truncate(size);
        Storage::save_on(&db, &snapshot).await.unwrap();
        assert_eq!(group_count(&db).await, expected);
        assert_stored(&db, &snapshot).await;
    }
}

#[tokio::test]
async fn sqlite_failed_part_write_rolls_back_receipts_cursor_and_tail_even_on_cache_hit() {
    let db = test_db().await;
    let mut previous = monitor_snapshot(100);
    let records = std::sync::Arc::make_mut(&mut previous.records);
    records[0].published_message_ids = vec![501];
    records[1].publish_in_progress = true;
    Storage::save_on(&db, &previous).await.unwrap();
    let mut candidate = previous.clone();
    candidate.last_scanned_message_id = candidate.pending_scan_through.take();
    let records = std::sync::Arc::make_mut(&mut candidate.records);
    records[1].publish_in_progress = false;
    records[1].published_message_ids = vec![502];
    records[34].preview_published = true;
    records.truncate(66);
    db.execute_unprepared(
        "CREATE TRIGGER reject_part BEFORE UPDATE ON tg_download_task_part
        WHEN NEW.part_num = 1 BEGIN SELECT RAISE(ABORT, 'reject part'); END;",
    )
    .await
    .unwrap();
    assert!(Storage::save_on(&db, &candidate).await.is_err());
    assert_eq!(group_count(&db).await, 4);
    assert_stored(&db, &previous).await;
    db.execute_unprepared("DROP TRIGGER reject_part")
        .await
        .unwrap();
    Storage::save_on(&db, &candidate).await.unwrap();
    assert_eq!(group_count(&db).await, 3);
    assert_stored(&db, &candidate).await;
}

#[tokio::test]
async fn sqlite_bad_parts_are_isolated_repaired_and_deleted_without_foreign_keys() {
    let db = test_db().await;
    let snapshot = monitor_snapshot(99);
    let mut valid = monitor_snapshot(1);
    valid.task.task_id = -4;
    Storage::save_on(&db, &valid).await.unwrap();
    Storage::save_on(&db, &snapshot).await.unwrap();
    for sql in [
        "DELETE FROM tg_download_task_part WHERE task_id=10 AND part_num=1",
        "UPDATE tg_download_task_part SET payload=(SELECT payload FROM tg_download_task_part WHERE task_id=10 AND part_num=0) WHERE task_id=10 AND part_num=1",
        "UPDATE tg_download_task_part SET part_num=9 WHERE task_id=10 AND part_num=2",
        "UPDATE tg_download_task_state SET snapshot_json=replace(snapshot_json,'\"tgdown_sqlite\":1','\"tgdown_sqlite\":9') WHERE task_id=10",
    ] {
        db.execute_unprepared(sql).await.unwrap();
        assert_stored(&db, &valid).await;
        Storage::save_on(&db, &snapshot).await.unwrap();
        let mut loaded = Storage::load_on(&db).await.unwrap();
        assert_eq!(loaded.len(), 2);
        loaded.sort_by_key(|s| s.task.task_id);
        assert_eq!(loaded[1].records, snapshot.records);
    }
    db.execute_unprepared("PRAGMA foreign_keys=OFF")
        .await
        .unwrap();
    db.execute_unprepared(
        "CREATE TRIGGER reject_parent BEFORE DELETE ON tg_download_task_state
        BEGIN SELECT RAISE(ABORT, 'reject delete'); END;",
    )
    .await
    .unwrap();
    assert!(Storage::delete_on(&db, 10).await.is_err());
    assert_eq!(group_count(&db).await, 4);
    db.execute_unprepared("DROP TRIGGER reject_parent")
        .await
        .unwrap();
    Storage::delete_on(&db, 10).await.unwrap();
    assert_eq!(group_count(&db).await, 0);
    assert_stored(&db, &valid).await;
}

#[tokio::test]
#[ignore = "isolated large file-backed SQLite memory and write probe"]
async fn profile_sqlite_history() {
    let count = std::env::var("TGDOWN_BENCH_RECORDS")
        .unwrap_or_else(|_| "5000".into())
        .parse::<usize>()
        .unwrap();
    assert!([5000, 25000, 100000].contains(&count));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = sea_orm::Database::connect(format!("sqlite://{}?mode=rwc", path.display()))
        .await
        .unwrap();
    Storage::ensure_schema_on(&db).await.unwrap();
    let mut state = monitor_snapshot(count);
    state.task.rules.publish_mode = "individual".into();
    let long = std::env::var_os("TGDOWN_LONG_TITLE").is_some();
    for (i, r) in std::sync::Arc::make_mut(&mut state.records)
        .iter_mut()
        .enumerate()
    {
        if long {
            r.caption = "x".repeat(512);
        }
        if i + 1 < count {
            r.published_message_ids = vec![1 + i as i32];
        }
    }
    observe_writes(&db).await;
    for (case, changed) in [
        ("cold", count.div_ceil(32)),
        ("tail", 1),
        ("unchanged", 0),
        ("cursor", 0),
        ("groups", 3),
        ("switch", count.div_ceil(32)),
    ] {
        match case {
            "tail" => {
                std::sync::Arc::make_mut(&mut state.records)[count - 1].published_message_ids =
                    vec![count as i32]
            }
            "cursor" => state.last_scanned_message_id = state.pending_scan_through.take(),
            "groups" => {
                for i in [0, count / 2, count - 1] {
                    std::sync::Arc::make_mut(&mut state.records)[i].preview_published = true;
                }
            }
            "switch" => state.task.task_id += 1,
            _ => (),
        }
        db.execute_unprepared("DELETE FROM observed_writes")
            .await
            .unwrap();
        let started = std::time::Instant::now();
        Storage::save_on(&db, &state).await.unwrap();
        let elapsed = started.elapsed();
        let (heads, parts, bytes) = write_totals(&db).await;
        assert_eq!((heads, parts), (1, changed as i64));
        let memory = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let peak = memory
            .lines()
            .find(|s| s.starts_with("VmHWM:"))
            .unwrap_or_default();
        eprintln!("HISTORY {count} long={long} {case} {elapsed:?} heads={heads} parts={parts} bytes={bytes} {peak}");
    }
    let restored = Storage::load_one_on(&db, state.task.task_id).await.unwrap();
    assert_eq!(restored.records, state.records);
    assert_eq!(
        restored.last_scanned_message_id,
        state.last_scanned_message_id
    );
    assert_eq!(restored.pending_scan_through, state.pending_scan_through);
    db.close().await.unwrap();
}
