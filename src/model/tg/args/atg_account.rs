use crate::model::prelude::*;
use serde::{Deserialize, Serialize};
use validator::Validate;

/// 账号列表项（返回给前端，id 序列化为字符串避免 JS 精度丢失）
#[derive(Debug, Clone, Serialize, Deserialize, FromQueryResult, Validate)]
pub struct TgAccountResp {
    #[serde(with = "i64_to_string")]
    pub id: i64,
    pub account_type: String,
    pub name: String,
    #[serde(default)]
    pub display_name: Option<String>,
    /// Optional, manually assigned alias. Never a generated login placeholder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_name: Option<String>,
    pub api_id: i32,
    /// api_hash 仅回显掩码，避免泄露
    pub api_hash: String,
    /// bot_token 仅回显掩码，避免泄露
    pub bot_token: String,
    pub phone: String,
    pub session_path: String,
    pub status: String,
    pub remark: Option<String>,
    pub last_login_at: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct TgAccountAdd {
    /// tg=个人账号 bot=机器人
    #[validate(length(min = 1, max = 16))]
    pub account_type: String,
    #[serde(default)]
    #[validate(length(max = 64))]
    pub name: String,
    /// 个人账号已不再需要（凭据移至全局设置），保留兼容旧数据
    #[serde(default)]
    #[validate(range(min = 0))]
    pub api_id: i32,
    #[serde(default)]
    #[validate(length(max = 128))]
    pub api_hash: String,
    /// 机器人账号必填
    #[serde(default)]
    #[validate(length(max = 256))]
    pub bot_token: String,
    #[serde(default)]
    #[validate(length(max = 32))]
    pub phone: String,
    #[serde(default)]
    #[validate(length(max = 255))]
    pub remark: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct TgAccountEdit {
    #[serde(with = "i64_to_string")]
    pub id: i64,
    #[validate(length(min = 1, max = 64))]
    pub name: String,
    #[serde(default)]
    #[validate(range(min = 0))]
    pub api_id: Option<i32>,
    #[serde(default)]
    #[validate(length(max = 128))]
    pub api_hash: Option<String>,
    #[serde(default)]
    #[validate(length(max = 256))]
    pub bot_token: Option<String>,
    #[serde(default)]
    #[validate(length(max = 32))]
    pub phone: Option<String>,
    #[serde(default)]
    #[validate(length(max = 8))]
    pub status: Option<String>,
    #[validate(length(max = 255))]
    pub remark: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct TgAccountDel {
    #[serde(with = "i64_to_string")]
    pub id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct TgAccountSearch {
    pub account_type: Option<String>,
    pub name: Option<String>,
    pub status: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::TgAccountEdit;

    #[test]
    fn edit_payload_accepts_partial_profile_fields() {
        let edit: TgAccountEdit = serde_json::from_str(
            r#"{"id":"7539461212472251392","name":"更新账号名","remark":"备注"}"#,
        )
        .expect("partial account edits should deserialize");

        assert_eq!(edit.name, "更新账号名");
        assert_eq!(edit.api_id, None);
        assert_eq!(edit.api_hash, None);
        assert_eq!(edit.phone, None);
    }
}
