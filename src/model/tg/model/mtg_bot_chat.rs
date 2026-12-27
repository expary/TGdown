use crate::model::prelude::*;
pub use crate::model::tg::args::atg_bot_chat::*;
pub use crate::model::tg::entity::tg_bot_chat::{self, ActiveModel, Model as TgBotChatModel};
use chrono::Local;
use sea_orm::sea_query::OnConflict;
use tg_bot_chat::Column as C;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChatInfo {
    pub chat_id: i64,
    pub chat_type: String,
    pub title: String,
    pub username: String,
}

#[derive(Debug, Clone)]
pub(crate) enum Verification {
    Discovered,
    Unavailable,
    Left,
    Member {
        admin: bool,
        rights: String,
        count: Option<i32>,
    },
}

/// The first SQLite statement must be a write so a reader cannot upgrade a
/// stale snapshot after a concurrent owner deletion. Other databases can lock
/// only the account row. No transaction survives a Telegram request.
pub(super) async fn lock_owner(tx: &DatabaseTransaction, id: i64, bot_only: bool) -> Result<()> {
    use crate::model::tg::entity::tg_account::{Column, Entity};
    let sqlite = tx.get_database_backend() == DbBackend::Sqlite;
    if sqlite {
        tx.execute_raw(sea_orm::Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE tg_account SET id=id WHERE id=?",
            [id.into()],
        ))
        .await?;
    }
    let mut query = Entity::find_by_id(id).select_only().column(Column::Id);
    if bot_only {
        query = query.filter(Column::AccountType.eq("bot"));
    }
    if !sqlite {
        query = query.lock_exclusive();
    }
    if query.into_tuple::<i64>().one(tx).await?.is_none() {
        return Err(Error::not_found(if bot_only {
            "机器人已删除或账号类型已更改，已停止同步"
        } else {
            "账号不存在"
        }));
    }
    Ok(())
}

impl From<TgBotChatModel> for ChatInfo {
    fn from(row: TgBotChatModel) -> Self {
        Self {
            chat_id: row.chat_id,
            chat_type: row.chat_type,
            title: row.title,
            username: row.username,
        }
    }
}

impl TgBotChatModel {
    pub(crate) async fn for_bot_on(db: &DatabaseConnection, bot_id: i64) -> Result<Vec<Self>> {
        Ok(tg_bot_chat::Entity::find()
            .filter(tg_bot_chat::Column::BotId.eq(bot_id))
            .all(db)
            .await?)
    }

    pub async fn exists_for_bot(bot_id: i64, chat_id: i64) -> Result<bool> {
        let db = DB_WRITE().await;
        Ok(tg_bot_chat::Entity::find()
            .filter(tg_bot_chat::Column::BotId.eq(bot_id))
            .filter(tg_bot_chat::Column::ChatId.eq(chat_id))
            .one(db)
            .await?
            .is_some())
    }

    /// 分页查询某个机器人的会话列表
    pub async fn list(
        arg: PageParams,
        search: TgBotChatSearch,
    ) -> Result<ListData<TgBotChatChatRow>> {
        let (page_num, page_per_size) = super::pagination(&arg)?;
        let bot_id = search.bot_id.as_deref().map(parse_bot_id).transpose()?;
        let db = DB_WRITE().await;
        let mut rmodel = tg_bot_chat::Entity::find();
        if let Some(id) = bot_id {
            rmodel = rmodel.filter(tg_bot_chat::Column::BotId.eq(id));
        }
        if let Some(t) = search.chat_type.as_deref() {
            if !t.is_empty() {
                rmodel = rmodel.filter(tg_bot_chat::Column::ChatType.eq(t));
            }
        }
        if let Some(title) = search.title.as_deref() {
            if !title.is_empty() {
                rmodel = rmodel.filter(tg_bot_chat::Column::Title.contains(title));
            }
        }
        if let Some(a) = search.is_admin.as_deref() {
            if !a.is_empty() {
                rmodel = rmodel.filter(tg_bot_chat::Column::IsAdmin.eq(a));
            }
        }

        let total = rmodel.clone().count(db).await?;
        let paginator = rmodel
            .order_by_desc(tg_bot_chat::Column::IsAdmin)
            .order_by_desc(tg_bot_chat::Column::Id)
            .paginate(db, page_per_size);
        let total_pages = total.div_ceil(page_per_size);
        let list: Vec<TgBotChatChatRow> = paginator
            .fetch_page(page_num - 1)
            .await?
            .into_iter()
            .map(|m| TgBotChatChatRow {
                id: m.id,
                bot_id: m.bot_id,
                chat_id: m.chat_id,
                chat_type: m.chat_type,
                title: m.title,
                username: m.username,
                is_admin: m.is_admin,
                admin_rights: m.admin_rights,
                member_count: m.member_count,
                membership: m.membership,
                permission_fresh: m.permission_fresh,
                member_count_state: m.member_count_state,
                last_sync_at: m.last_sync_at,
            })
            .collect();

        Ok(ListData {
            list,
            total,
            total_pages,
            page_num,
        })
    }

    /// Persist the whole update page before issuing a higher offset. Successful
    /// discovery never resets a previous verification, including a departure.
    pub(crate) async fn save_page(
        db: &DatabaseConnection,
        bot_id: i64,
        chats: &[ChatInfo],
    ) -> Result<()> {
        let tx = db.begin().await?;
        lock_owner(&tx, bot_id, true).await?;
        for chat in chats {
            Self::write(&tx, bot_id, chat, Verification::Discovered).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn verify_on(
        db: &DatabaseConnection,
        bot_id: i64,
        chat: &ChatInfo,
        result: Verification,
    ) -> Result<()> {
        let tx = db.begin().await?;
        lock_owner(&tx, bot_id, true).await?;
        Self::write(&tx, bot_id, chat, result).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn write(
        tx: &DatabaseTransaction,
        bot_id: i64,
        chat: &ChatInfo,
        verification: Verification,
    ) -> Result<()> {
        let now = Local::now().naive_local();
        let mut columns = vec![C::ChatType, C::Title, C::Username, C::UpdatedAt];
        let discovered = matches!(verification, Verification::Discovered);
        let (status, admin, rights, count) = match verification {
            Verification::Member {
                admin,
                rights,
                count,
            } => ("member", admin, rights, count),
            Verification::Left => ("left", false, String::new(), None),
            Verification::Discovered | Verification::Unavailable => {
                ("unknown", false, String::new(), None)
            }
        };
        let checked = status != "unknown";
        if checked {
            columns.extend([C::IsAdmin, C::AdminRights, C::Membership, C::LastSyncAt]);
        }
        let count_state = if discovered {
            "unknown"
        } else {
            columns.extend([C::PermissionFresh, C::MemberCountState]);
            if count.is_some() {
                columns.push(C::MemberCount);
                "fresh"
            } else if tg_bot_chat::Entity::find()
                .select_only()
                .column(C::MemberCountState)
                .filter(C::BotId.eq(bot_id))
                .filter(C::ChatId.eq(chat.chat_id))
                .into_tuple::<String>()
                .one(tx)
                .await?
                .is_some_and(|s| s != "unknown")
            {
                "stale"
            } else {
                "unknown"
            }
        };
        let row = ActiveModel {
            id: Set(GID().await),
            bot_id: Set(bot_id),
            chat_id: Set(chat.chat_id),
            chat_type: Set(chat.chat_type.clone()),
            title: Set(chat.title.clone()),
            username: Set(chat.username.clone()),
            is_admin: Set(if admin { "1" } else { "0" }.into()),
            admin_rights: Set(rights),
            membership: Set(status.into()),
            permission_fresh: Set(i32::from(checked)),
            member_count: Set(count.unwrap_or_default()),
            member_count_state: Set(count_state.into()),
            last_sync_at: Set(checked.then_some(now)),
            created_at: Set(Some(now)),
            updated_at: Set(Some(now)),
        };
        tg_bot_chat::Entity::insert(row)
            .on_conflict(
                OnConflict::columns([C::BotId, C::ChatId])
                    .update_columns(columns)
                    .to_owned(),
            )
            .exec_without_returning(tx)
            .await?;
        Ok(())
    }

    // Preview targets may have been configured manually, without discovery.
    // A known departure is authoritative even after a later failed refresh.
    pub(crate) async fn ensure_target(
        db: &DatabaseConnection,
        bot_id: i64,
        chat_id: i64,
    ) -> Result<()> {
        if tg_bot_chat::Entity::find()
            .filter(C::BotId.eq(bot_id))
            .filter(C::ChatId.eq(chat_id))
            .filter(C::Membership.eq("left"))
            .one(db)
            .await?
            .is_some()
        {
            return Err(Error::bad_request(
                "机器人已离开目标群组或频道，请重新加入并同步后再创建任务",
            ));
        }
        Ok(())
    }

    /// 删除会话记录
    pub async fn del(arg: TgBotChatDel) -> Result<String> {
        let db = DB_WRITE().await;
        let r = tg_bot_chat::Entity::delete_by_id(arg.id).exec(db).await?;
        if r.rows_affected > 0 {
            Ok("Success".to_string())
        } else {
            Err("delete failed".into())
        }
    }
}

/// 列表返回行（与 Resp 结构一致，独立命名避免与 args 中的类型冲突）
#[derive(Debug, Clone, sea_orm::FromQueryResult, serde::Serialize)]
pub struct TgBotChatChatRow {
    #[sea_orm(select_as = "i64")]
    #[serde(with = "i64_to_string")]
    pub id: i64,
    #[sea_orm(select_as = "i64")]
    #[serde(with = "i64_to_string")]
    pub bot_id: i64,
    #[sea_orm(select_as = "i64")]
    #[serde(with = "i64_to_string")]
    pub chat_id: i64,
    pub chat_type: String,
    pub title: String,
    pub username: String,
    pub is_admin: String,
    pub admin_rights: String,
    pub member_count: i32,
    pub membership: String,
    pub permission_fresh: i32,
    pub member_count_state: String,
    pub last_sync_at: Option<DateTime>,
}

fn parse_bot_id(value: &str) -> Result<i64> {
    value
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| Error::bad_request("机器人编号无效"))
}
#[cfg(test)]
mod tests {
    #[test]
    fn invalid_bot_filter_is_not_treated_as_all_bots() {
        assert_eq!(
            super::parse_bot_id("7539461212472251392").unwrap(),
            7539461212472251392
        );
        for id in ["", "0", "-1", "abc", "10000000000000000000"] {
            assert!(super::parse_bot_id(id).is_err());
        }
    }
}
