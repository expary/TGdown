//! Shared Telegram peer and attachment identity checks for scan, fetch and forwarding.

use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask, TgMediaIdentity};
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

/// Playback does not require the optional streaming flag. A video MIME type
/// on its own does not distinguish a video post from a document or animation.
pub(super) fn telegram_video(media: &Media) -> bool {
    use grammers_tl_types::enums::{Document, DocumentAttribute};
    let Media::Document(media) = media else {
        return false;
    };
    let Some(Document::Document(doc)) = &media.raw.document else {
        return false;
    };
    !media.is_animated()
        && (media.raw.video || doc.attributes.iter().any(|attr| {
            matches!(attr, DocumentAttribute::Video(v) if v.w > 0 && v.h > 0 && v.duration > 0.0)
        }))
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
            crate::service::tg::media_files::sticker_name(
                sticker.document.name(),
                sticker.document.mime_type(),
            ),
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

// Bot API destinations have no history counters. Never substitute another account.
pub(super) fn destination(task: &TgDownloadTask) -> Option<(i64, i64, &str)> {
    let rules = &task.rules;
    if rules.publish_mode == "none" && !rules.preview_enabled {
        return Some((task.account_id, task.peer_id, &task.chat_type));
    }
    if task.upload_mode == "bot" {
        return None;
    }
    let account = task.upload_account_id.unwrap_or(task.account_id);
    if rules.publish_mode == "none" {
        Some((
            rules.preview_account_id.unwrap_or(account),
            rules
                .preview_target_chat_id
                .as_deref()?
                .trim()
                .parse()
                .ok()?,
            rules.preview_target_chat_type.as_deref()?,
        ))
    } else {
        Some((
            account,
            task.target_chat_id.as_deref()?.trim().parse().ok()?,
            task.target_chat_type.as_deref()?,
        ))
    }
}

// Cover frames and preview frames can have only a count, without per-message
// receipts. There is no safe way to filter those outputs on the next scan.
pub(super) fn check_monitor_destinations(task: &TgDownloadTask) -> Result<()> {
    if !task.monitor {
        return Ok(());
    }
    // The signed Bot API dialog ID encodes the peer namespace; "supergroup" and
    // "channel" both identify channel peers. Never compare bare message IDs.
    let same =
        |id: Option<&str>| id.and_then(|v| v.trim().parse::<i64>().ok()) == Some(task.peer_id);
    if !matches!(task.rules.publish_mode.as_str(), "none" | "forward")
        && same(task.target_chat_id.as_deref())
    {
        return Err(Error::bad_request(
            "持续监听不能向来源会话发布媒体或封面，请更换发布目标或使用仅历史任务",
        ));
    }
    if task.rules.preview_enabled && same(task.rules.preview_target_chat_id.as_deref()) {
        return Err(Error::bad_request(
            "持续监听不能向来源会话发送预览视频或预览帧，请更换预览目标或使用仅历史任务",
        ));
    }
    Ok(())
}
