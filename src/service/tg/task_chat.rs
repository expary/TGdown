//! Always resolve channels in the selected account's own session. A dialog id
//! alone is insufficient for a private channel, even after a successful login.
use super::login_pool;
use crate::model::tg::model::mtg_account::TgAccountModel;
use grammers_client::{peer::Peer, Client};
use grammers_mtsender::InvocationError;
use grammers_session::{
    storages::SqliteSession,
    types::{PeerId, PeerKind, PeerRef},
    Session,
};
use grammers_tl_types::{
    enums::{messages::Chats, Chat, ChatBannedRights, Message},
    functions::channels::GetChannels,
};
use std::sync::Arc;

pub(super) const PROTECTED: &str =
    "Telegram 已拒绝直接转发。请核对目标群回执，未确认的媒体需要重新扫描后下载再上传。";
pub(super) const NO_SEND: &str = "目标群或频道不允许当前账号发送消息，请检查发言和媒体发布权限。";
const UNAVAILABLE: &str = "无法读取群组或频道，请检查账号是否已加入";

pub(super) fn read_error(error: &InvocationError) -> &'static str {
    if error.is("AUTH_KEY_UNREGISTERED")
        || error.is("SESSION_REVOKED")
        || error.is("SESSION_EXPIRED")
    {
        "账号登录已失效，请重新登录"
    } else if error.is("FLOOD_WAIT") || error.is("FLOOD_PREMIUM_WAIT") {
        "Telegram 请求频繁，请稍后刷新"
    } else if error.is("CHANNEL_PRIVATE")
        || error.is("CHAT_ADMIN_REQUIRED")
        || error.is("USER_NOT_PARTICIPANT")
        || error.is("CHAT_FORBIDDEN")
    {
        "当前账号无权读取该会话的历史消息"
    } else if error.is("PEER_ID_INVALID")
        || error.is("CHANNEL_INVALID")
        || error.is("CHAT_ID_INVALID")
    {
        UNAVAILABLE
    } else {
        "Telegram 查询失败，请稍后刷新"
    }
}

pub(super) fn message_protected(message: &Message) -> bool {
    matches!(message, Message::Message(m) if m.noforwards)
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Access {
    pub protected: bool,
    pub read_only: bool,
    no_media: bool,
    no_photos: bool,
    no_videos: bool,
    no_files: bool,
    no_text: bool,
}

impl Access {
    fn restrict(&mut self, rights: &Option<ChatBannedRights>) {
        let Some(ChatBannedRights::Rights(r)) = rights else {
            return;
        };
        if r.until_date > 0 && i64::from(r.until_date) < chrono::Utc::now().timestamp() {
            return;
        }
        self.read_only |= r.view_messages || r.send_messages;
        self.no_media |= r.send_media;
        self.no_photos |= r.send_photos;
        self.no_videos |= r.send_videos;
        self.no_files |= r.send_docs;
        self.no_text |= r.send_plain;
    }

    pub fn allows(&self, kind: &str) -> bool {
        if self.read_only {
            return false;
        }
        if kind == "message" {
            return !self.no_text;
        }
        !self.no_media
            && match kind {
                "image" => !self.no_photos,
                "video" => !self.no_videos,
                _ => !self.no_files,
            }
    }

    pub fn from_peer(peer: &Peer) -> Result<Self, &'static str> {
        let mut access = Self::default();
        match peer {
            Peer::Channel(channel) => {
                access.protected = channel.raw.noforwards;
                access.read_only = !channel.admin_rights().is_some_and(|r| r.post_messages);
            }
            Peer::Group(group) => match &group.raw {
                Chat::Chat(chat) if !chat.left && !chat.deactivated => {
                    access.protected = chat.noforwards;
                    if !chat.creator && chat.admin_rights.is_none() {
                        access.restrict(&chat.default_banned_rights);
                    }
                }
                Chat::Channel(chat) => {
                    access.protected = chat.noforwards;
                    access.read_only = chat.left && chat.join_to_send;
                    if !chat.creator && chat.admin_rights.is_none() {
                        access.restrict(&chat.default_banned_rights);
                        access.restrict(&chat.banned_rights);
                    }
                }
                _ => return Err(UNAVAILABLE),
            },
            _ => return Err(UNAVAILABLE),
        }
        Ok(access)
    }
}

pub(super) async fn resolve(
    client: &Client,
    session: &SqliteSession,
    id: PeerId,
) -> Result<Peer, &'static str> {
    let reference = session
        .peer_ref(id)
        .await
        .map_err(|_| UNAVAILABLE)?
        .unwrap_or_else(|| id.to_ambient_ref());
    let peer = client
        .resolve_peer(reference)
        .await
        .map_err(|e| read_error(&e))?;
    if peer.id() != id {
        return Err(UNAVAILABLE);
    }
    Ok(peer)
}

pub(super) struct TaskChat {
    pub client: Client,
    session: Arc<SqliteSession>,
    pub peer: PeerRef,
    pub title: Option<String>,
    pub access: Access,
}

impl TaskChat {
    /// A second account cannot use the reader's private channel reference.
    /// Ordinary group message IDs are account-specific, unlike channel IDs.
    /// A protected source is also unusable for a direct forward. Transport or
    /// authorization errors must still propagate, without starting another send.
    pub async fn can_reference_source(&self, source: PeerId) -> Result<bool, &'static str> {
        if source.kind() != PeerKind::Channel {
            return Ok(false);
        }
        let Some(reference) = self
            .session
            .peer_ref(source)
            .await
            .map_err(|_| UNAVAILABLE)?
        else {
            return Ok(false);
        };
        let response = self
            .client
            .invoke(&GetChannels {
                id: vec![reference.into()],
            })
            .await;
        let chats = match response {
            Ok(Chats::Chats(c)) => c.chats,
            Ok(Chats::Slice(c)) => c.chats,
            Err(e)
                if e.is("CHANNEL_PRIVATE")
                    || e.is("CHANNEL_INVALID")
                    || e.is("USER_NOT_PARTICIPANT") =>
            {
                return Ok(false)
            }
            Err(e) => return Err(read_error(&e)),
        };
        match chats.as_slice() {
            [Chat::Channel(chat)] if PeerId::channel(chat.id) == Some(source) => {
                Ok(!chat.noforwards)
            }
            [Chat::ChannelForbidden(chat)] if PeerId::channel(chat.id) == Some(source) => Ok(false),
            _ => Err(UNAVAILABLE),
        }
    }

    pub async fn load(account: i64, id: PeerId) -> Result<Self, &'static str> {
        let cfg = TgAccountModel::get_login_config(account)
            .await
            .map_err(|_| "账号不可用，请检查账号设置")?;
        if cfg.session_path.trim().is_empty() {
            return Err("账号尚未登录");
        }
        let entry = login_pool::get_or_create(account, cfg.api_id, &cfg.session_path)
            .await
            .map_err(|_| "连接 Telegram 失败，请检查网络或代理")?;
        let (client, session) = {
            let mut login = entry.lock().await;
            login.touch();
            (login.client.clone(), login.session.clone())
        };
        let chat = resolve(&client, &session, id).await?;
        let access = Access::from_peer(&chat)?;
        let title = chat.name().filter(|s| !s.is_empty()).map(str::to_owned);
        let peer = chat
            .to_ref()
            .await
            .map_err(|_| UNAVAILABLE)?
            .ok_or(UNAVAILABLE)?;
        Ok(Self {
            client,
            session,
            peer,
            title,
            access,
        })
    }
}
