use crate::common::error::{Error, Result};
use crate::db::DB_WRITE;
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod sqlite;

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

struct CachedGroup<T> {
    records: Box<[TgDownloadRecord]>,
    json: T,
}

#[derive(Default)]
struct EncodeCache<T = Vec<u8>> {
    task_id: Option<i64>,
    groups: Vec<CachedGroup<T>>,
}

impl<T> EncodeCache<T> {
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

// MySQL and inline snapshots use comma-separated fragments. SQLite uses
// standalone arrays. Cache equality must include every field of each record.
fn encode_record_groups(
    snapshot: &DownloadSnapshot,
    cache: Option<&mut EncodeCache>,
    emit: impl FnMut(std::borrow::Cow<'_, Vec<u8>>),
) -> Result<()> {
    visit_groups(
        snapshot,
        cache,
        RECORDS_PER_PART,
        |index, batch| {
            let mut group = Vec::new();
            for record in batch {
                if index > 0 || !group.is_empty() {
                    group.push(b',');
                }
                serde_json::to_writer(&mut group, record)?;
            }
            Ok(group)
        },
        emit,
    )
}

fn visit_groups<T: Clone + AsRef<[u8]>>(
    snapshot: &DownloadSnapshot,
    mut cache: Option<&mut EncodeCache<T>>,
    group_size: usize,
    encode: impl Fn(usize, &[TgDownloadRecord]) -> Result<T>,
    mut emit: impl FnMut(std::borrow::Cow<'_, T>),
) -> Result<()> {
    let records = &snapshot.records;
    if let Some(previous) = cache.as_deref_mut() {
        if previous.task_id != Some(snapshot.task.task_id) {
            previous.groups.clear();
            previous.task_id = Some(snapshot.task.task_id);
        }
        previous.groups.truncate(records.len().div_ceil(group_size));
    }
    let mut remaining = ENCODE_CACHE_BYTES;
    for (index, batch) in records.chunks(group_size).enumerate() {
        if let Some(hit) = cache
            .as_deref()
            .and_then(|c| c.groups.get(index))
            .filter(|group| group.records.as_ref() == batch)
        {
            let cost = EncodeCache::<T>::group_cost(batch, hit.json.as_ref());
            if cost <= remaining {
                remaining -= cost;
                emit(std::borrow::Cow::Borrowed(&hit.json));
                continue;
            }
        }
        let group = encode(index, batch)?;
        if let Some(current) = cache.as_deref_mut() {
            let cost = EncodeCache::<T>::group_cost(batch, group.as_ref());
            if cost > remaining {
                current.groups.truncate(index);
                cache = None;
            } else {
                remaining -= cost;
                let entry = CachedGroup {
                    records: batch.into(),
                    json: group.clone(),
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
        if db.get_database_backend() == DbBackend::Sqlite {
            sqlite::ensure_schema(db).await?;
        } else if db.get_database_backend() == DbBackend::MySql {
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
        if db.get_database_backend() == DbBackend::Sqlite {
            return sqlite::save(db, snapshot).await;
        }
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
                let header: String = row.try_get("", "snapshot_json")?;
                if db.get_database_backend() == DbBackend::Sqlite && sqlite::is_segmented(&header) {
                    return sqlite::read(&tx, task_id, &header).await;
                }
                let bytes = Self::read_json(&tx, task_id, header).await?;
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
        Self::delete_on(DB_WRITE().await, task_id).await
    }

    async fn delete_on(db: &DatabaseConnection, task_id: i64) -> Result<()> {
        let backend = db.get_database_backend();
        if backend == DbBackend::Sqlite {
            // Older installations can have SQLite foreign_keys disabled.
            let tx = db.begin().await?;
            for table in ["tg_download_task_part", "tg_download_task_state"] {
                tx.execute_raw(Statement::from_sql_and_values(
                    backend,
                    format!("DELETE FROM {table} WHERE task_id = ?"),
                    [task_id.into()],
                ))
                .await?;
            }
            tx.commit().await?;
            return Ok(());
        }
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
mod tests;
#[cfg(test)]
pub(crate) use tests::verify_mysql_snapshots;

#[cfg(all(test, feature = "sqlite"))]
mod sqlite_tests;
