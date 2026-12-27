use crate::model::prelude::*;
use serde::{Deserialize, Serialize};
use validator::Validate;

/// 群聊/频道列表项
#[derive(Debug, Clone, Serialize, Deserialize, FromQueryResult, Validate)]
pub struct TgBotChatResp {
    #[serde(with = "i64_to_string")]
    pub id: i64,
    #[serde(with = "i64_to_string")]
    pub bot_id: i64,
    /// chat_id 为负数且可能超出 JS 安全范围，序列化为字符串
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

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct TgBotChatSearch {
    pub bot_id: Option<String>,
    pub chat_type: Option<String>,
    pub title: Option<String>,
    pub is_admin: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct TgBotChatDel {
    #[serde(with = "i64_to_string")]
    pub id: i64,
}

/// 触发同步的参数
#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct TgBotSync {
    #[serde(with = "i64_to_string")]
    pub bot_id: i64,
}

/// 添加已加入但不在最近更新中的群组或频道。
#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct TgBotChatAdd {
    #[serde(with = "i64_to_string")]
    pub bot_id: i64,
    #[validate(length(min = 1, max = 100))]
    pub chat: String,
}
