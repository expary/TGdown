//! Page through task keys. Read one header and its parts in the same transaction.
use super::*;
use std::future::Future;

const PAGE_SIZE: usize = 64;

impl TgDownloadPersistence {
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

    pub(crate) async fn load_one(task_id: i64) -> Result<DownloadSnapshot> {
        Self::load_one_on(DB_WRITE().await, task_id).await
    }

    pub(super) async fn load_one_on(
        db: &DatabaseConnection,
        task_id: i64,
    ) -> Result<DownloadSnapshot> {
        let backend = db.get_database_backend();
        let parameter = if backend == DbBackend::Postgres {
            "$1"
        } else {
            "?"
        };
        let tx = db.begin().await?;
        let row = tx
            .query_one_raw(Statement::from_sql_and_values(
                backend,
                format!(
                    "SELECT snapshot_json FROM tg_download_task_state WHERE task_id = {parameter}"
                ),
                [task_id.into()],
            ))
            .await?
            .ok_or_else(|| Error::not_found("下载任务快照不存在"))?;
        let header: String = row.try_get("", "snapshot_json")?;
        drop(row);
        if backend == DbBackend::Sqlite && sqlite::is_segmented(&header) {
            let snapshot = sqlite::read(&tx, task_id, &header).await?;
            tx.commit().await?;
            return Ok(snapshot);
        }
        let bytes = Self::read_json(&tx, task_id, header).await?;
        tx.commit().await?;
        // Large legacy inline snapshots must not block a single-threaded server.
        let snapshot: DownloadSnapshot =
            tokio::task::spawn_blocking(move || serde_json::from_slice(&bytes))
                .await
                .map_err(|e| Error::Message(format!("下载任务快照读取中断: {e}")))??;
        if snapshot.task.task_id != task_id {
            return Err(Error::Message("下载任务编号与快照不匹配".into()));
        }
        Ok(snapshot)
    }

    pub(crate) async fn visit_saved<F: Future<Output = Result<()>>>(
        visit: impl FnMut(DownloadSnapshot) -> F,
    ) -> Result<usize> {
        let db = DB_WRITE().await;
        Self::ensure_schema_on(db).await?;
        Self::visit_on(db, visit).await
    }

    async fn visit_on<F: Future<Output = Result<()>>>(
        db: &DatabaseConnection,
        mut visit: impl FnMut(DownloadSnapshot) -> F,
    ) -> Result<usize> {
        let backend = db.get_database_backend();
        let mut after: Option<i64> = None;
        let mut loaded = 0;
        loop {
            // Only keys are paged. Avoid OFFSET and do not assume IDs start at 1.
            let filter = match (after, backend) {
                (None, _) => "",
                (_, DbBackend::Postgres) => "WHERE task_id > $1",
                _ => "WHERE task_id > ?",
            };
            let rows = db.query_all_raw(Statement::from_sql_and_values(backend,
                format!("SELECT task_id FROM tg_download_task_state {filter} ORDER BY task_id LIMIT {PAGE_SIZE}"),
                after.into_iter().map(sea_orm::Value::from),
            )).await?;
            let len = rows.len();
            for row in rows {
                let task_id = row.try_get("", "task_id")?;
                after = Some(task_id);
                match Self::load_one_on(db, task_id).await {
                    Ok(snapshot) => {
                        visit(snapshot).await?;
                        loaded += 1;
                    }
                    Err(error) => {
                        tracing::error!(task_id, "无法恢复此 TG 任务，已保留原始记录: {error}")
                    }
                }
            }
            if len < PAGE_SIZE {
                return Ok(loaded);
            }
        }
    }

    // Only test assertions materialize every snapshot in one vector.
    #[cfg(test)]
    pub(crate) async fn load_all() -> Result<Vec<DownloadSnapshot>> {
        let db = DB_WRITE().await;
        Self::ensure_schema_on(db).await?;
        Self::load_on(db).await
    }

    #[cfg(test)]
    pub(super) async fn load_on(db: &DatabaseConnection) -> Result<Vec<DownloadSnapshot>> {
        let mut snapshots = Vec::new();
        Self::visit_on(db, |snapshot| {
            snapshots.push(snapshot);
            std::future::ready(Ok(()))
        })
        .await?;
        Ok(snapshots)
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::super::{tests::monitor_snapshot, TgDownloadPersistence as Storage};
    use super::*;

    #[tokio::test]
    async fn pages_include_signed_ids_and_advance_past_invalid_rows_at_boundaries() {
        let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        Storage::ensure_schema_on(&db).await.unwrap();
        let mut expected = vec![];
        let mut snapshot = monitor_snapshot(1);
        let keys = std::iter::once(i64::MIN)
            .chain(-(PAGE_SIZE as i64)..(PAGE_SIZE as i64))
            .chain(std::iter::once(i64::MAX));
        for (index, key) in keys.enumerate() {
            snapshot.task.task_id = key;
            let json = if index == PAGE_SIZE - 1 || index == PAGE_SIZE * 2 - 1 {
                "corrupt".to_string()
            } else {
                expected.push(key);
                serde_json::to_string(&snapshot).unwrap()
            };
            Storage::save_json(&db, key, json).await.unwrap();
        }
        let mut seen = vec![];
        let count = Storage::visit_on(&db, |snapshot| {
            seen.push(snapshot.task.task_id);
            std::future::ready(Ok(()))
        })
        .await
        .unwrap();
        assert_eq!(count, expected.len());
        assert_eq!(seen, expected);
        assert!(Storage::load_one_on(&db, -2).await.is_err());
        assert!(Storage::load_one_on(&db, 500).await.is_err());
    }
}
