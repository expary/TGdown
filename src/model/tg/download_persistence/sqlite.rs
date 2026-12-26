//! SQLite snapshot format v1. A small task stays in the original JSON column.
//! A large task has one header and independently decodable, fixed-size record
//! groups. The header, changed groups and obsolete tail commit together.
use super::{visit_groups, DownloadSnapshot, EncodeCache, TgDownloadRecord};
use crate::common::error::{Error, Result};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::{Arc, LazyLock};

// Persisted layout. Changing the group size requires a new format version.
const GROUP_SIZE: usize = 32;
const VERSION: u8 = 1;
const BACKEND: DbBackend = DbBackend::Sqlite;

#[derive(Serialize, Deserialize)]
struct Header {
    tgdown_sqlite: u8,
    record_count: usize,
    records_sha256: String,
    // Keep the complete metadata nested so an older reader can never mistake
    // this header for a runnable task with a missing or empty record list.
    snapshot: DownloadSnapshot,
}

#[derive(Clone, Default)]
struct Part {
    payload: Arc<Vec<u8>>,
    digest: [u8; 32],
}

impl AsRef<[u8]> for Part {
    fn as_ref(&self) -> &[u8] {
        &self.payload
    }
}

impl Part {
    fn encode(_: usize, records: &[TgDownloadRecord]) -> Result<Self> {
        let payload = serde_json::to_vec(records)?;
        Ok(Self {
            digest: Sha256::digest(&payload).into(),
            payload: Arc::new(payload),
        })
    }
}

static CACHE: LazyLock<parking_lot::Mutex<EncodeCache<Part>>> = LazyLock::new(Default::default);

struct Encoded {
    header: String,
    parts: Vec<Part>,
}

fn encode(mut snapshot: DownloadSnapshot) -> Result<Encoded> {
    let record_count = snapshot.records.len();
    if record_count <= GROUP_SIZE {
        return Ok(Encoded {
            header: serde_json::to_string(&snapshot)?,
            parts: Vec::new(),
        });
    }
    let mut parts = Vec::with_capacity(record_count.div_ceil(GROUP_SIZE));
    let mut digest = Sha256::new();
    visit_groups(
        &snapshot,
        CACHE.try_lock().as_deref_mut(),
        GROUP_SIZE,
        Part::encode,
        |part| {
            digest.update(part.digest);
            parts.push(part.into_owned());
        },
    )?;
    snapshot.records = Arc::default();
    let header = serde_json::to_string(&Header {
        tgdown_sqlite: VERSION,
        record_count,
        records_sha256: hex::encode(digest.finalize()),
        snapshot,
    })?;
    Ok(Encoded { header, parts })
}

pub(super) async fn ensure_schema(db: &DatabaseConnection) -> Result<()> {
    db.execute_unprepared(
        "CREATE TABLE IF NOT EXISTS tg_download_task_part (
            task_id BIGINT NOT NULL, part_num INTEGER NOT NULL, payload BLOB NOT NULL,
            digest BLOB NOT NULL, PRIMARY KEY (task_id, part_num),
            FOREIGN KEY (task_id) REFERENCES tg_download_task_state(task_id) ON DELETE CASCADE
        ) WITHOUT ROWID",
    )
    .await?;
    // Invalidate a stale digest if a maintenance tool edits a group in place.
    // Normal writes always replace the digest together with the payload.
    db.execute_unprepared(
        "CREATE TRIGGER IF NOT EXISTS tg_download_part_changed
         AFTER UPDATE OF payload ON tg_download_task_part
         WHEN NEW.digest = OLD.digest AND NEW.payload <> OLD.payload
         BEGIN UPDATE tg_download_task_part SET digest = X''
           WHERE task_id = NEW.task_id AND part_num = NEW.part_num; END;",
    )
    .await?;
    Ok(())
}

pub(super) async fn save(db: &DatabaseConnection, snapshot: &DownloadSnapshot) -> Result<()> {
    let task_id = snapshot.task.task_id;
    let snapshot = snapshot.clone();
    let Encoded { header, parts } = tokio::task::spawn_blocking(move || encode(snapshot))
        .await
        .map_err(|e| Error::Message(format!("下载任务快照编码中断: {e}")))??;
    let tx = db.begin().await?;
    // Acquire the SQLite writer before comparing database digests. Never rely
    // on the previous encode succeeding or on the cache describing the disk.
    tx.execute_raw(Statement::from_sql_and_values(
        BACKEND,
        "INSERT INTO tg_download_task_state (task_id, snapshot_json, updated_at)
         VALUES (?, ?, CURRENT_TIMESTAMP) ON CONFLICT(task_id) DO UPDATE SET
         snapshot_json = excluded.snapshot_json, updated_at = CURRENT_TIMESTAMP",
        [task_id.into(), header.into()],
    ))
    .await?;
    tx.execute_raw(Statement::from_sql_and_values(
        BACKEND,
        "DELETE FROM tg_download_task_part WHERE task_id = ? AND (part_num < 0 OR part_num >= ?)",
        [task_id.into(), (parts.len() as i64).into()],
    ))
    .await?;
    if !parts.is_empty() {
        let mut existing = vec![None; parts.len()];
        let rows = tx
            .query_all_raw(Statement::from_sql_and_values(
                BACKEND,
                "SELECT part_num, digest FROM tg_download_task_part WHERE task_id = ?",
                [task_id.into()],
            ))
            .await?;
        for row in rows {
            let index: i64 = row.try_get("", "part_num")?;
            if let Some(slot) = existing.get_mut(index as usize) {
                *slot = Some(row.try_get::<Vec<u8>>("", "digest")?);
            }
        }
        for (index, part) in parts.into_iter().enumerate() {
            if existing[index].as_deref() == Some(part.digest.as_slice()) {
                continue;
            }
            tx.execute_raw(Statement::from_sql_and_values(
                BACKEND,
                "INSERT INTO tg_download_task_part (task_id, part_num, payload, digest)
                 VALUES (?, ?, ?, ?) ON CONFLICT(task_id, part_num) DO UPDATE SET
                 payload = excluded.payload, digest = excluded.digest",
                [
                    task_id.into(),
                    (index as i64).into(),
                    Arc::unwrap_or_clone(part.payload).into(),
                    part.digest.to_vec().into(),
                ],
            ))
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

pub(super) fn is_segmented(header: &str) -> bool {
    header.starts_with(r#"{"tgdown_sqlite":"#)
}

pub(super) async fn read(
    db: &impl ConnectionTrait,
    task_id: i64,
    json: &str,
) -> Result<DownloadSnapshot> {
    let header: Header = serde_json::from_str(json)?;
    if header.tgdown_sqlite != VERSION
        || header.record_count <= GROUP_SIZE
        || header.snapshot.task.task_id != task_id
        || !header.snapshot.records.is_empty()
    {
        return Err(Error::Message(
            "下载任务 SQLite 分段头无效或版本不支持".into(),
        ));
    }
    let rows = db.query_all_raw(Statement::from_sql_and_values(BACKEND,
        "SELECT part_num, payload FROM tg_download_task_part WHERE task_id = ? ORDER BY part_num",
        [task_id.into()],
    )).await?;
    if rows.len() != header.record_count.div_ceil(GROUP_SIZE) {
        return Err(Error::Message("下载任务 SQLite 分段缺失".into()));
    }
    tokio::task::spawn_blocking(move || {
        let mut digest = Sha256::new();
        let mut records = Vec::with_capacity(header.record_count);
        for (index, row) in rows.into_iter().enumerate() {
            if row.try_get::<i64>("", "part_num")? != index as i64 {
                return Err(Error::Message("下载任务 SQLite 分段序号错误".into()));
            }
            let payload: Vec<u8> = row.try_get("", "payload")?;
            digest.update(Sha256::digest(&payload));
            let group: Vec<TgDownloadRecord> = serde_json::from_slice(&payload)?;
            if group.len() != (header.record_count - records.len()).min(GROUP_SIZE) {
                return Err(Error::Message("下载任务 SQLite 分段条数错误".into()));
            }
            records.extend(group);
        }
        if hex::encode(digest.finalize()) != header.records_sha256 {
            return Err(Error::Message("下载任务 SQLite 分段校验失败".into()));
        }
        Ok(DownloadSnapshot {
            records: Arc::new(records),
            ..header.snapshot
        })
    })
    .await
    .map_err(|e| Error::Message(format!("下载任务快照读取中断: {e}")))?
}
