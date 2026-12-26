//! Shared Telegram peer and attachment identity checks for scan, fetch and forwarding.

use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgMediaIdentity};
use crate::service::tg::media_files::safe_name;
use grammers_client::media::Media;
use grammers_session::types::{PeerId, PeerKind};

pub(super) fn peer_ref(peer_id: i64, chat_type: &str) -> Result<PeerId> {
    let id = PeerId::from_bot_api_dialog_id(peer_id)
        .ok_or_else(|| Error::bad_request("群组编号无效"))?;
    let kind = match chat_type {
        "group" => PeerKind::Chat,
        "supergroup" | "channel" => PeerKind::Channel,
        _ => return Err(Error::bad_request("会话类型无效")),
    };
    if id.kind() != kind {
        return Err(Error::bad_request("群组编号与会话类型不匹配"));
    }
    Ok(id)
}

pub(super) fn ensure_message_peer(requested: PeerId, actual: PeerId) -> Result<()> {
    if requested == actual {
        return Ok(());
    }
    Err(Error::Message(format!(
        "Telegram 返回了非目标会话消息：请求会话 {}，消息会话 {}",
        requested.bot_api_dialog_id_unchecked(),
        actual.bot_api_dialog_id_unchecked()
    )))
}

pub(super) fn media_info(media: &Media) -> Option<(String, String, Option<u64>, TgMediaIdentity)> {
    match media {
        Media::Photo(photo) if photo.raw.photo.is_some() => Some((
            "photo.jpg".into(),
            "image".into(),
            photo.size().map(|value| value as u64),
            TgMediaIdentity::Photo(photo.id()),
        )),
        Media::Document(document) if document.raw.document.is_some() => {
            let name = document.name().unwrap_or("document.bin");
            let mime_type = document
                .mime_type()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let media_type = if mime_type.starts_with("video/") {
                "video"
            } else if mime_type.starts_with("image/") {
                "image"
            } else {
                "file"
            };
            Some((
                safe_name(name),
                media_type.into(),
                document.size().map(|v| v as u64),
                TgMediaIdentity::Document(document.id()),
            ))
        }
        Media::Sticker(sticker) if sticker.document.raw.document.is_some() => Some((
            "sticker.webp".into(),
            "sticker".into(),
            sticker.document.size().map(|v| v as u64),
            TgMediaIdentity::Document(sticker.document.id()),
        )),
        _ => None,
    }
}

// A re-fetch by message ID returns the latest edit. Check it before consulting
// the cache or writing any bytes for the frozen record. Legacy snapshots have
// no stable media ID, so keep checking their known metadata.
pub(super) fn check_download_source(
    record: &TgDownloadRecord,
    message_id: i32,
    grouped_id: Option<i64>,
    identity: TgMediaIdentity,
    kind: &str,
    size: Option<u64>,
) -> Result<()> {
    if record.message_id != message_id
        || record.grouped_id != grouped_id
        || record
            .source_media
            .is_some_and(|expected| expected != identity)
        || record.media_type != kind
        || (record.size.is_some() && record.size != size)
    {
        return Err(Error::Message(format!(
            "消息 {} 的附件与扫描记录不符，已停止下载并保留原进度，请核对来源消息",
            record.message_id
        )));
    }
    Ok(())
}
