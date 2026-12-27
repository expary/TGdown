use super::bot_api::BotApiClient;
use crate::model::tg::args::atg_bot_chat::*;
use crate::model::tg::model::mtg_bot_chat::{ChatInfo, TgBotChatModel, Verification};
use crate::service::prelude::*;
use std::collections::HashSet;

/// 分页查询机器人所在会话
pub async fn list(
    VQuery(arg): VQuery<PageParams>,
    VQuery(search): VQuery<TgBotChatSearch>,
) -> impl IntoResponse {
    let r = TgBotChatModel::list(arg, search).await;
    ApiResponse::from_result(r)
}

/// 同步指定机器人的会话列表
///
/// 先逐页保存，再按会话核验成员身份与人数。
pub async fn sync(VJson(arg): VJson<TgBotSync>) -> impl IntoResponse {
    let r = sync_impl(arg.bot_id).await;
    ApiResponse::from_result(r)
}

// Only the update consumer must be serialized. Never hold a DB lock over HTTP.
static SYNCING: std::sync::LazyLock<std::sync::Mutex<HashSet<i64>>> =
    std::sync::LazyLock::new(Default::default);
struct SyncGuard(i64);
impl SyncGuard {
    fn acquire(id: i64) -> Result<Self> {
        if !SYNCING.lock().unwrap_or_else(|e| e.into_inner()).insert(id) {
            return Err(Error::bad_request("该机器人正在同步，请稍后重试"));
        }
        Ok(Self(id))
    }
}
impl Drop for SyncGuard {
    fn drop(&mut self) {
        SYNCING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

async fn sync_impl(bot_id: i64) -> Result<String> {
    let _guard = SyncGuard::acquire(bot_id)?;
    let token = crate::model::tg::model::mtg_account::TgAccountModel::get_bot_token(bot_id).await?;
    let proxy = crate::model::tg::model::mtg_proxy::TgProxyModel::active_proxy_url().await?;
    let client = BotApiClient::with_proxy(&token, proxy.as_deref())?;
    // Reuse this response to avoid calling getMe twice for every session.
    let bot = client.get_me_info().await?;
    crate::model::tg::model::mtg_account::TgAccountModel::update_status(bot_id, "0").await?;

    sync_chats(DB_WRITE().await, &client, bot_id, bot.id).await
}

async fn sync_chats(
    db: &DatabaseConnection,
    client: &BotApiClient,
    bot_id: i64,
    telegram_id: i64,
) -> Result<String> {
    client.ensure_polling().await?;
    let mut discovered = HashSet::new();
    let mut offset = None;
    let mut scanned = 0;
    for _ in 0..10 {
        let page = client.update_page(offset).await.map_err(|error| {
            Error::Message(format!(
                "同步中断，前 {scanned} 条更新中发现的 {} 个会话已保存，可再次同步。{error}",
                discovered.len()
            ))
        })?;
        // A higher offset acknowledges every earlier update, including ones
        // only this page has seen. A failed transaction must stop the loop.
        TgBotChatModel::save_page(db, bot_id, &page.chats).await?;
        discovered.extend(page.chats.iter().map(|chat| chat.chat_id));
        offset = page.next;
        if offset.is_none() {
            break;
        }
        scanned += 100;
    }
    let chats = TgBotChatModel::for_bot_on(db, bot_id).await?;
    let mut verified = 0;
    let mut admins = 0;
    let mut departed = 0;
    let mut unavailable = 0;
    let mut counts_failed = 0;
    let mut names_failed = 0;
    for known in chats {
        let mut chat = ChatInfo::from(known);
        if !discovered.contains(&chat.chat_id) && chat.chat_type != "private" {
            match client.get_chat(&chat.chat_id.to_string()).await {
                Ok(current)
                    if current.chat_id == chat.chat_id && !current.title.trim().is_empty() =>
                {
                    chat = current
                }
                _ => names_failed += 1,
            }
        }
        let result = match client.get_chat_member(chat.chat_id, telegram_id).await {
            Ok(Verification::Member {
                admin,
                rights,
                count,
            }) => {
                admins += usize::from(admin);
                verified += usize::from(count.is_some());
                counts_failed += usize::from(count.is_none());
                Verification::Member {
                    admin,
                    rights,
                    count,
                }
            }
            Ok(Verification::Left) => {
                departed += 1;
                Verification::Left
            }
            _ => {
                unavailable += 1;
                Verification::Unavailable
            }
        };
        TgBotChatModel::verify_on(db, bot_id, &chat, result).await?;
    }
    let mut summary = format!("发现 {} 个会话，权限与人数均已核验 {verified} 个，管理员 {admins} 个，已离群 {departed} 个",discovered.len());
    if unavailable > 0 {
        summary.push_str(&format!("，权限查询失败 {unavailable} 个，已保留上次结果"));
    }
    if counts_failed > 0 {
        summary.push_str(&format!("，人数查询失败 {counts_failed} 个，权限已更新"));
    }
    if names_failed > 0 {
        summary.push_str(&format!("，名称刷新失败 {names_failed} 个"));
    }
    if offset.is_some() {
        summary.push_str("。已保存本轮 1000 条更新中的会话，可能还有后续更新，请再次同步");
    }
    Ok(summary)
}

/// Add a known chat without depending on the pending update queue.
pub async fn add(VJson(arg): VJson<TgBotChatAdd>) -> impl IntoResponse {
    let result = async {
        let token =
            crate::model::tg::model::mtg_account::TgAccountModel::get_bot_token(arg.bot_id).await?;
        let proxy = crate::model::tg::model::mtg_proxy::TgProxyModel::active_proxy_url().await?;
        let client = BotApiClient::with_proxy(&token, proxy.as_deref())?;
        let bot = client.get_me_info().await?;
        let chat = client.get_chat(&arg.chat).await?;
        // Validate actual membership before associating an arbitrary public chat.
        let verification = client.get_chat_member(chat.chat_id, bot.id).await?;
        if matches!(verification, Verification::Left) {
            if TgBotChatModel::exists_for_bot(arg.bot_id, chat.chat_id).await? {
                TgBotChatModel::verify_on(DB_WRITE().await, arg.bot_id, &chat, Verification::Left)
                    .await?;
            }
            return Err(Error::bad_request(
                "机器人不在该群组或频道中，请先将机器人加入",
            ));
        }
        let warning = if matches!(verification, Verification::Member { count: None, .. }) {
            "，人数暂时无法查询"
        } else {
            ""
        };
        TgBotChatModel::verify_on(DB_WRITE().await, arg.bot_id, &chat, verification).await?;
        Ok(format!("已添加「{}」并核验机器人权限{warning}", chat.title))
    }
    .await;
    ApiResponse::from_result(result)
}

#[derive(Debug, Clone, serde::Deserialize, validator::Validate)]
pub struct BotAvatarQuery {
    #[serde(with = "crate::model::prelude::i64_to_string")]
    pub id: i64,
    #[serde(default)]
    pub profile: bool,
}

#[derive(Debug, Clone, serde::Deserialize, validator::Validate)]
pub struct BotChatAvatarQuery {
    #[serde(with = "crate::model::prelude::i64_to_string")]
    pub bot_id: i64,
    #[serde(with = "crate::model::prelude::i64_to_string")]
    pub chat_id: i64,
}

/// Return a bot avatar without exposing its Bot API token to the browser.
pub async fn avatar(VQuery(arg): VQuery<BotAvatarQuery>) -> impl IntoResponse {
    let result = async {
        let token =
            crate::model::tg::model::mtg_account::TgAccountModel::get_bot_token(arg.id).await?;
        let proxy = crate::model::tg::model::mtg_proxy::TgProxyModel::active_proxy_url().await?;
        let client = BotApiClient::with_proxy(&token, proxy.as_deref())?;
        let bot = client.get_me_info().await?;
        let avatar = client.bot_avatar(bot.id).await;
        if arg.profile {
            // Keep the name available even if Telegram cannot serve the photo.
            return Ok(json!({
                "display_name": bot.first_name,
                "username": bot.username,
                "avatar_data_url": avatar.unwrap_or_default()
            }));
        }
        avatar.map(|photo| json!(photo))
    }
    .await;
    ApiResponse::from_result(result)
}

/// Return the photo for a chat already associated with this bot account.
pub async fn chat_avatar(VQuery(arg): VQuery<BotChatAvatarQuery>) -> impl IntoResponse {
    let result = async {
        if !TgBotChatModel::exists_for_bot(arg.bot_id, arg.chat_id).await? {
            return Err(crate::common::error::Error::not_found(
                "未找到该机器人会话记录",
            ));
        }
        let token =
            crate::model::tg::model::mtg_account::TgAccountModel::get_bot_token(arg.bot_id).await?;
        let proxy = crate::model::tg::model::mtg_proxy::TgProxyModel::active_proxy_url().await?;
        BotApiClient::with_proxy(&token, proxy.as_deref())?
            .chat_avatar(arg.chat_id)
            .await
    }
    .await;
    ApiResponse::from_result(result)
}

/// 删除会话记录
pub async fn delete(VQuery(arg): VQuery<TgBotChatDel>) -> impl IntoResponse {
    let r = TgBotChatModel::del(arg).await;
    ApiResponse::from_result(r)
}

#[cfg(all(test, feature = "sqlite"))]
mod tests;
