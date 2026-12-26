use crate::common::error::{Error, Result};
use crate::model::prelude::*;
use crate::model::tg::model::mtg_account::TelegramIdentity;
use base64::Engine as _;
use grammers_client::media::ChatPhoto;
use grammers_client::{peer::Peer, Client};
use grammers_session::types::{PeerId, PeerKind};
use std::collections::HashMap;

/// 群组查询参数
#[derive(Debug, Clone, serde::Deserialize, validator::Validate)]
pub struct GroupQuery {
    #[serde(with = "i64_to_string")]
    pub id: i64,
    #[serde(default)]
    pub refresh: bool,
}

/// 单个会话（群组/频道）信息
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TgChatItem {
    /// Telegram 的 peer id
    #[serde(with = "i64_to_string")]
    pub peer_id: i64,
    /// group / supergroup / channel / user
    pub chat_type: String,
    pub title: String,
    pub username: String,
    /// 已加入（在对话列表中即视为已加入）
    pub joined: bool,
    #[serde(default, with = "option_string_or_i64")]
    pub photo_id: Option<i64>,
}

impl TgChatItem {
    fn from_peer(peer: &Peer) -> Option<Self> {
        let chat_type = match peer {
            Peer::Channel(_) => "channel",
            Peer::Group(group) if group.is_megagroup() => "supergroup",
            Peer::Group(_) => "group",
            Peer::User(_) | Peer::Community(_) => return None,
        };
        Some(Self {
            // Serialize the typed Bot API dialog ID. A bare MTProto ID loses the
            // distinction between chats and channels and cannot be decoded later.
            peer_id: peer.id().bot_api_dialog_id_unchecked(),
            chat_type: chat_type.to_string(),
            title: peer.name().unwrap_or_default().to_string(),
            username: peer.username().unwrap_or_default().to_string(),
            joined: true,
            photo_id: match peer {
                Peer::Channel(channel) => channel.photo(),
                Peer::Group(group) => group.photo(),
                _ => None,
            }
            .map(|photo| photo.photo_id),
        })
    }
}

async fn peer_avatar_data_url(client: &Client, peer: &Peer) -> Option<String> {
    let photo = peer.photo(false).await.ok().flatten()?;
    photo_data_url(client, &photo).await
}

async fn photo_data_url(client: &Client, photo: &ChatPhoto) -> Option<String> {
    const MAX_AVATAR_BYTES: usize = 128 * 1024;
    const CHUNK_SIZE: i32 = 32 * 1024;

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut download = client.iter_download(photo).chunk_size(CHUNK_SIZE);
        let mut bytes = Vec::with_capacity(CHUNK_SIZE as usize);
        loop {
            match download.next().await.ok()? {
                Some(chunk) if bytes.len() + chunk.len() <= MAX_AVATAR_BYTES => bytes.extend(chunk),
                Some(_) => return None,
                None => break,
            }
        }
        (!bytes.is_empty()).then(|| {
            format!(
                "data:image/jpeg;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            )
        })
    })
    .await
    .ok()
    .flatten()
}

/// Telegram profile details for the currently logged-in user.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct TgProfile {
    pub display_name: String,
    pub username: String,
    pub phone: Option<String>,
    pub avatar_data_url: Option<String>,
}

pub fn identity(user: &grammers_client::peer::User) -> TelegramIdentity {
    let user_id = user.id().bare_id_unchecked();
    let username = user.username().unwrap_or_default().to_owned();
    let name = user.full_name();
    let display_name = match name.trim() {
        "" if username.is_empty() => format!("TG {user_id}"),
        "" => format!("@{username}"),
        name => name.chars().take(255).collect(),
    };
    let phone = user
        .phone()
        .map(str::trim)
        .map(|s| s.trim_start_matches('+'))
        .filter(|s| !s.is_empty() && s.len() <= 31 && s.bytes().all(|b| b.is_ascii_digit()))
        .map(|s| format!("+{s}"));
    TelegramIdentity {
        user_id,
        username,
        display_name,
        phone,
    }
}

/// Get the logged-in account's Telegram profile and small avatar.
pub async fn profile(client: &Client) -> Result<(TelegramIdentity, TgProfile)> {
    let me = client
        .get_me()
        .await
        .map_err(|e| Error::Message(format!("读取 Telegram 账号资料失败: {e}")))?;
    let photo = me.photo().map(|photo| ChatPhoto {
        raw: grammers_tl_types::enums::InputFileLocation::InputPeerPhotoFileLocation(
            grammers_tl_types::types::InputPeerPhotoFileLocation {
                big: false,
                peer: grammers_tl_types::enums::InputPeer::PeerSelf,
                photo_id: photo.photo_id,
            },
        ),
    });
    let avatar_data_url = match photo {
        Some(photo) => photo_data_url(client, &photo).await,
        None => None,
    };
    let identity = identity(&me);
    let profile = TgProfile {
        username: identity.username.clone(),
        display_name: identity.display_name.clone(),
        phone: identity.phone.clone(),
        avatar_data_url,
    };
    Ok((identity, profile))
}

/// 列出当前账号已加入的群组与频道
///
/// 通过 iter_dialogs 遍历对话列表，过滤掉私聊。
pub async fn list_joined(client: &Client) -> Result<Vec<TgChatItem>> {
    let (items, _) = list_joined_with_peers(client).await?;
    Ok(items)
}

/// List joined groups and retain the exact peer objects used to build the list.
/// The peer carries the channel access hash needed by the photo downloader.
pub async fn list_joined_with_peers(
    client: &Client,
) -> Result<(Vec<TgChatItem>, HashMap<(i64, String), Peer>)> {
    let mut dialogs = client.iter_dialogs();
    let mut out: Vec<TgChatItem> = Vec::new();
    let mut peers = HashMap::new();

    // 最多取 500 个对话，避免长时间阻塞
    let mut count = 0;
    while let Some(dialog) = dialogs
        .next()
        .await
        .map_err(|e| Error::Message(format!("{e}")))?
    {
        count += 1;
        if count > 500 {
            break;
        }
        if let Some(item) = TgChatItem::from_peer(&dialog.peer) {
            peers.insert((item.peer_id, item.chat_type.clone()), dialog.peer.clone());
            out.push(item);
        }
    }

    Ok((out, peers))
}

pub(super) fn avatar_peer_id(peer_id: i64, chat_type: &str) -> Result<PeerId> {
    let peer_id = PeerId::from_bot_api_dialog_id(peer_id)
        .ok_or_else(|| Error::Message("群组编号无效".into()))?;
    let expected_kind = match chat_type {
        "group" => PeerKind::Chat,
        "supergroup" | "channel" => PeerKind::Channel,
        _ => return Err(Error::Message("会话类型无效".into())),
    };
    if peer_id.kind() != expected_kind {
        return Err(Error::Message("群组编号与会话类型不匹配".into()));
    }
    Ok(peer_id)
}

/// 获取指定群组或频道的小尺寸头像。
pub async fn group_avatar(
    client: &Client,
    peer_id: i64,
    chat_type: &str,
) -> Result<Option<String>> {
    let peer_id = avatar_peer_id(peer_id, chat_type)?;
    let peer = client
        .resolve_peer(peer_id.to_ambient_ref())
        .await
        .map_err(|e| Error::Message(format!("解析群组失败: {e}")))?;
    if matches!(peer, Peer::User(_) | Peer::Community(_)) {
        return Err(Error::Message("头像只支持群组或频道".into()));
    }
    group_avatar_from_peer(client, &peer).await
}

/// Download an avatar from a peer retained from the current account's dialog list.
pub async fn group_avatar_from_peer(client: &Client, peer: &Peer) -> Result<Option<String>> {
    if matches!(peer, Peer::User(_) | Peer::Community(_)) {
        return Err(Error::Message("头像只支持群组或频道".into()));
    }
    Ok(peer_avatar_data_url(client, peer).await)
}

/// 新增消息
#[derive(Debug, Clone, serde::Serialize)]
pub struct TgNewMessage {
    pub message_id: i32,
    pub text: String,
    pub has_media: bool,
    pub date: String,
}

/// 检查账号是否已登录
pub async fn is_logged_in(client: &Client) -> Result<bool> {
    client
        .is_authorized()
        .await
        .map_err(|e| Error::Message(format!("检查登录状态失败: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::tg::stg_login::GroupAvatarQuery;
    use axum::extract::Query;
    use grammers_mtsender::SenderPool;
    use grammers_session::storages::MemorySession;
    use grammers_tl_types as tl;
    use std::sync::Arc;

    fn avatar_query(item: &TgChatItem) -> GroupAvatarQuery {
        let json = serde_json::to_value(item).unwrap();
        let uri = format!(
            "/tg/login/groups/avatar?id=123&peer_id={}&chat_type={}",
            json["peer_id"].as_str().unwrap(),
            json["chat_type"].as_str().unwrap(),
        )
        .parse()
        .unwrap();
        Query::<GroupAvatarQuery>::try_from_uri(&uri).unwrap().0
    }

    #[tokio::test]
    async fn group_list_ids_round_trip_through_avatar_query() {
        let pool = SenderPool::new(Arc::new(MemorySession::default()), 1);
        let client = Client::new(pool.handle);
        let channel = |broadcast: bool| {
            tl::enums::Chat::ChannelForbidden(tl::types::ChannelForbidden {
                id: 42,
                broadcast,
                megagroup: !broadcast,
                monoforum: false,
                access_hash: 1,
                title: String::new(),
                until_date: None,
            })
        };
        let group = tl::enums::Chat::Empty(tl::types::ChatEmpty { id: 42 });
        for (chat, kind) in [
            (group, "group"),
            (channel(false), "supergroup"),
            (channel(true), "channel"),
        ] {
            let peer = Peer::from_raw(&client, chat);
            let item = TgChatItem::from_peer(&peer).unwrap();
            let query = avatar_query(&item);
            assert_eq!(query.chat_type, kind);
            assert_eq!(
                avatar_peer_id(query.peer_id, &query.chat_type).unwrap(),
                peer.id()
            );
        }
    }
}
