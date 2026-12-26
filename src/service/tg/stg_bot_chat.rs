use super::bot_api::{BotApiClient, ChatInfo};
use crate::model::tg::args::atg_bot_chat::*;
use crate::model::tg::model::mtg_bot_chat::TgBotChatModel;
use crate::service::prelude::*;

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
/// 流程：getUpdates 收集会话 → 逐个 getChatMember 判断管理员权限 → 落库
pub async fn sync(VJson(arg): VJson<TgBotSync>) -> impl IntoResponse {
    let r = sync_impl(arg.bot_id).await;
    ApiResponse::from_result(r)
}

async fn sync_impl(bot_id: i64) -> Result<String> {
    let token = crate::model::tg::model::mtg_account::TgAccountModel::get_bot_token(bot_id).await?;
    let proxy = crate::model::tg::model::mtg_proxy::TgProxyModel::active_proxy_url().await?;
    let client = BotApiClient::with_proxy(&token, proxy.as_deref())?;
    // Reuse this response to avoid calling getMe twice for every session.
    let bot = client.get_me_info().await?;
    crate::model::tg::model::mtg_account::TgAccountModel::update_status(bot_id, "0").await?;

    // 2. 拉取会话
    let mut chats = client.collect_chats().await?;
    let discovered = chats.len();
    // Previously saved chats still need permission refreshes when there are no
    // pending Telegram updates. The update queue is not the membership list.
    let mut seen: std::collections::HashSet<i64> = chats.iter().map(|chat| chat.chat_id).collect();
    for known in TgBotChatModel::for_bot(bot_id).await? {
        if seen.insert(known.chat_id) {
            chats.push(ChatInfo {
                chat_id: known.chat_id,
                chat_type: known.chat_type,
                title: known.title,
                username: known.username,
            });
        }
    }

    if chats.is_empty() {
        return Ok("未发现可同步的会话，可手动添加或点击「?」查看说明。".to_string());
    }

    // 3. 逐个查询权限并落库
    let mut admin_count = 0usize;
    let mut fail_count = 0usize;
    let mut checked_count = 0usize;
    let mut first_error = None;

    for c in &chats {
        match client.get_chat_member(c.chat_id, bot.id).await {
            Ok((is_admin, rights, member_count)) => {
                TgBotChatModel::upsert(
                    bot_id,
                    c.chat_id,
                    c.chat_type.clone(),
                    c.title.clone(),
                    c.username.clone(),
                    is_admin,
                    rights,
                    member_count,
                )
                .await?;
                if is_admin {
                    admin_count += 1;
                }
                checked_count += 1;
            }
            Err(error) => {
                fail_count += 1;
                first_error.get_or_insert_with(|| error.to_string());
                // Do not replace known permission data with defaults on a transient
                // Telegram/network/API failure. Persist newly discovered metadata only.
                TgBotChatModel::upsert_metadata(
                    bot_id,
                    c.chat_id,
                    c.chat_type.clone(),
                    c.title.clone(),
                    c.username.clone(),
                )
                .await?;
            }
        }
    }

    Ok(format!(
        "同步完成：本次识别 {discovered} 个会话，共检查 {} 个会话，其中 {checked_count} 个已核验、{admin_count} 个具备管理员权限{fail_hint}",
        chats.len(),
        fail_hint = if fail_count > 0 {
            format!(
                "，{fail_count} 个权限查询失败，未覆盖已有权限数据（首个错误：{}）",
                first_error.as_deref().unwrap_or("未知错误")
            )
        } else {
            String::new()
        }
    ))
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
        let (is_admin, rights, member_count) = client.get_chat_member(chat.chat_id, bot.id).await?;
        let title = chat.title.clone();
        TgBotChatModel::upsert(
            arg.bot_id,
            chat.chat_id,
            chat.chat_type,
            chat.title,
            chat.username,
            is_admin,
            rights,
            member_count,
        )
        .await?;
        Ok(format!("已添加「{title}」并核验机器人权限"))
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
