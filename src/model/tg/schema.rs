use crate::common::error::Result;
use crate::db::DB_WRITE;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Statement};

mod bot_chats;

/// Create the core Telegram tables that are not part of the legacy system
/// migration set. The statements are idempotent so older installs can be
/// upgraded safely during startup.
pub async fn ensure_schema() -> Result<()> {
    let db = DB_WRITE().await;
    super::model::mtg_vaultdash_api::TgVaultDashApiModel::ensure_table_on(db).await?;
    ensure_schema_on(db).await?;
    if db.get_database_backend() == DbBackend::Sqlite {
        super::model::mtg_download_template::TgDownloadTemplateModel::ensure_table_on(db).await?;
        super::model::mtg_keyword_library::TgKeywordLibraryModel::ensure_table_on(db).await?;
    }
    Ok(())
}

pub(crate) async fn ensure_schema_on(db: &DatabaseConnection) -> Result<()> {
    for statement in [
        "CREATE TABLE IF NOT EXISTS tg_account (\
            id BIGINT NOT NULL PRIMARY KEY, \
            account_type VARCHAR(16) NOT NULL, \
            name VARCHAR(64) NOT NULL, \
            api_id INTEGER NOT NULL, \
            api_hash VARCHAR(128) NOT NULL, \
            bot_token VARCHAR(256) NOT NULL, \
            phone VARCHAR(32) NOT NULL, \
            session_path VARCHAR(1024) NOT NULL, \
            login_type VARCHAR(32) NOT NULL, \
            app_id INTEGER NOT NULL, \
            app_hash VARCHAR(128) NOT NULL, \
            status VARCHAR(8) NOT NULL, \
            remark TEXT, \
            last_login_at TIMESTAMP NULL, \
            created_at TIMESTAMP NULL, \
            updated_at TIMESTAMP NULL\
        )",
        "CREATE TABLE IF NOT EXISTS tg_account_profile (\
            account_id BIGINT NOT NULL PRIMARY KEY, \
            user_id BIGINT NOT NULL, \
            display_name VARCHAR(255) NOT NULL\
        )",
        "CREATE TABLE IF NOT EXISTS tg_group_cache (\
            account_id BIGINT NOT NULL PRIMARY KEY, \
            snapshot MEDIUMTEXT NOT NULL\
        )",
        "CREATE TABLE IF NOT EXISTS tg_group_avatar (\
            account_id BIGINT NOT NULL, \
            peer_id BIGINT NOT NULL, \
            photo_id BIGINT NOT NULL, \
            data_url MEDIUMTEXT, \
            PRIMARY KEY (account_id, peer_id)\
        )",
        "CREATE TABLE IF NOT EXISTS tg_app_config (\
            id BIGINT NOT NULL PRIMARY KEY, \
            app_id INTEGER NOT NULL, \
            app_hash VARCHAR(128) NOT NULL, \
            remark TEXT, \
            created_at TIMESTAMP NULL, \
            updated_at TIMESTAMP NULL\
        )",
        "CREATE TABLE IF NOT EXISTS tg_bot_chat (\
            id BIGINT NOT NULL PRIMARY KEY, \
            bot_id BIGINT NOT NULL, \
            chat_id BIGINT NOT NULL, \
            chat_type VARCHAR(32) NOT NULL, \
            title VARCHAR(255) NOT NULL, \
            username VARCHAR(255) NOT NULL, \
            is_admin VARCHAR(8) NOT NULL, \
            admin_rights TEXT NOT NULL, \
            member_count INTEGER NOT NULL, \
            membership VARCHAR(16) NOT NULL DEFAULT 'unknown', \
            permission_fresh INTEGER NOT NULL DEFAULT 0, \
            member_count_state VARCHAR(16) NOT NULL DEFAULT 'unknown', \
            last_sync_at TIMESTAMP NULL, \
            created_at TIMESTAMP NULL, \
            updated_at TIMESTAMP NULL\
        )",
        "CREATE TABLE IF NOT EXISTS tg_proxy_config (\
            id BIGINT NOT NULL PRIMARY KEY, \
            enable VARCHAR(8) NOT NULL, \
            proxy_type VARCHAR(32) NOT NULL, \
            host VARCHAR(255) NOT NULL, \
            port INTEGER NOT NULL, \
            username VARCHAR(255) NOT NULL, \
            password VARCHAR(512) NOT NULL, \
            remark TEXT, \
            last_check_at TIMESTAMP NULL, \
            last_check_ok VARCHAR(8) NOT NULL, \
            last_latency INTEGER NOT NULL, \
            last_error TEXT, \
            created_at TIMESTAMP NULL, \
            updated_at TIMESTAMP NULL\
        )",
    ] {
        db.execute_unprepared(&datetime_schema_sql(db.get_database_backend(), statement))
            .await?;
    }
    for table in [
        "tg_account",
        "tg_app_config",
        "tg_bot_chat",
        "tg_proxy_config",
    ] {
        ensure_mysql_datetime_columns(db, table).await?;
    }
    bot_chats::upgrade(db).await?;
    super::model::mtg_account::TgAccountModel::remove_legacy_names(db).await
}

pub(crate) fn datetime_schema_sql(backend: DbBackend, sql: &str) -> String {
    if backend == DbBackend::MySql {
        sql.replace("TIMESTAMP", "DATETIME")
    } else {
        sql.to_owned()
    }
}

/// NaiveDateTime maps to MySQL DATETIME. Upgrade the nullable time columns
/// created by earlier Telegram schemas while retaining their values and precision.
pub(crate) async fn ensure_mysql_datetime_columns(
    db: &DatabaseConnection,
    table: &str,
) -> Result<()> {
    if db.get_database_backend() != DbBackend::MySql {
        return Ok(());
    }
    // Table names are internal constants, never request parameters.
    assert!(matches!(
        table,
        "tg_account"
            | "tg_app_config"
            | "tg_bot_chat"
            | "tg_proxy_config"
            | "tg_download_template"
            | "tg_download_keyword_library"
    ));
    let columns = db.query_all_raw(Statement::from_sql_and_values(
        DbBackend::MySql,
        "SELECT COLUMN_NAME AS name, COLUMN_TYPE AS column_type FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = ? AND data_type = 'timestamp'",
        [table.into()],
    )).await?;
    for column in columns {
        let name: String = column.try_get("", "name")?;
        if !matches!(
            name.as_str(),
            "created_at" | "updated_at" | "last_login_at" | "last_sync_at" | "last_check_at"
        ) {
            continue;
        }
        let column_type: String = column.try_get("", "column_type")?;
        let column_type = column_type.replacen("timestamp", "DATETIME", 1);
        db.execute_unprepared(&format!(
            "ALTER TABLE `{table}` MODIFY COLUMN `{name}` {column_type} NULL DEFAULT NULL"
        ))
        .await?;
    }
    Ok(())
}
