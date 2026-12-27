use crate::common::error::{Error, Result};
use serde_json::Value;
use std::time::Duration;

/// Telegram Bot API 客户端，用于查询机器人身份与所在会话
pub struct BotApiClient {
    http: reqwest::Client,
    token: String,
    #[cfg(test)]
    fixture_url: Option<String>,
}

use crate::model::tg::model::mtg_bot_chat::{ChatInfo, Verification};

pub(super) struct UpdatePage {
    pub chats: Vec<ChatInfo>,
    pub next: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct BotInfo {
    pub id: i64,
    pub username: String,
    pub first_name: String,
}

impl BotApiClient {
    pub fn new(token: &str) -> Self {
        Self::with_proxy(token, None).unwrap_or_else(|_| Self {
            http: reqwest::Client::new(),
            token: token.to_string(),
            #[cfg(test)]
            fixture_url: None,
        })
    }

    pub fn with_proxy(token: &str, proxy_url: Option<&str>) -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none());
        if let Some(proxy_url) = proxy_url {
            let normalized = proxy_url
                .replace("socks5h://", "socks5://")
                .replace("socks://", "socks5://");
            let proxy = reqwest::Proxy::all(normalized)
                .map_err(|error| Error::Message(format!("代理地址无效: {error}")))?;
            builder = builder.proxy(proxy);
        }
        let http = builder
            .build()
            .map_err(|error| Error::Message(format!("创建 Telegram API 客户端失败: {error}")))?;
        Ok(Self {
            http,
            token: token.to_string(),
            #[cfg(test)]
            fixture_url: None,
        })
    }

    #[cfg(test)]
    pub(super) fn fixture(base: String) -> Self {
        let mut client = Self::new("offline");
        client.fixture_url = Some(base);
        client
    }

    fn url(&self, method: &str) -> String {
        #[cfg(test)]
        if let Some(base) = &self.fixture_url {
            return format!("{base}/{method}");
        }
        format!("https://api.telegram.org/bot{}/{}", self.token, method)
    }

    /// 校验 Token 并返回机器人用户名
    pub async fn get_me(&self) -> Result<String> {
        Ok(self.get_me_info().await?.username)
    }

    pub async fn get_me_info(&self) -> Result<BotInfo> {
        let v = self.call("getMe", None).await?;
        let user = &v["result"];
        let id = user["id"]
            .as_i64()
            .ok_or_else(|| Error::Message("无法获取机器人 ID".into()))?;
        Ok(BotInfo {
            id,
            username: user["username"].as_str().unwrap_or_default().to_string(),
            first_name: user["first_name"].as_str().unwrap_or_default().to_string(),
        })
    }

    /// 调用 Bot API 并检查 ok 字段
    async fn call(&self, method: &str, body: Option<Value>) -> Result<Value> {
        let mut req = self.http.post(self.url(method));
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| Error::Message(format!("请求 {method} 失败: {}", e.without_url())))?;

        let status = resp.status();
        let text = resp.text().await.map_err(|error| {
            Error::Message(format!("读取 {method} 响应失败: {}", error.without_url()))
        })?;
        let v: Value = serde_json::from_str(&text).map_err(|error| {
            Error::Message(format!("Bot API {method} 返回了无效 JSON: {error}"))
        })?;

        if !status.is_success() {
            let desc = v
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("未知错误")
                .replace(&self.token, "[已隐藏]");
            return Err(Error::Message(format!(
                "Bot API {method} 失败 (HTTP {status}): {desc}"
            )));
        }
        if v.get("ok").and_then(Value::as_bool) != Some(true) {
            let desc = v
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("未知错误")
                .replace(&self.token, "[已隐藏]");
            return Err(Error::Message(format!("Bot API {method} 返回失败: {desc}")));
        }
        Ok(v)
    }

    pub(super) async fn ensure_polling(&self) -> Result<()> {
        let webhook = self.call("getWebhookInfo", None).await?;
        if webhook["result"]["url"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
        {
            return Err(Error::Message("机器人已配置 Webhook，Telegram 不允许同时使用 getUpdates，请先关闭 Webhook 再同步会话".into()));
        }
        Ok(())
    }

    pub(super) async fn update_page(&self, offset: Option<i64>) -> Result<UpdatePage> {
        let mut body = serde_json::json!({
            "limit": 100, "timeout": 0,
            "allowed_updates": ["message", "edited_message", "channel_post", "edited_channel_post", "my_chat_member", "chat_member", "chat_join_request"]
        });
        if let Some(value) = offset {
            body["offset"] = value.into();
        }
        let response = self.call("getUpdates", Some(body)).await?;
        let page = response["result"]
            .as_array()
            .filter(|page| page.len() <= 100)
            .ok_or_else(|| Error::Message("机器人更新列表格式异常，已停止翻页".into()))?;
        let mut next = offset;
        for item in page {
            let id = item["update_id"]
                .as_i64()
                .filter(|id| *id >= next.unwrap_or(0) && *id < i64::MAX)
                .ok_or_else(|| Error::Message("机器人更新序号不连续或无效，已停止翻页".into()))?;
            next = Some(id + 1);
        }
        Ok(UpdatePage {
            chats: Self::parse_chats(&response),
            next: if page.len() < 100 { None } else { next },
        })
    }

    fn parse_chats(v: &Value) -> Vec<ChatInfo> {
        let mut positions = std::collections::HashMap::new();
        let mut out = Vec::new();

        for upd in v["result"].as_array().into_iter().flatten() {
            let chat = upd
                .pointer("/message/chat")
                .or_else(|| upd.pointer("/edited_message/chat"))
                .or_else(|| upd.pointer("/channel_post/chat"))
                .or_else(|| upd.pointer("/edited_channel_post/chat"))
                .or_else(|| upd.pointer("/my_chat_member/chat"))
                .or_else(|| upd.pointer("/chat_member/chat"))
                .or_else(|| upd.pointer("/chat_join_request/chat"));

            let chat = match chat {
                Some(c) => c,
                None => continue,
            };
            let chat_id = chat["id"].as_i64().unwrap_or(0);
            let kind = chat["type"].as_str().unwrap_or_default();
            if chat_id == 0 || !matches!(kind, "private" | "group" | "supergroup" | "channel") {
                continue;
            }
            let item = ChatInfo {
                chat_id,
                chat_type: chat["type"].as_str().unwrap_or("").to_string(),
                title: chat["title"]
                    .as_str()
                    .or_else(|| chat["first_name"].as_str())
                    .unwrap_or("")
                    .to_string(),
                username: chat["username"].as_str().unwrap_or("").to_string(),
            };
            if item.title.trim().is_empty() {
                continue;
            }
            if let Some(&position) = positions.get(&chat_id) {
                // A missing optional username means that it was removed.
                out[position] = item;
            } else {
                positions.insert(chat_id, out.len());
                out.push(item);
            }
        }
        out
    }

    /// Resolve a known group/channel even when its join update has expired.
    pub(super) async fn get_chat(&self, reference: &str) -> Result<ChatInfo> {
        let chat_id = chat_reference(reference)?;
        let response = self
            .call("getChat", Some(serde_json::json!({ "chat_id": chat_id })))
            .await?;
        let chat = &response["result"];
        let chat_id = chat["id"]
            .as_i64()
            .ok_or_else(|| Error::Message("Telegram 返回的会话 ID 无效".into()))?;
        let chat_type = chat["type"].as_str().unwrap_or_default();
        if !matches!(chat_type, "group" | "supergroup" | "channel") {
            return Err(Error::bad_request("只支持添加群组或频道"));
        }
        Ok(ChatInfo {
            chat_id,
            chat_type: chat_type.to_string(),
            title: chat["title"].as_str().unwrap_or_default().to_string(),
            username: chat["username"].as_str().unwrap_or_default().to_string(),
        })
    }

    /// 查询机器人在指定 chat 中的身份与管理员权限
    pub(super) async fn get_chat_member(&self, chat_id: i64, bot_id: i64) -> Result<Verification> {
        let v = self
            .call(
                "getChatMember",
                Some(serde_json::json!({
                    "chat_id": chat_id,
                    "user_id": bot_id
                })),
            )
            .await?;

        let status = v["result"]["status"].as_str().unwrap_or("").to_string();
        match status.as_str() {
            "left" | "kicked" => return Ok(Verification::Left),
            "restricted" if v["result"]["is_member"] == false => return Ok(Verification::Left),
            "restricted" if v["result"]["is_member"] == true => (),
            "member" | "administrator" | "creator" => (),
            _ => return Err(Error::Message("Telegram 返回的成员状态无效".into())),
        }
        let is_admin = matches!(status.as_str(), "creator" | "administrator");

        let rights = if is_admin {
            let r = &v["result"];
            let mut rights = Vec::new();
            for key in [
                "can_post_messages",
                "can_edit_messages",
                "can_delete_messages",
                "can_invite_users",
                "can_restrict_members",
                "can_promote_members",
                "can_change_info",
                "can_pin_messages",
                "can_manage_chat",
                "can_manage_topics",
                "can_manage_video_chats",
                "can_post_stories",
                "can_edit_stories",
                "can_delete_stories",
                "can_manage_direct_messages",
            ] {
                if r[key].as_bool() == Some(true) {
                    rights.push(key.trim_start_matches("can_").to_string());
                }
            }
            rights.join(",")
        } else {
            String::new()
        };

        let count = self.get_chat_member_count(chat_id).await.ok();
        Ok(Verification::Member {
            admin: is_admin,
            rights,
            count,
        })
    }

    async fn get_chat_member_count(&self, chat_id: i64) -> Result<i32> {
        let value = self
            .call(
                "getChatMemberCount",
                Some(serde_json::json!({ "chat_id": chat_id })),
            )
            .await?;
        value["result"]
            .as_i64()
            .and_then(|count| i32::try_from(count).ok())
            .filter(|count| *count >= 0)
            .ok_or_else(|| Error::Message("Telegram 返回的成员数无效".into()))
    }

    /// 返回机器人自己的头像；Token 只用于服务端请求，绝不会交给浏览器。
    pub async fn bot_avatar(&self, bot_id: i64) -> Result<Option<String>> {
        let photos = self
            .call(
                "getUserProfilePhotos",
                Some(serde_json::json!({ "user_id": bot_id, "limit": 1 })),
            )
            .await?;
        let Some(photo) = photos["result"]["photos"]
            .as_array()
            .and_then(|v| v.first())
        else {
            return Ok(None);
        };
        let size = photo
            .as_array()
            .and_then(|sizes| {
                sizes.iter().min_by_key(|size| {
                    size["file_size"].as_u64().unwrap_or_else(|| {
                        let width = size["width"].as_u64().unwrap_or(u64::MAX / 2);
                        let height = size["height"].as_u64().unwrap_or(u64::MAX / 2);
                        width.saturating_mul(height)
                    })
                })
            })
            .ok_or_else(|| Error::Message("机器人头像文件信息无效".into()))?;
        let Some(file_id) = size["file_id"].as_str() else {
            return Err(Error::Message("机器人头像文件信息无效".into()));
        };
        self.download_file(file_id).await.map(Some)
    }

    /// Download a small group or channel avatar without exposing its file path.
    pub async fn chat_avatar(&self, chat_id: i64) -> Result<Option<String>> {
        let chat = self
            .call("getChat", Some(serde_json::json!({ "chat_id": chat_id })))
            .await?;
        let Some(file_id) = chat_photo_id(&chat["result"]["photo"]) else {
            return Ok(None);
        };
        self.download_file(file_id).await.map(Some)
    }

    /// 返回指定会话的小尺寸头像。
    async fn download_file(&self, file_id: &str) -> Result<String> {
        const MAX_AVATAR_BYTES: usize = 512 * 1024;
        let file = self
            .call("getFile", Some(serde_json::json!({ "file_id": file_id })))
            .await?;
        let path = file["result"]["file_path"]
            .as_str()
            .filter(|path| is_safe_bot_file_path(path))
            .ok_or_else(|| Error::Message("Telegram 没有返回有效的头像文件".into()))?;
        self.download_path_with_limit(path, MAX_AVATAR_BYTES).await
    }

    async fn download_path_with_limit(&self, path: &str, max_bytes: usize) -> Result<String> {
        let response = self
            .http
            .get(format!(
                "https://api.telegram.org/file/bot{}/{path}",
                self.token
            ))
            .send()
            .await
            .map_err(|e| Error::Message(format!("下载 Telegram 头像失败: {}", e.without_url())))?;
        if !response.status().is_success() {
            return Err(Error::Message(format!(
                "下载 Telegram 头像失败 (HTTP {})",
                response.status()
            )));
        }
        if response
            .content_length()
            .is_some_and(|length| length > max_bytes as u64)
        {
            return Err(Error::Message("Telegram 头像超过允许大小".into()));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .filter(|value| value.starts_with("image/"))
            .unwrap_or("image/jpeg")
            .split(';')
            .next()
            .unwrap_or("image/jpeg")
            .to_string();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| Error::Message(format!("读取 Telegram 头像失败: {}", e.without_url())))?;
        if bytes.is_empty() || bytes.len() > max_bytes {
            return Err(Error::Message("Telegram 头像内容无效".into()));
        }
        use base64::Engine as _;
        Ok(format!(
            "data:{content_type};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ))
    }
}

fn chat_photo_id(photo: &Value) -> Option<&str> {
    ["small_file_id", "big_file_id"]
        .iter()
        .find_map(|key| photo[*key].as_str().filter(|id| !id.trim().is_empty()))
}

#[cfg(test)]
mod tests {
    use super::BotApiClient;

    #[test]
    fn prefer_small_chat_photos_and_allow_missing_photos() {
        use serde_json::json;
        assert_eq!(
            super::chat_photo_id(&json!({"small_file_id":"a", "big_file_id":"b"})),
            Some("a")
        );
        assert_eq!(super::chat_photo_id(&json!({"big_file_id":"b"})), Some("b"));
        assert_eq!(super::chat_photo_id(&json!(null)), None);
    }

    #[test]
    fn parses_each_chat_once_from_supported_update_shapes() {
        let updates = serde_json::json!({
            "result": [
                {"update_id": 1, "message": {"chat": {"id": -1001, "type": "supergroup", "title": "old", "username":"old"}}},
                {"update_id": 2, "my_chat_member": {"chat": {"id": -1001, "type": "supergroup", "title": "A"}}},
                {"update_id": 3, "chat_join_request": {"chat": {"id": -1002, "type": "channel", "title": "B", "username": "b"}}}
            ]
        });

        let chats = BotApiClient::parse_chats(&updates);
        assert_eq!(chats.len(), 2);
        assert_eq!(chats[0].chat_id, -1001);
        assert_eq!(chats[0].title, "A");
        assert!(chats[0].username.is_empty());
        assert_eq!(chats[1].username, "b");
    }
    #[test]
    fn bot_api_file_paths_reject_absolute_and_parent_paths() {
        for path in ["/etc/passwd", "../secret", "photos/../../secret"] {
            assert!(!super::is_safe_bot_file_path(path));
        }
        assert!(super::is_safe_bot_file_path("photos/file_1.jpg"));
    }

    #[test]
    fn known_chat_references_accept_usernames_and_negative_ids() {
        assert_eq!(
            super::chat_reference(" @my_channel ").unwrap(),
            serde_json::json!("@my_channel")
        );
        assert_eq!(
            super::chat_reference("-1001234567890").unwrap(),
            serde_json::json!(-1001234567890i64)
        );
        for invalid in [
            "",
            "0",
            "123",
            "-",
            "https://t.me/+invite",
            "@",
            "@bad/name",
            "-999999999999999999999999",
        ] {
            assert!(
                super::chat_reference(invalid).is_err(),
                "accepted {invalid}"
            );
        }
    }
}

fn chat_reference(reference: &str) -> Result<Value> {
    let reference = reference.trim();
    if let Ok(id) = reference.parse::<i64>() {
        if id < 0 {
            return Ok(serde_json::json!(id));
        }
    } else if let Some(username) = reference.strip_prefix('@') {
        if !username.is_empty()
            && username.len() <= 32
            && username
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Ok(serde_json::json!(reference));
        }
    }
    Err(Error::bad_request(
        "请输入群组或频道的 @用户名，或以负号开头的 Chat ID；邀请链接不支持",
    ))
}

fn is_safe_bot_file_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains("..")
        && !path.contains('\\')
        && !path.contains('?')
        && !path.contains('#')
        && path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != ".")
}
