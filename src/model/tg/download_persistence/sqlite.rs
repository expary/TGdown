//! SQLite snapshot format v1. A small task stays in the original JSON column.
//! A large task has one header and independently decodable, fixed-size record
//! groups. The header, changed groups and obsolete tail commit together.
use super::{DownloadSnapshot, TgDownloadRecord};
use crate::common::error::{Error, Result};
use crate::model::tg::record_history::RecordHistory;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Seek, Write};
use std::sync::Arc;
use tempfile::{spooled_tempfile, SpooledData, SpooledTempFile};
use tokio::io::{AsyncRead, AsyncReadExt, BufReader};

// Persisted layout. Changing the group size requires a new format version.
const GROUP_SIZE: usize = crate::model::tg::record_history::SQLITE_GROUP;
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

// The preflight is a hint only. It avoids staging unchanged history on hot
// saves. If a large import changes many groups, spool the excess to an
// anonymous file *before* acquiring SQLite's single writer. No second pass
// over the original records is necessary unless the database changed meanwhile.
const STAGING_BYTES: usize = 2 * 1024 * 1024;
const DIGEST_PAGE: usize = 256;
const READ_PAGE: usize = 16;

type Checksum = [u8; 32];

struct StagedPart {
    digest: Checksum,
    staged_len: Option<usize>,
}

struct Encoded {
    header: String,
    parts: Vec<StagedPart>,
    staged: SpooledTempFile,
}

async fn digests(
    db: &impl ConnectionTrait,
    task_id: i64,
    count: usize,
) -> Result<Vec<Option<Checksum>>> {
    let mut existing = vec![None; count];
    for start in (0..count).step_by(DIGEST_PAGE) {
        let end = (start + DIGEST_PAGE).min(count);
        let rows = db
            .query_all_raw(Statement::from_sql_and_values(
                BACKEND,
                "SELECT part_num, digest FROM tg_download_task_part
             WHERE task_id = ? AND part_num >= ? AND part_num < ?",
                [task_id.into(), (start as i64).into(), (end as i64).into()],
            ))
            .await?;
        for row in rows {
            let index: i64 = row.try_get("", "part_num")?;
            existing[index as usize] = row.try_get::<Vec<u8>>("", "digest")?.try_into().ok();
        }
    }
    Ok(existing)
}

fn encode(mut snapshot: DownloadSnapshot, existing: &[Option<Checksum>]) -> Result<Encoded> {
    let mut staged = spooled_tempfile(STAGING_BYTES);
    let record_count = snapshot.records.len();
    if record_count <= GROUP_SIZE {
        return Ok(Encoded {
            header: serde_json::to_string(&snapshot)?,
            parts: Vec::new(),
            staged,
        });
    }
    let mut parts = Vec::with_capacity(record_count.div_ceil(GROUP_SIZE));
    let mut digest = Sha256::new();
    for (index, (rows, cached)) in snapshot.records.sqlite_groups().enumerate() {
        let previous = existing.get(index).copied().flatten();
        let part = if let Some(checksum) = cached.get().copied().filter(|d| Some(*d) == previous) {
            StagedPart {
                digest: checksum,
                staged_len: None,
            }
        } else {
            let payload = serde_json::to_vec(rows)?;
            let checksum = *cached.get_or_init(|| Sha256::digest(&payload).into());
            let staged_len = if previous == Some(checksum) {
                None
            } else {
                staged.write_all(&payload)?;
                Some(payload.len())
            };
            StagedPart {
                digest: checksum,
                staged_len,
            }
        };
        digest.update(part.digest);
        parts.push(part);
    }
    snapshot.records = Arc::default();
    let header = serde_json::to_string(&Header {
        tgdown_sqlite: VERSION,
        record_count,
        records_sha256: hex::encode(digest.finalize()),
        snapshot,
    })?;
    staged.rewind()?;
    Ok(Encoded {
        header,
        parts,
        staged,
    })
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
    let count = snapshot.records.len();
    let hints = if count > GROUP_SIZE {
        digests(db, task_id, count.div_ceil(GROUP_SIZE)).await?
    } else {
        Vec::new()
    };
    let source = snapshot.clone();
    let encoded = tokio::task::spawn_blocking(move || encode(source, &hints))
        .await
        .map_err(|e| Error::Message(format!("下载任务快照编码中断: {e}")))??;
    commit(db, snapshot, encoded).await
}

async fn commit(
    db: &DatabaseConnection,
    snapshot: &DownloadSnapshot,
    encoded: Encoded,
) -> Result<()> {
    let task_id = snapshot.task.task_id;
    let Encoded {
        header,
        parts,
        staged,
    } = encoded;
    let mut input: Box<dyn AsyncRead + Unpin + Send> = match staged.into_inner() {
        SpooledData::InMemory(buffer) => Box::new(buffer),
        SpooledData::OnDisk(file) => Box::new(BufReader::with_capacity(
            256 * 1024,
            tokio::fs::File::from_std(file),
        )),
    };
    // SQLite only admits one writer. Queue competing download snapshots
    // before checking out a connection so reads and controls can still run.
    // Encoding and staging above remain independent across tasks.
    static WRITER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _writer = WRITER.lock().await;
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
    let existing = digests(&tx, task_id, parts.len()).await?;
    for (index, part) in parts.into_iter().enumerate() {
        // Always consume in order, even if another writer already applied this group.
        let payload = if let Some(size) = part.staged_len {
            let mut bytes = vec![0; size];
            input.read_exact(&mut bytes).await?;
            if existing[index] == Some(part.digest) {
                continue;
            }
            bytes
        } else if existing[index] == Some(part.digest) {
            continue;
        } else {
            // A delete, repair or concurrent save invalidated the hint. Recover
            // from this immutable snapshot, never from the cross-save cache.
            let records = snapshot.records.clone();
            tokio::task::spawn_blocking(move || {
                serde_json::to_vec(records.chunk(index, GROUP_SIZE))
            })
            .await
            .map_err(|e| Error::Message(format!("下载任务分段重建中断: {e}")))??
        };
        tx.execute_raw(Statement::from_sql_and_values(
            BACKEND,
            "INSERT INTO tg_download_task_part (task_id, part_num, payload, digest)
             VALUES (?, ?, ?, ?) ON CONFLICT(task_id, part_num) DO UPDATE SET
             payload = excluded.payload, digest = excluded.digest",
            [
                task_id.into(),
                (index as i64).into(),
                payload.into(),
                part.digest.to_vec().into(),
            ],
        ))
        .await?;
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
    let count = header.record_count.div_ceil(GROUP_SIZE);
    let actual: i64 = db
        .query_one_raw(Statement::from_sql_and_values(
            BACKEND,
            "SELECT COUNT(*) AS n FROM tg_download_task_part WHERE task_id = ?",
            [task_id.into()],
        ))
        .await?
        .ok_or_else(|| Error::Message("无法读取下载任务 SQLite 分段数量".into()))?
        .try_get("", "n")?;
    if actual != count as i64 {
        return Err(Error::Message("下载任务 SQLite 分段缺失".into()));
    }
    let mut digest = Sha256::new();
    let mut records = RecordHistory::with_capacity(header.record_count);
    for start in (0..count).step_by(READ_PAGE) {
        let end = (start + READ_PAGE).min(count);
        let rows = db
            .query_all_raw(Statement::from_sql_and_values(
                BACKEND,
                "SELECT part_num, payload FROM tg_download_task_part WHERE task_id = ?
             AND part_num >= ? AND part_num < ? ORDER BY part_num",
                [task_id.into(), (start as i64).into(), (end as i64).into()],
            ))
            .await?;
        if rows.len() != end - start {
            return Err(Error::Message("下载任务 SQLite 分段序号错误".into()));
        }
        (digest, records) = tokio::task::spawn_blocking(move || -> Result<_> {
            for (index, row) in (start..end).zip(rows) {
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
            Ok((digest, records))
        })
        .await
        .map_err(|e| Error::Message(format!("下载任务快照读取中断: {e}")))??;
    }
    if hex::encode(digest.finalize()) != header.records_sha256 {
        return Err(Error::Message("下载任务 SQLite 分段校验失败".into()));
    }
    Ok(DownloadSnapshot {
        records: Arc::new(records),
        ..header.snapshot
    })
}

#[cfg(test)]
mod tests {
    use super::super::{tests::monitor_snapshot, TgDownloadPersistence as Storage};
    use super::*;

    #[tokio::test]
    async fn stale_preflight_hints_cannot_skip_a_repair_or_shift_another_group() {
        let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        Storage::ensure_schema_on(&db).await.unwrap();
        let mut current = monitor_snapshot(99);
        save(&db, &current).await.unwrap();
        let hints = digests(&db, 10, 4).await.unwrap();
        let mut next = current.clone();
        for i in [1, 70, 98] {
            Arc::make_mut(&mut next.records)[i].published_message_ids = vec![1000 + i as i32];
        }
        let staged = encode(next.clone(), &hints).unwrap();
        assert!(!staged.staged.is_rolled());
        assert!(staged.parts[1].staged_len.is_none());
        // Group zero now matches the candidate, group one no longer does.
        let records = Arc::make_mut(&mut current.records);
        records[1] = next.records[1].clone();
        records[40].caption = "changed".into();
        save(&db, &current).await.unwrap();
        commit(&db, &next, staged).await.unwrap();
        assert_eq!(
            Storage::load_one_on(&db, 10).await.unwrap().records,
            next.records
        );
    }

    #[tokio::test]
    async fn rolled_payloads_restore_in_order_and_truncated_staging_rolls_back() {
        let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        Storage::ensure_schema_on(&db).await.unwrap();
        let old = monitor_snapshot(32);
        save(&db, &old).await.unwrap();
        let mut state = monitor_snapshot(1031);
        for (i, r) in Arc::make_mut(&mut state.records).iter_mut().enumerate() {
            r.caption = format!("{i:02100}");
        }
        let mut encoded = encode(state.clone(), &[]).unwrap();
        assert!(encoded.staged.is_rolled());
        encoded.staged.set_len(STAGING_BYTES as u64).unwrap();
        assert!(commit(&db, &state, encoded).await.is_err());
        assert_eq!(
            Storage::load_one_on(&db, 10).await.unwrap().records,
            old.records
        );
        save(&db, &state).await.unwrap();
        let hints = digests(&db, 10, 33).await.unwrap();
        let encoded = encode(state.clone(), &hints).unwrap();
        assert!(encoded.parts.iter().all(|p| p.staged_len.is_none()));
        assert!(!encoded.staged.is_rolled());
        assert_eq!(
            Storage::load_one_on(&db, 10).await.unwrap().records,
            state.records
        );
    }
}
