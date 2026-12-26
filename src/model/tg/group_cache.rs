//! One committed snapshot per account. Missing rows mean "never synced"; [] is valid.
use super::entity::tg_account;
use crate::model::prelude::*;
use sea_orm::Statement;
use std::collections::HashMap;

pub async fn clear(db: &impl ConnectionTrait, id: i64) -> Result<()> {
    for sql in [
        "DELETE FROM tg_group_avatar WHERE account_id = ?",
        "DELETE FROM tg_group_cache WHERE account_id = ?",
    ] {
        db.execute_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            sql,
            [id.into()],
        ))
        .await?;
    }
    Ok(())
}

pub async fn read(db: &DatabaseConnection, id: i64) -> Result<Option<String>> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "SELECT snapshot FROM tg_group_cache WHERE account_id = ?",
            [id.into()],
        ))
        .await?;
    Ok(row.map(|r| r.try_get("", "snapshot")).transpose()?)
}

pub async fn avatar(
    db: &DatabaseConnection,
    id: i64,
    peer: i64,
) -> Result<Option<(i64, Option<String>)>> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "SELECT photo_id, data_url FROM tg_group_avatar WHERE account_id = ? AND peer_id = ?",
            [id.into(), peer.into()],
        ))
        .await?;
    match row {
        Some(r) => Ok(Some((
            r.try_get("", "photo_id")?,
            r.try_get("", "data_url")?,
        ))),
        None => Ok(None),
    }
}

/// An image fetched before a refresh must not resurrect an old photo or deleted account.
pub async fn save_avatar(
    db: &DatabaseConnection,
    id: i64,
    peer: i64,
    photo: i64,
    url: &str,
) -> Result<bool> {
    let updated = db.execute_raw(Statement::from_sql_and_values(db.get_database_backend(),
        "UPDATE tg_group_avatar SET data_url = ? WHERE account_id = ? AND peer_id = ? AND photo_id = ?",
        [url.into(), id.into(), peer.into(), photo.into()])).await?;
    Ok(updated.rows_affected() > 0)
}

/// Replace the snapshot and prune obsolete images as one transaction. No
/// database connection is held while waiting for Telegram.
pub async fn replace(
    db: &DatabaseConnection,
    id: i64,
    snapshot: &str,
    photos: &HashMap<i64, i64>,
) -> Result<()> {
    let backend = db.get_database_backend();
    let tx = db.begin().await?;
    if tg_account::Entity::find_by_id(id)
        .filter(tg_account::Column::AccountType.eq("tg"))
        .filter(tg_account::Column::Status.eq("0"))
        .one(&tx)
        .await?
        .is_none()
    {
        return Err(Error::not_found("个人账号不存在或已停用"));
    }
    tx.execute_raw(Statement::from_sql_and_values(
        backend,
        "REPLACE INTO tg_group_cache (account_id, snapshot) VALUES (?, ?)",
        [id.into(), snapshot.into()],
    ))
    .await?;
    let rows = tx
        .query_all_raw(Statement::from_sql_and_values(
            backend,
            "SELECT peer_id, photo_id FROM tg_group_avatar WHERE account_id = ?",
            [id.into()],
        ))
        .await?;
    let mut changed = photos.clone();
    for row in rows {
        let peer: i64 = row.try_get("", "peer_id")?;
        let photo: i64 = row.try_get("", "photo_id")?;
        match photos.get(&peer) {
            Some(&current) if current == photo => {
                changed.remove(&peer);
            }
            None => {
                tx.execute_raw(Statement::from_sql_and_values(
                    backend,
                    "DELETE FROM tg_group_avatar WHERE account_id = ? AND peer_id = ?",
                    [id.into(), peer.into()],
                ))
                .await?;
            }
            _ => {}
        }
    }
    for (peer, photo) in changed {
        tx.execute_raw(Statement::from_sql_and_values(
            backend,
            "REPLACE INTO tg_group_avatar (account_id, peer_id, photo_id) VALUES (?, ?, ?)",
            [id.into(), peer.into(), photo.into()],
        ))
        .await?;
    }
    tx.commit().await?;
    Ok(())
}
