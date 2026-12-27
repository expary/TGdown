//! `SeaORM` Entity for tg_account — TG / Bot 账号管理

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "tg_account")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    /// 账号类型：tg=个人账号 bot=机器人
    pub account_type: String,
    /// 机器人名称或手动设置的本地别名。个人账号显示名来自 tg_account_profile。
    pub name: String,
    /// Telegram api_id（个人账号必填）
    pub api_id: i32,
    /// Telegram api_hash（个人账号必填）
    pub api_hash: String,
    /// Bot Token（机器人必填）
    pub bot_token: String,
    /// 手机号（个人账号）
    pub phone: String,
    /// 会话文件路径（个人账号登录后生成）
    pub session_path: String,
    /// 登录方式：phone / qr / session
    pub login_type: String,
    /// MTProto 应用 ID（默认用 Telegram Desktop 的公开值）
    pub app_id: i32,
    /// MTProto 应用 Hash
    pub app_hash: String,
    /// 状态：0=正常 1=停用
    pub status: String,
    /// 备注
    pub remark: Option<String>,
    /// 最近一次登录时间
    pub last_login_at: Option<DateTime>,
    pub created_at: Option<DateTime>,
    pub updated_at: Option<DateTime>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_one = "super::tg_account_profile::Entity")]
    Profile,
}

impl Related<super::tg_account_profile::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Profile.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
