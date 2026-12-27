//! Install the chat identity once. Upgrade in small groups so a large chat table
//! doesn't have to fit in memory. No API calls or account credentials are needed.
use crate::model::prelude::*;
use crate::model::tg::entity::tg_bot_chat::{Column as C, Entity};
use sea_orm::Statement;

const INDEX: &str = "uq_tg_bot_chat_owner_chat";

pub(super) async fn upgrade(db: &DatabaseConnection) -> Result<()> {
    let backend = db.get_database_backend();
    let (columns,index) = match backend {
        DbBackend::Sqlite => ("SELECT name FROM pragma_table_info('tg_bot_chat')", format!("SELECT 1 FROM pragma_index_list('tg_bot_chat') WHERE name='{INDEX}' AND [unique]=1")),
        DbBackend::MySql => ("SELECT COLUMN_NAME AS name FROM information_schema.columns WHERE table_schema=DATABASE() AND table_name='tg_bot_chat'", format!("SELECT 1 FROM information_schema.statistics WHERE table_schema=DATABASE() AND table_name='tg_bot_chat' AND index_name='{INDEX}' AND non_unique=0")),
        DbBackend::Postgres => ("SELECT column_name AS name FROM information_schema.columns WHERE table_schema=current_schema() AND table_name='tg_bot_chat'", format!("SELECT 1 FROM pg_indexes WHERE schemaname=current_schema() AND tablename='tg_bot_chat' AND indexname='{INDEX}'")),
        _ => return Err(Error::Message("当前数据库不支持机器人会话表迁移".into())),
    };
    let names = db
        .query_all_raw(Statement::from_string(backend, columns))
        .await?
        .into_iter()
        .map(|row| row.try_get::<String>("", "name"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (name, column) in [
        ("membership", "VARCHAR(16) NOT NULL DEFAULT 'unknown'"),
        ("permission_fresh", "INTEGER NOT NULL DEFAULT 0"),
        (
            "member_count_state",
            "VARCHAR(16) NOT NULL DEFAULT 'unknown'",
        ),
    ] {
        if !names.iter().any(|old| old == name) {
            db.execute_unprepared(&format!(
                "ALTER TABLE tg_bot_chat ADD COLUMN {name} {column}"
            ))
            .await?;
        }
    }
    if db
        .query_one_raw(Statement::from_string(backend, index))
        .await?
        .is_some()
    {
        return Ok(());
    }
    // Old zeroes could be failed lookups. Keep verified nonzero history as stale.
    db.execute_unprepared("UPDATE tg_bot_chat SET member_count_state='stale' WHERE member_count_state='unknown' AND member_count>0").await?;
    loop {
        let pairs = db.query_all_raw(Statement::from_string(backend,
            "SELECT bot_id,chat_id FROM tg_bot_chat GROUP BY bot_id,chat_id HAVING COUNT(*)>1 LIMIT 100")).await?;
        if pairs.is_empty() {
            break;
        }
        let tx = db.begin().await?;
        for pair in pairs {
            let bot: i64 = pair.try_get("", "bot_id")?;
            let chat: i64 = pair.try_get("", "chat_id")?;
            let rows = Entity::find()
                .filter(C::BotId.eq(bot))
                .filter(C::ChatId.eq(chat))
                .all(&tx)
                .await?;
            let Some(verified) = rows
                .iter()
                .max_by_key(|r| (r.last_sync_at, r.updated_at, r.id))
            else {
                continue;
            };
            // Newer discovery can carry a rename without a permission result.
            let newest = rows.iter().max_by_key(|r| (r.updated_at, r.id)).unwrap();
            if newest.id != verified.id {
                let mut kept = verified.clone().into_active_model();
                kept.title = Set(newest.title.clone());
                kept.username = Set(newest.username.clone());
                kept.chat_type = Set(newest.chat_type.clone());
                kept.updated_at = Set(newest.updated_at);
                kept.update(&tx).await?;
            }
            Entity::delete_many()
                .filter(C::BotId.eq(bot))
                .filter(C::ChatId.eq(chat))
                .filter(C::Id.ne(verified.id))
                .exec(&tx)
                .await?;
        }
        tx.commit().await?;
    }
    db.execute_unprepared(&format!(
        "CREATE UNIQUE INDEX {INDEX} ON tg_bot_chat(bot_id,chat_id)"
    ))
    .await?;
    Ok(())
}

#[cfg(all(test, feature = "sqlite"))]
#[tokio::test]
async fn bot_chat_upgrade_keeps_latest_verified_rights_and_latest_name_once() {
    let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
    db.execute_unprepared("CREATE TABLE tg_bot_chat (id BIGINT PRIMARY KEY,bot_id BIGINT,chat_id BIGINT,chat_type TEXT,title TEXT,username TEXT,is_admin TEXT,admin_rights TEXT,member_count INTEGER,last_sync_at TIMESTAMP,created_at TIMESTAMP,updated_at TIMESTAMP)").await.unwrap();
    db.execute_unprepared(
        "INSERT INTO tg_bot_chat VALUES
        (1,1,-5,'group','first','old','1','post_messages',20,'2025-01-01 00:00:00',NULL,NULL),
        (2,1,-5,'group','second','old','0','',32,'2025-01-02 00:00:00',NULL,NULL),
        (3,1,-5,'group','latest','','0','',0,NULL,NULL,'2025-01-03 00:00:00'),
        (4,2,-5,'group','other','','0','',0,NULL,NULL,NULL)",
    )
    .await
    .unwrap();
    for _ in 0..2 {
        super::ensure_schema_on(&db).await.unwrap();
    }
    let rows = Entity::find().order_by_asc(C::Id).all(&db).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, 2);
    assert_eq!(rows[0].title, "latest");
    assert_eq!(rows[0].username, "");
    assert_eq!(rows[0].member_count, 32);
    assert_eq!(rows[0].member_count_state, "stale");
    assert_eq!(rows[0].is_admin, "0");
    assert_eq!(rows[1].bot_id, 2);
    assert!(db
        .execute_unprepared("UPDATE tg_bot_chat SET bot_id=1 WHERE id=4")
        .await
        .is_err());
}
