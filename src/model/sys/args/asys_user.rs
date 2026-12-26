use crate::model::prelude::*;

#[derive(Debug, Deserialize, Serialize, Clone, Validate)]
pub struct LoginParams {
    pub username: String,
    pub password: String,
    /// 验证码关闭时前端可能不传或传空字符串，故为可选
    #[serde(default, with = "i64_to_string_opt")]
    pub captchaid: Option<i64>,
    pub client_id: String,
    pub captcha: String,
    pub email: Option<String>,
    pub phone: Option<String>,
}

#[derive(Serialize, Clone, Deserialize, Validate, Debug)]
pub struct ResetPasswordParams {
    pub old_password: String,
    pub new_password: String,
}

#[derive(Serialize, Clone, Deserialize)]
pub struct UserInfoRes {
    pub username: String,
    pub nickname: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub avatar: Option<String>,
    #[serde(with = "i64_to_string")]
    pub did: i64,
    #[serde(with = "i64_to_string")]
    pub rid: i64,
}

#[derive(Serialize, Clone, Deserialize, Debug, Validate)]
pub struct UserAvatarEdit {
    pub avatar: String,
}
