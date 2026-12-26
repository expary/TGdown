//! Format compatibility, bounded encoding and optional MySQL integration tests.
use super::*;

pub(super) fn monitor_snapshot(count: usize) -> DownloadSnapshot {
    let mut snapshot: DownloadSnapshot = serde_json::from_value(serde_json::json!({
        "task": {
            "task_id":"10", "account_id":"2", "peer_id":"-1000000000001", "chat_type":"channel",
            "limit":50,"order":"desc","monitor":true,"template_id":null,"bot_id":null,
            "rules":{},"media_types":[],"caption_keywords":["中文🌍"],
            "target_count":count,"downloaded_count":count,"deduplicated_count":0,
            "status":"monitoring","created_at":"now"
        },
        "records":[], "last_scanned_message_id":12,"pending_scan_through":5012,"pause_requested":false
    })).unwrap();
    let record: TgDownloadRecord = serde_json::from_value(serde_json::json!({
        "record_id":1,"message_id":13,"file_name":"file.mp4","original_file_name":"file.mp4",
        "published_message_ids":[],"media_type":"video","caption":"样例🌍\n\"records\":[]",
        "grouped_id":null,"date":"now","status":"downloaded","deduplicated":false,"created_at":"now"
    }))
    .unwrap();
    snapshot.records = std::sync::Arc::new(
        (1..=count)
            .map(|i| TgDownloadRecord {
                record_id: i as u64,
                message_id: 12 + i as i32,
                ..record.clone()
            })
            .collect(),
    );
    snapshot
}

#[test]
fn inline_cache_preserves_snapshot_bytes_across_receipts_and_cursor_commits() {
    let mut cache = EncodeCache::default();
    let mut check = |state: &DownloadSnapshot| {
        let json = encode_inline(state, Some(&mut cache)).unwrap();
        assert_eq!(json, serde_json::to_string(state).unwrap());
        assert_eq!(std::sync::Arc::strong_count(&state.records), 1);
    };
    check(&monitor_snapshot(0));
    let mut snapshot = monitor_snapshot(RECORDS_PER_PART * 2);
    check(&snapshot);
    let record = &mut std::sync::Arc::make_mut(&mut snapshot.records)[RECORDS_PER_PART];
    record.published_message_ids = vec![1001, 1002];
    record.grouped_id = Some(i64::MAX);
    record.preview_frames_sent = 4;
    snapshot.pause_requested = true;
    snapshot.last_scanned_message_id = None;
    check(&snapshot);
    snapshot.last_scanned_message_id = snapshot.pending_scan_through.take();
    snapshot.pause_requested = false;
    check(&snapshot);
    let mut extra = snapshot.records[0].clone();
    extra.message_id = 5678;
    std::sync::Arc::make_mut(&mut snapshot.records).push(extra);
    check(&snapshot);
    snapshot.task.task_id += 1;
    std::sync::Arc::make_mut(&mut snapshot.records).truncate(RECORDS_PER_PART);
    check(&snapshot);
}

#[test]
fn mysql_encode_cache_preserves_growth_edits_eviction_and_task_switches() {
    let mut cache = EncodeCache::default();
    let check = |snapshot: &DownloadSnapshot, cache: &mut EncodeCache| {
        let expected = MysqlSnapshot::encode_with(snapshot, None).unwrap();
        let actual = MysqlSnapshot::encode_with(snapshot, Some(cache)).unwrap();
        assert_eq!(expected.header, actual.header);
        assert_eq!(expected.parts, actual.parts);
        assert!(std::sync::Arc::strong_count(&snapshot.records) == 1);
        assert!(
            cache
                .groups
                .iter()
                .map(|g| EncodeCache::<Vec<u8>>::group_cost(&g.records, &g.json))
                .sum::<usize>()
                <= ENCODE_CACHE_BYTES
        );
    };
    let mut snapshot = monitor_snapshot(RECORDS_PER_PART * 2);
    check(&snapshot, &mut cache);
    assert_eq!(cache.groups.len(), 2);
    let mut extra = snapshot.records[0].clone();
    extra.message_id = 5000;
    extra.record_id = 5000;
    std::sync::Arc::make_mut(&mut snapshot.records).push(extra);
    check(&snapshot, &mut cache);
    let updated = &mut std::sync::Arc::make_mut(&mut snapshot.records)[RECORDS_PER_PART];
    updated.published_message_ids = vec![101, 102, 103];
    updated.preview_frames_sent = 3;
    snapshot.pending_scan_through = None;
    check(&snapshot, &mut cache);
    snapshot.task.task_id += 1;
    std::sync::Arc::make_mut(&mut snapshot.records).truncate(RECORDS_PER_PART + 1);
    check(&snapshot, &mut cache);
    assert_eq!(cache.task_id, Some(snapshot.task.task_id));
    std::sync::Arc::make_mut(&mut snapshot.records)[RECORDS_PER_PART].caption =
        "x".repeat(ENCODE_CACHE_BYTES / 2);
    check(&snapshot, &mut cache);
    assert_eq!(cache.groups.len(), 1);
    std::sync::Arc::make_mut(&mut snapshot.records)[RECORDS_PER_PART]
        .caption
        .clear();
    check(&snapshot, &mut cache);
    assert_eq!(cache.groups.len(), 2);
}

#[test]
#[ignore = "local MySQL snapshot encoder comparison, no database or network"]
fn profile_mysql_receipt_encoding() {
    use std::time::{Duration, Instant};
    let mut snapshot = monitor_snapshot(5_000);
    let mut cache = EncodeCache::default();
    let mut full = Duration::ZERO;
    let mut warm = Duration::ZERO;
    let start = Instant::now();
    let first = MysqlSnapshot::encode_with(&snapshot, Some(&mut cache)).unwrap();
    let cold = start.elapsed();
    let manifest: SnapshotParts = serde_json::from_str(&first.header).unwrap();
    drop(first);
    let rounds = 6;
    for i in 0..rounds {
        std::sync::Arc::make_mut(&mut snapshot.records)[2499]
            .published_message_ids
            .push(101 + i);
        let mut encode = |reuse: bool| {
            let start = Instant::now();
            let result =
                MysqlSnapshot::encode_with(&snapshot, reuse.then_some(&mut cache)).unwrap();
            let elapsed = start.elapsed();
            if reuse {
                warm += elapsed;
            } else {
                full += elapsed;
            }
            result
        };
        let a = encode(i % 2 == 0);
        let b = encode(i % 2 != 0);
        assert_eq!(a.header, b.header);
        assert_eq!(a.parts, b.parts);
    }
    let budget: usize = cache
        .groups
        .iter()
        .map(|g| EncodeCache::<Vec<u8>>::group_cost(&g.records, &g.json))
        .sum();
    eprintln!("records=5000 bytes={} cached_groups={} estimated_cache_bytes={budget} rounds={rounds} cold_us={} full_avg_us={} reuse_avg_us={}", manifest.bytes, cache.groups.len(), cold.as_micros(), full.as_micros()/rounds as u128, warm.as_micros()/rounds as u128);
}

#[test]
fn mysql_snapshot_roundtrips_inline_split_and_oversized_records() {
    for count in [
        0,
        1,
        RECORDS_PER_PART,
        RECORDS_PER_PART + 1,
        RECORDS_PER_PART * 2,
    ] {
        let mut snapshot = monitor_snapshot(count);
        if count == 1 {
            snapshot.pending_scan_through = None;
            std::sync::Arc::make_mut(&mut snapshot.records)[0].caption =
                "🌍".repeat(PART_BYTES / 4);
        }
        let encoded = MysqlSnapshot::encode(&snapshot).unwrap();
        let bytes = if encoded.parts.is_empty() {
            assert!(encoded.header.len() <= INLINE_BYTES);
            encoded.header.into_bytes()
        } else {
            let manifest: SnapshotParts = serde_json::from_str(&encoded.header).unwrap();
            assert_eq!(manifest.tgdown_parts, encoded.parts.len());
            let mut bytes = vec![];
            for (part, hash) in encoded.parts {
                assert!(part.len() <= PART_BYTES);
                assert_eq!(hex::encode(Sha256::digest(&part)), hash);
                bytes.extend(part);
            }
            assert_eq!(manifest.bytes, bytes.len());
            assert_eq!(manifest.sha256, hex::encode(Sha256::digest(&bytes)));
            bytes
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            serde_json::to_value(snapshot).unwrap()
        );
    }
}

// Called only after the integration test has verified an empty, disposable DB.
pub(crate) async fn verify_mysql_snapshots(db: &DatabaseConnection) {
    use TgDownloadPersistence as Storage;
    Storage::ensure_schema_on(db).await.unwrap();
    Storage::ensure_schema_on(db).await.unwrap();
    let snapshot = |id: i64, caption: &str| {
        serde_json::json!({
            "task": {
                "task_id": id.to_string(), "account_id": "2", "peer_id": "-1000000000001",
                "chat_type": "channel", "limit": 5000, "order": "desc", "monitor": true,
                "template_id": null, "bot_id": null, "rules": {}, "media_types": [],
                "caption_keywords": [caption], "target_count": 0, "downloaded_count": 0,
                "deduplicated_count": 0, "status": "monitoring", "created_at": "now"
            },
            "records": [], "last_scanned_message_id": 12, "pause_requested": false
        })
        .to_string()
    };
    let small = snapshot(10, "原有进度");
    let caption = "中文🌍".repeat(450_000);
    let large = snapshot(10, &caption);
    assert!(large.len() > 4 * 1024 * 1024);
    Storage::save_json(db, 10, small.clone()).await.unwrap();
    // Fail after one chunk, verifying the rollback also restores the inline row.
    db.execute_unprepared("CREATE TRIGGER fail_second_part BEFORE INSERT ON tg_download_task_part FOR EACH ROW BEGIN IF NEW.part_num = 1 THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'simulated write failure'; END IF; END").await.unwrap();
    let failure = Storage::save_json(db, 10, large.clone()).await.unwrap_err();
    assert!(failure.to_string().contains("simulated write failure"));
    db.execute_unprepared("DROP TRIGGER fail_second_part")
        .await
        .unwrap();
    let recovered = Storage::load_on(db).await.unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].task.caption_keywords, ["原有进度"]);
    Storage::save_json(db, 10, large.clone()).await.unwrap();
    let restored = Storage::load_on(db).await.unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].task.caption_keywords[0], caption);
    assert_eq!(restored[0].last_scanned_message_id, Some(12));
    // Malformed rows and an ID mismatch must never shadow a valid task.
    Storage::save_json(db, 11, snapshot(11, "正常"))
        .await
        .unwrap();
    Storage::save_json(db, 12, "invalid".to_owned())
        .await
        .unwrap();
    Storage::save_json(db, 13, snapshot(11, "冲突"))
        .await
        .unwrap();
    for sql in [
        "UPDATE tg_download_task_part SET payload = REPEAT('x', LENGTH(payload)) WHERE task_id=10 AND part_num=1",
        "DELETE FROM tg_download_task_part WHERE task_id=10 AND part_num=1",
    ] {
        db.execute_unprepared(sql).await.unwrap();
        let restored = Storage::load_on(db).await.unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].task.task_id, 11);
    }
    verify_mysql_receipt_writes(db).await;
    for shrink in [true, false] {
        if shrink {
            Storage::save_json(db, 10, small.clone()).await.unwrap();
        } else {
            Storage::save_json(db, 10, large.clone()).await.unwrap();
            db.execute_unprepared("DELETE FROM tg_download_task_state WHERE task_id=10")
                .await
                .unwrap();
        }
        assert!(db
            .query_all_raw(Statement::from_string(
                DbBackend::MySql,
                "SELECT part_num FROM tg_download_task_part"
            ))
            .await
            .unwrap()
            .is_empty());
    }
}

async fn verify_mysql_receipt_writes(db: &DatabaseConnection) {
    use TgDownloadPersistence as Storage;
    async fn writes(db: &DatabaseConnection) -> Vec<(i32, i32)> {
        let rows = db
            .query_all_raw(Statement::from_string(
                DbBackend::MySql,
                "SELECT part_num, payload_bytes FROM observed_writes ORDER BY part_num",
            ))
            .await
            .unwrap();
        db.execute_unprepared("DELETE FROM observed_writes")
            .await
            .unwrap();
        rows.into_iter()
            .map(|row| {
                (
                    row.try_get("", "part_num").unwrap(),
                    row.try_get("", "payload_bytes").unwrap(),
                )
            })
            .collect()
    }
    let mut state = monitor_snapshot(5_000);
    Storage::save_json(db, 10, serde_json::to_string(&state).unwrap())
        .await
        .unwrap();
    Storage::save_on(db, &state).await.unwrap(); // Upgrade a legacy fixed-size split.
    let original_bytes = serde_json::to_vec(&state).unwrap().len();
    db.execute_unprepared(
        "CREATE TABLE observed_writes (part_num INT, payload_bytes INT) ENGINE=InnoDB",
    )
    .await
    .unwrap();
    for event in ["INSERT", "UPDATE"] {
        db.execute_unprepared(&format!("CREATE TRIGGER observed_{event} AFTER {event} ON tg_download_task_part FOR EACH ROW INSERT INTO observed_writes VALUES (NEW.part_num, LENGTH(NEW.payload))")).await.unwrap();
    }
    db.execute_unprepared("CREATE TRIGGER observed_delete AFTER DELETE ON tg_download_task_part FOR EACH ROW INSERT INTO observed_writes VALUES (OLD.part_num, -1)").await.unwrap();
    let index = 2499;
    let part = (index / RECORDS_PER_PART + 1) as i32;
    std::sync::Arc::make_mut(&mut state.records)[index].published_message_ids = vec![101, 102, 103];
    Storage::save_on(db, &state).await.unwrap();
    let changed = writes(db).await;
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].0, part);
    let total = serde_json::to_vec(&state).unwrap().len();
    assert!(total > original_bytes);
    assert!(changed[0].1 > 0 && (changed[0].1 as usize) < total / 20);
    eprintln!("5000 records: previous={original_bytes} updated={total} changed_parts={} changed_payload_bytes={}", changed.len(), changed[0].1);
    Storage::save_on(db, &state).await.unwrap();
    assert!(writes(db).await.is_empty());

    // A failure after metadata was written cannot advance the cursor or drop a receipt.
    let mut next = state.clone();
    next.last_scanned_message_id = next.pending_scan_through.take();
    std::sync::Arc::make_mut(&mut next.records)[index]
        .published_message_ids
        .push(104);
    db.execute_unprepared(&format!("CREATE TRIGGER fail_receipt BEFORE UPDATE ON tg_download_task_part FOR EACH ROW BEGIN IF NEW.part_num = {part} THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'receipt write failure'; END IF; END")).await.unwrap();
    let error = Storage::save_on(db, &next).await.unwrap_err();
    assert!(format!("{error}").contains("receipt write failure"));
    db.execute_unprepared("DROP TRIGGER fail_receipt")
        .await
        .unwrap();
    assert!(writes(db).await.is_empty());
    let restored = Storage::load_on(db)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.task.task_id == 10)
        .unwrap();
    assert_eq!(
        serde_json::to_vec(&restored).unwrap(),
        serde_json::to_vec(&state).unwrap()
    );

    db.execute_unprepared("DELETE FROM tg_download_task_part WHERE task_id=10 AND part_num=2")
        .await
        .unwrap();
    db.execute_unprepared(
        "UPDATE tg_download_task_part SET payload='damaged' WHERE task_id=10 AND part_num=3",
    )
    .await
    .unwrap();
    writes(db).await;
    Storage::save_on(db, &state).await.unwrap();
    assert_eq!(
        writes(db).await.iter().map(|r| r.0).collect::<Vec<_>>(),
        [2, 3]
    );
    Storage::save_on(db, &next).await.unwrap();
    assert_eq!(
        writes(db).await.iter().map(|r| r.0).collect::<Vec<_>>(),
        [0, part]
    );
    let restored = Storage::load_on(db)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.task.task_id == 10)
        .unwrap();
    assert_eq!(
        serde_json::to_vec(&restored).unwrap(),
        serde_json::to_vec(&next).unwrap()
    );
    for trigger in ["observed_INSERT", "observed_UPDATE", "observed_delete"] {
        db.execute_unprepared(&format!("DROP TRIGGER {trigger}"))
            .await
            .unwrap();
    }
    db.execute_unprepared("DROP TABLE observed_writes")
        .await
        .unwrap();
}
