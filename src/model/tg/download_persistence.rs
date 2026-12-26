use crate::common::error::{Error, Result};
use crate::db::DB_WRITE;
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// An initial, newest-first scan in progress. Selected records are frozen but
/// must not be transferred until every page has been collected and ordered.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryScan {
    pub before: i32,
    pub newest: i32,
    pub selected: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadSnapshot {
    pub task: TgDownloadTask,
    pub records: std::sync::Arc<Vec<TgDownloadRecord>>,
    pub last_scanned_message_id: Option<i32>,
    /// The frozen selection is already in records. Commit its cursor only after
    /// all downloads and any configured sends have succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_scan_through: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_scan: Option<HistoryScan>,
    pub pause_requested: bool,
}

// Keep existing TEXT rows readable. MySQL 5.7 also limits the size of a single
// packet, so a wider column alone cannot safely hold long-running monitors.
const INLINE_BYTES: usize = u16::MAX as usize;
const PART_BYTES: usize = 512 * 1024;
const RECORDS_PER_PART: usize = 128;
// Only retain a bounded prefix of one monitor. Never retain the live Arc:
// the next receipt would clone the entire history under the registry lock.
const ENCODE_CACHE_BYTES: usize = 8 * 1024 * 1024;

struct CachedGroup {
    records: Box<[TgDownloadRecord]>,
    json: Box<[u8]>,
}

#[derive(Default)]
struct EncodeCache {
    task_id: Option<i64>,
    groups: Vec<CachedGroup>,
}

impl EncodeCache {
    fn group_cost(records: &[TgDownloadRecord], json: &[u8]) -> usize {
        // JSON includes at least the bytes of every owned string. Allow for a
        // second copy of these strings plus the structs and binary ID arrays.
        2 * json.len()
            + std::mem::size_of_val(records)
            + records
                .iter()
                .map(|r| std::mem::size_of_val(r.published_message_ids.as_slice()))
                .sum::<usize>()
    }
}

static ENCODE_CACHE: std::sync::LazyLock<parking_lot::Mutex<EncodeCache>> =
    std::sync::LazyLock::new(Default::default);

// Emit comma-separated records, without array brackets. SQLite appends each
// slice directly; MySQL keeps the same boundaries for incremental writes.
fn encode_record_groups(
    snapshot: &DownloadSnapshot,
    mut cache: Option<&mut EncodeCache>,
    mut emit: impl FnMut(std::borrow::Cow<'_, [u8]>),
) -> Result<()> {
    let records = &snapshot.records;
    if let Some(previous) = cache.as_deref_mut() {
        if previous.task_id != Some(snapshot.task.task_id) {
            previous.groups.clear();
            previous.task_id = Some(snapshot.task.task_id);
        }
        previous
            .groups
            .truncate(records.len().div_ceil(RECORDS_PER_PART));
    }
    let mut remaining = ENCODE_CACHE_BYTES;
    for (index, batch) in records.chunks(RECORDS_PER_PART).enumerate() {
        if let Some(hit) = cache
            .as_deref()
            .and_then(|c| c.groups.get(index))
            .filter(|group| group.records.as_ref() == batch)
        {
            let cost = EncodeCache::group_cost(batch, &hit.json);
            if cost <= remaining {
                remaining -= cost;
                emit(std::borrow::Cow::Borrowed(&hit.json));
                continue;
            }
        }
        let mut group = Vec::new();
        for record in batch {
            if index > 0 || !group.is_empty() {
                group.push(b',');
            }
            serde_json::to_writer(&mut group, record)?;
        }
        // Cache before adding the closing bracket, since appending another
        // group can turn the previous last group into an interior group.
        if let Some(current) = cache.as_deref_mut() {
            let cost = EncodeCache::group_cost(batch, &group);
            if cost > remaining {
                current.groups.truncate(index);
                cache = None;
            } else {
                remaining -= cost;
                let entry = CachedGroup {
                    records: batch.into(),
                    json: group.as_slice().into(),
                };
                if let Some(previous) = current.groups.get_mut(index) {
                    *previous = entry;
                } else {
                    current.groups.push(entry);
                }
            }
        }
        emit(std::borrow::Cow::Owned(group));
    }
    Ok(())
}

// Preserve serde's original field order for single-column snapshots. In
// particular, do not create an extra copy of all groups just to join them.
fn encode_inline(snapshot: &DownloadSnapshot, cache: Option<&mut EncodeCache>) -> Result<String> {
    let DownloadSnapshot {
        task,
        records: _,
        last_scanned_message_id,
        pending_scan_through,
        history_scan,
        pause_requested,
    } = snapshot;
    let mut json = Vec::from(br#"{"task":"#.as_slice());
    serde_json::to_writer(&mut json, task)?;
    json.extend_from_slice(br#","records":["#);
    encode_record_groups(snapshot, cache, |chunk| json.extend_from_slice(&chunk))?;
    json.extend_from_slice(br#"],"last_scanned_message_id":"#);
    serde_json::to_writer(&mut json, last_scanned_message_id)?;
    if let Some(cursor) = pending_scan_through {
        json.extend_from_slice(br#","pending_scan_through":"#);
        serde_json::to_writer(&mut json, cursor)?;
    }
    if let Some(scan) = history_scan {
        json.extend_from_slice(br#","history_scan":"#);
        serde_json::to_writer(&mut json, scan)?;
    }
    json.extend_from_slice(br#","pause_requested":"#);
    serde_json::to_writer(&mut json, pause_requested)?;
    json.push(b'}');
    String::from_utf8(json).map_err(|err| Error::Message(format!("下载任务快照编码失败: {err}")))
}

#[derive(Serialize, Deserialize)]
struct SnapshotParts {
    tgdown_parts: usize,
    bytes: usize,
    sha256: String,
}

struct MysqlSnapshot {
    header: String,
    parts: Vec<(Vec<u8>, String)>,
}

impl MysqlSnapshot {
    fn encode(snapshot: &DownloadSnapshot) -> Result<Self> {
        // Concurrent saves should never queue behind another task's encoder.
        // This cache is an optimization only: SQL always checks the stored data.
        let mut cache = (snapshot.records.len() >= RECORDS_PER_PART)
            .then(|| ENCODE_CACHE.try_lock())
            .flatten();
        Self::encode_with(snapshot, cache.as_deref_mut())
    }

    fn encode_with(snapshot: &DownloadSnapshot, cache: Option<&mut EncodeCache>) -> Result<Self> {
        // Keep metadata independent of variable-length receipts. Destructure
        // exhaustively so adding a field also requires handling it here.
        let DownloadSnapshot {
            task,
            records: _,
            last_scanned_message_id,
            pending_scan_through,
            history_scan,
            pause_requested,
        } = snapshot;
        let mut metadata = serde_json::json!({
            "task": task,
            "last_scanned_message_id": last_scanned_message_id,
            "pause_requested": pause_requested,
        });
        if let Some(cursor) = pending_scan_through {
            metadata["pending_scan_through"] = (*cursor).into();
        }
        if let Some(scan) = history_scan {
            metadata["history_scan"] = serde_json::to_value(scan)?;
        }
        let mut prefix = serde_json::to_vec(&metadata)?;
        prefix.pop(); // Replace the outer object's closing brace.
        prefix.extend_from_slice(br#","records":["#);
        let mut groups = vec![prefix];
        encode_record_groups(snapshot, cache, |chunk| groups.push(chunk.into_owned()))?;
        groups.last_mut().unwrap().extend_from_slice(b"]}");
        Self::from_groups(groups)
    }

    fn from_groups(groups: Vec<Vec<u8>>) -> Result<Self> {
        let bytes = groups.iter().map(Vec::len).sum::<usize>();
        if bytes <= INLINE_BYTES {
            let header = String::from_utf8(groups.concat())
                .map_err(|err| Error::Message(format!("下载任务快照编码失败: {err}")))?;
            return Ok(Self {
                header,
                parts: vec![],
            });
        }
        let mut digest = Sha256::new();
        let mut parts = Vec::new();
        for group in groups {
            digest.update(&group);
            if group.len() <= PART_BYTES {
                let hash = hex::encode(Sha256::digest(&group));
                parts.push((group, hash));
            } else {
                for chunk in group.chunks(PART_BYTES) {
                    parts.push((chunk.to_vec(), hex::encode(Sha256::digest(chunk))));
                }
            }
        }
        let header = serde_json::to_string(&SnapshotParts {
            tgdown_parts: parts.len(),
            bytes,
            sha256: hex::encode(digest.finalize()),
        })?;
        Ok(Self { header, parts })
    }
}

pub struct TgDownloadPersistence;

impl TgDownloadPersistence {
    pub(crate) async fn ensure_schema_on(db: &DatabaseConnection) -> Result<()> {
        db.execute_unprepared(
            "CREATE TABLE IF NOT EXISTS tg_download_task_state (
                task_id BIGINT NOT NULL PRIMARY KEY,
                snapshot_json TEXT NOT NULL,
                updated_at TIMESTAMP
            )",
        )
        .await?;
        if db.get_database_backend() == DbBackend::MySql {
            db.execute_unprepared(
                "CREATE TABLE IF NOT EXISTS tg_download_task_part (
                    task_id BIGINT NOT NULL, part_num INT NOT NULL, payload MEDIUMBLOB NOT NULL,
                    PRIMARY KEY (task_id, part_num),
                    FOREIGN KEY (task_id) REFERENCES tg_download_task_state(task_id) ON DELETE CASCADE
                ) ENGINE=InnoDB",
            ).await?;
        }
        Ok(())
    }

    pub(crate) async fn encode_state(snapshot: &DownloadSnapshot) -> Result<String> {
        // A long-running monitor may have megabytes of history. Its records are
        // immutable until this serialization finishes, even if a pause races us.
        let snapshot = snapshot.clone();
        tokio::task::spawn_blocking(move || {
            if snapshot.records.len() >= RECORDS_PER_PART {
                if let Some(mut cache) = ENCODE_CACHE.try_lock() {
                    return encode_inline(&snapshot, Some(&mut cache));
                }
            }
            Ok(serde_json::to_string(&snapshot)?)
        })
        .await
        .map_err(|e| Error::Message(format!("下载任务快照编码中断: {e}")))?
    }

    pub async fn save_state(snapshot: &DownloadSnapshot) -> Result<()> {
        Self::save_on(DB_WRITE().await, snapshot).await
    }

    async fn save_on(db: &DatabaseConnection, snapshot: &DownloadSnapshot) -> Result<()> {
        if db.get_database_backend() == DbBackend::MySql {
            let task_id = snapshot.task.task_id;
            let snapshot = snapshot.clone();
            let encoded = tokio::task::spawn_blocking(move || MysqlSnapshot::encode(&snapshot))
                .await
                .map_err(|e| Error::Message(format!("下载任务快照编码中断: {e}")))??;
            return Self::save_mysql(db, task_id, encoded).await;
        }
        let json = Self::encode_state(snapshot).await?;
        Self::save_json(db, snapshot.task.task_id, json).await
    }

    async fn save_json(db: &DatabaseConnection, task_id: i64, json: String) -> Result<()> {
        let backend = db.get_database_backend();
        if backend != DbBackend::MySql {
            let sql = if backend == DbBackend::Postgres {
                "INSERT INTO tg_download_task_state (task_id, snapshot_json, updated_at) VALUES ($1, $2, CURRENT_TIMESTAMP) ON CONFLICT(task_id) DO UPDATE SET snapshot_json = EXCLUDED.snapshot_json, updated_at = CURRENT_TIMESTAMP"
            } else {
                "INSERT INTO tg_download_task_state (task_id, snapshot_json, updated_at) VALUES (?, ?, CURRENT_TIMESTAMP) ON CONFLICT(task_id) DO UPDATE SET snapshot_json = excluded.snapshot_json, updated_at = CURRENT_TIMESTAMP"
            };
            db.execute_raw(Statement::from_sql_and_values(
                backend,
                sql,
                [task_id.into(), json.into()],
            ))
            .await?;
            return Ok(());
        }
        Self::save_mysql(
            db,
            task_id,
            MysqlSnapshot::from_groups(vec![json.into_bytes()])?,
        )
        .await
    }

    async fn save_mysql(
        db: &DatabaseConnection,
        task_id: i64,
        snapshot: MysqlSnapshot,
    ) -> Result<()> {
        let backend = DbBackend::MySql;
        let MysqlSnapshot { header, parts } = snapshot;
        // Lock the parent first. A failed insert rolls back both the manifest
        // and its parts, including when shrinking back to a single inline row.
        let tx = db.begin().await?;
        tx.execute_raw(Statement::from_sql_and_values(backend,
            "INSERT INTO tg_download_task_state (task_id, snapshot_json, updated_at) VALUES (?, ?, CURRENT_TIMESTAMP) ON DUPLICATE KEY UPDATE snapshot_json = VALUES(snapshot_json), updated_at = CURRENT_TIMESTAMP",
            [task_id.into(), header.into()],
        )).await?;
        tx.execute_raw(Statement::from_sql_and_values(
            backend,
            "DELETE FROM tg_download_task_part WHERE task_id = ? AND (part_num < 0 OR part_num >= ?)",
            [task_id.into(), (parts.len() as i32).into()],
        ))
        .await?;
        // Compare against the locked database state, not a process-local cache:
        // missing or damaged chunks must be repaired even on an identical save.
        let mut existing = vec![None; parts.len()];
        if !parts.is_empty() {
            let rows = tx.query_all_raw(Statement::from_sql_and_values(backend,
                "SELECT part_num, SHA2(payload, 256) AS digest FROM tg_download_task_part WHERE task_id = ? FOR UPDATE",
                [task_id.into()],
            )).await?;
            for row in rows {
                let number = row.try_get::<i32>("", "part_num")? as usize;
                if let Some(slot) = existing.get_mut(number) {
                    *slot = Some(row.try_get::<String>("", "digest")?);
                }
            }
        }
        for (number, (chunk, digest)) in parts.into_iter().enumerate() {
            if existing[number].as_ref() == Some(&digest) {
                continue;
            }
            tx.execute_raw(Statement::from_sql_and_values(
                backend,
                "INSERT INTO tg_download_task_part (task_id, part_num, payload) VALUES (?, ?, ?) ON DUPLICATE KEY UPDATE payload = VALUES(payload)",
                [
                    task_id.into(),
                    (number as i32).into(),
                    chunk.into(),
                ],
            ))
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn read_json(db: &impl ConnectionTrait, task_id: i64, header: String) -> Result<Vec<u8>> {
        if db.get_database_backend() != DbBackend::MySql
            || !header.starts_with(r#"{"tgdown_parts":"#)
        {
            return Ok(header.into_bytes());
        }
        let manifest: SnapshotParts = serde_json::from_str(&header)?;
        let rows = db.query_all_raw(Statement::from_sql_and_values(DbBackend::MySql,
            "SELECT part_num, payload FROM tg_download_task_part WHERE task_id = ? ORDER BY part_num",
            [task_id.into()],
        )).await?;
        if rows.is_empty() || rows.len() != manifest.tgdown_parts {
            return Err(Error::Message("下载任务快照分段缺失".into()));
        }
        let mut bytes = Vec::new();
        for (index, row) in rows.into_iter().enumerate() {
            if row.try_get::<i32>("", "part_num")? != index as i32 {
                return Err(Error::Message("下载任务快照分段序号错误".into()));
            }
            bytes.extend(row.try_get::<Vec<u8>>("", "payload")?);
        }
        if bytes.len() != manifest.bytes || hex::encode(Sha256::digest(&bytes)) != manifest.sha256 {
            return Err(Error::Message("下载任务快照分段校验失败".into()));
        }
        Ok(bytes)
    }

    pub async fn load_all() -> Result<Vec<DownloadSnapshot>> {
        let db = DB_WRITE().await;
        Self::ensure_schema_on(db).await?;
        Self::load_on(db).await
    }

    async fn load_on(db: &DatabaseConnection) -> Result<Vec<DownloadSnapshot>> {
        let tx = db.begin().await?;
        let rows = tx
            .query_all_raw(Statement::from_string(
                db.get_database_backend(),
                "SELECT task_id, snapshot_json FROM tg_download_task_state ORDER BY updated_at ASC",
            ))
            .await?;
        let mut snapshots = Vec::new();
        for row in rows {
            let task_id: i64 = row.try_get("", "task_id")?;
            let snapshot: Result<DownloadSnapshot> = async {
                let bytes =
                    Self::read_json(&tx, task_id, row.try_get("", "snapshot_json")?).await?;
                let snapshot: DownloadSnapshot = serde_json::from_slice(&bytes)?;
                if snapshot.task.task_id != task_id {
                    return Err(Error::Message("下载任务编号与快照不匹配".into()));
                }
                Ok(snapshot)
            }
            .await;
            match snapshot {
                Ok(snapshot) => snapshots.push(snapshot),
                Err(error) => {
                    tracing::error!(task_id, "无法恢复此 TG 任务，已保留原始记录: {error}")
                }
            }
        }
        tx.commit().await?;
        Ok(snapshots)
    }

    pub async fn delete_state(task_id: i64) -> Result<()> {
        let db = DB_WRITE().await;
        let backend = db.get_database_backend();
        let sql = if backend == DbBackend::Postgres {
            "DELETE FROM tg_download_task_state WHERE task_id = $1"
        } else {
            "DELETE FROM tg_download_task_state WHERE task_id = ?"
        };
        db.execute_raw(Statement::from_sql_and_values(
            backend,
            sql,
            [task_id.into()],
        ))
        .await?;
        Ok(())
    }
}

#[cfg(test)]
fn monitor_snapshot(count: usize) -> DownloadSnapshot {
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
                .map(|g| EncodeCache::group_cost(&g.records, &g.json))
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
        .map(|g| EncodeCache::group_cost(&g.records, &g.json))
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
#[cfg(test)]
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

#[cfg(test)]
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

#[cfg(all(test, feature = "sqlite"))]
mod sqlite_tests {
    use super::TgDownloadPersistence as Storage;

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
}
