//! `SeaORM` Entity for tg_bot_chat — 机器人所在群聊/频道

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "tg_bot_chat")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    /// 所属机器人账号 id（tg_account.id）
    pub bot_id: i64,
    /// Telegram 的 chat_id（群组为负数，频道以 -100 开头）
    #[sea_orm(column_type = "BigInteger")]
    pub chat_id: i64,
    /// private / group / supergroup / channel
    pub chat_type: String,
    pub title: String,
    pub username: String,
    /// 机器人是否为该 chat 的管理员：0=否 1=是
    pub is_admin: String,
    /// 管理员权限明细，逗号分隔
    pub admin_rights: String,
    pub member_count: i32,
    pub membership: String,
    pub permission_fresh: i32,
    pub member_count_state: String,
    pub last_sync_at: Option<DateTime>,
    pub created_at: Option<DateTime>,
    pub updated_at: Option<DateTime>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
