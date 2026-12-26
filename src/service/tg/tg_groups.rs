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
    #[serde(default)]
    pub paged: bool,
    pub continuation: Option<String>,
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

// A refresh is published only when Telegram reports end-of-list. A page
// boundary is never evidence that an account has left another chat.
const DIALOGS_PER_PAGE: usize = 500;

#[derive(Default)]
pub(super) struct JoinedGroups {
    pub items: Vec<TgChatItem>,
    pub peers: HashMap<(i64, String), Peer>,
}

trait DialogSource {
    async fn next_peer(&mut self) -> Result<Option<Peer>>;
}

impl DialogSource for grammers_client::client::DialogIter {
    async fn next_peer(&mut self) -> Result<Option<Peer>> {
        self.next()
            .await
            .map(|d| d.map(|d| d.peer))
            .map_err(|e| Error::Message(format!("获取群组列表失败: {e}")))
    }
}

impl JoinedGroups {
    async fn read_page(&mut self, dialogs: &mut impl DialogSource) -> Result<bool> {
        for _ in 0..DIALOGS_PER_PAGE {
            let Some(peer) = dialogs.next_peer().await? else {
                return Ok(true);
            };
            if let Some(item) = TgChatItem::from_peer(&peer) {
                let key = (item.peer_id, item.chat_type.clone());
                if let std::collections::hash_map::Entry::Vacant(entry) = self.peers.entry(key) {
                    entry.insert(peer);
                    self.items.push(item);
                }
            }
        }
        Ok(false)
    }
}

pub(super) struct GroupScan {
    dialogs: grammers_client::client::DialogIter,
    pub groups: JoinedGroups,
    pub continuation: String,
}

impl GroupScan {
    pub fn new(client: &Client) -> Self {
        Self {
            dialogs: client.iter_dialogs(),
            groups: JoinedGroups::default(),
            continuation: String::new(),
        }
    }

    pub async fn advance(&mut self) -> Result<bool> {
        let complete = self.groups.read_page(&mut self.dialogs).await?;
        // A continuation belongs to this particular account and page. An
        // out-of-order request must not consume a different refresh's iterator.
        if !complete {
            self.continuation = format!("{:032x}", rand::random::<u128>());
        }
        Ok(complete)
    }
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

    #[tokio::test]
    async fn private_dialogs_do_not_truncate_groups_or_publish_partial_refreshes() {
        use grammers_client::peer::User;
        let pool = SenderPool::new(Arc::new(MemorySession::default()), 1);
        let client = Client::new(pool.handle);
        for private in [499, 500, 501] {
            let mut groups = JoinedGroups::default();
            let mut feed = Feed(
                (1..=private)
                    .map(|id| {
                        Peer::User(User::from_raw(
                            &client,
                            tl::enums::User::Empty(tl::types::UserEmpty { id }),
                        ))
                    })
                    .chain([42, 42].map(|id| {
                        Peer::from_raw(&client, tl::enums::Chat::Empty(tl::types::ChatEmpty { id }))
                    }))
                    .map(Ok)
                    .collect(),
            );
            assert!(!groups.read_page(&mut feed).await.unwrap());
            assert_eq!(groups.items.len(), usize::from(private < 500));
            assert!(groups.read_page(&mut feed).await.unwrap());
            assert_eq!(groups.items.len(), 1);
            assert_eq!(groups.peers.len(), 1);
            assert_eq!(groups.items[0].peer_id, -42);
        }
        let mut groups = JoinedGroups::default();
        assert!(groups
            .read_page(&mut Feed([Err(Error::Message("offline".into()))].into()))
            .await
            .is_err());
        assert!(groups
            .read_page(&mut Feed(Default::default()))
            .await
            .unwrap());
        assert!(groups.items.is_empty());
    }

    struct Feed(std::collections::VecDeque<Result<Peer>>);
    impl DialogSource for Feed {
        async fn next_peer(&mut self) -> Result<Option<Peer>> {
            self.0.pop_front().transpose()
        }
    }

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
