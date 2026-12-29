use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement, TransactionTrait};

/// Keep the emptiness check and all base schema / seed writes on one connection.
/// Existing databases, including incomplete ones, must never be reseeded.
pub(super) async fn bootstrap(db: &DatabaseConnection) -> Result<(), DbErr> {
    let tx = db.begin().await?;
    let existing = tx
        .query_one_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT 1 FROM sqlite_master WHERE name NOT GLOB 'sqlite_*' LIMIT 1",
        ))
        .await?;
    if existing.is_none() {
        tx.execute_unprepared(include_str!("../../qiluo_sqlite.sql"))
            .await?;
    }
    tx.commit().await
}

/// Older installations may have historical session rows and no lookup indexes.
/// Only index tables that exist. Never seed a partial or externally managed database.
pub(crate) async fn ensure_auth_indexes(db: &DatabaseConnection) -> Result<(), DbErr> {
    if db.get_database_backend() != DbBackend::Sqlite {
        return Ok(());
    }
    for (table, ddl) in [
        ("sys_white_jwt", "CREATE INDEX IF NOT EXISTS idx_session_token_user ON sys_white_jwt(token_id, uid, deleted_at)"),
        ("sys_role_api", "CREATE INDEX IF NOT EXISTS idx_role_endpoint ON sys_role_api(role_id, api, method)"),
    ] {
        let exists = db.query_one_raw(Statement::from_sql_and_values(DbBackend::Sqlite,
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", [table.into()])).await?;
        if exists.is_some() {
            db.execute_unprepared(ddl).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tg::{
        entity::tg_download_template, model::mtg_download_template::TgDownloadTemplateModel,
    };
    use sea_orm::{Database, EntityTrait};

    // Both sessions must use the same SQLite implementation for open, step
    // and unlock_notify. A contended shared cache exercises that callback.
    #[tokio::test]
    async fn sqlite_shared_cache_writer_wakes_after_commit() {
        use sea_orm::sqlx::{sqlite::SqlitePoolOptions, Executor};
        use tokio::time::{sleep, timeout, Duration};
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        pool.execute("CREATE TABLE items (n INTEGER)")
            .await
            .unwrap();
        let mut first = pool.begin().await.unwrap();
        first.execute("INSERT INTO items VALUES (1)").await.unwrap();
        let mut second = pool.acquire().await.unwrap();
        let mut blocked = second.execute("INSERT INTO items VALUES (2)");
        tokio::select! {
            unexpected = &mut blocked => panic!("second writer did not wait: {unexpected:?}"),
            _ = sleep(Duration::from_millis(25)) => (),
        }
        first.commit().await.unwrap();
        timeout(Duration::from_secs(3), blocked)
            .await
            .unwrap()
            .unwrap();
        let count: i64 = sea_orm::sqlx::query_scalar("SELECT COUNT(*) FROM items")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 2);
    }

    #[tokio::test]
    async fn auth_indexes_are_repeatable_and_skip_missing_tables() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        db.execute_unprepared(
            "CREATE TABLE sys_white_jwt (token_id INTEGER, uid INTEGER, deleted_at TEXT)",
        )
        .await
        .unwrap();
        ensure_auth_indexes(&db).await.unwrap();
        ensure_auth_indexes(&db).await.unwrap();
        let rows = db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT name FROM sqlite_master WHERE type = 'index'",
            ))
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].try_get::<String>("", "name").unwrap(),
            "idx_session_token_user"
        );
    }

    #[tokio::test]
    async fn first_start_seeds_once_and_keeps_edits() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        bootstrap(&db).await.unwrap();
        let deleted = db.execute_unprepared("DELETE FROM sys_user").await.unwrap();
        assert!(deleted.rows_affected() > 0);
        bootstrap(&db).await.unwrap();
        let deleted = db.execute_unprepared("DELETE FROM sys_user").await.unwrap();
        assert_eq!(deleted.rows_affected(), 0);
    }

    #[tokio::test]
    async fn existing_schema_is_not_reseeded_and_templates_round_trip() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        TgDownloadTemplateModel::ensure_table_on(&db).await.unwrap();
        db.execute_unprepared(
            "INSERT INTO tg_download_template (id, name, initial_limit, download_order, \
             media_types, caption_keywords, created_at) VALUES \
             (7467808818831725569, '测试', 10, 'desc', 'image', '', '2026-01-02 03:04:05')",
        )
        .await
        .unwrap();
        bootstrap(&db).await.unwrap();
        TgDownloadTemplateModel::ensure_table_on(&db).await.unwrap();
        let row = tg_download_template::Entity::find_by_id(7467808818831725569_i64)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.name, "测试");
        assert_eq!(row.rules_json, "{}");
        assert!(row.created_at.is_some());
        assert!(db
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT 1 FROM sqlite_master WHERE name = 'sys_user'"
            ))
            .await
            .unwrap()
            .is_none());
    }
}
