//! Upload media through an already-authorized Telegram user account.
//!
//! These primitives intentionally operate through the account's MTProto session;
//! the task orchestrator remains responsible for batching, retries and persistence.

use super::delivery_error::{SendFailure, SendResult};
use super::formatted_text::Caption;
use super::media_pipeline::video::Video;
use super::receipts::Publication;
use crate::common::error::{Error, Result};
use crate::model::tg::model::mtg_account::TgAccountModel;
use crate::service::tg::transfer::{
    acquire, current_scope, upload_chunk_concurrency, Phase, ProgressReader, TransferScope,
};
use crate::service::tg::{
    login_pool,
    task_chat::{self, TaskChat},
};
use grammers_client::media::{InputMedia, Uploaded};
use grammers_client::message::InputMessage;
use grammers_session::types::{PeerId, PeerKind, PeerRef};
use std::ops::Range;
use std::path::Path;
use tokio::fs::File;

mod album;
mod upload;

pub(super) const ALBUM_LIMIT: usize = 10;
// Match grammers 0.12 for small files, including any later album repair.
const PART_BYTES: u64 = 512 * 1024;
const BIG_FILE_SIZE: usize = 10 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AlbumClass {
    Visual,
    Document,
    Standalone,
}

pub(super) fn album_class(media_type: &str, send_mode: &str, file_name: &str) -> AlbumClass {
    // Telegram can treat a WebP document as a sticker and reject the whole
    // album (MEDIA_EMPTY), even with force_file. Two such files must split too.
    if media_type == "sticker"
        || Path::new(file_name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("webp") || ext.eq_ignore_ascii_case("tgs"))
    {
        AlbumClass::Standalone
    } else if matches!(
        (media_type, send_mode),
        ("image", "photo") | ("video", "video")
    ) {
        AlbumClass::Visual
    } else {
        AlbumClass::Document
    }
}

/// Preserve source order while separating incompatible Telegram album types.
pub(super) fn compatible_album_ranges<T>(
    items: &[T],
    class: impl Fn(&T) -> AlbumClass,
) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < items.len() {
        let current_class = class(&items[start]);
        let mut end = start + 1;
        while current_class != AlbumClass::Standalone
            && end < items.len()
            && end - start < ALBUM_LIMIT
            && class(&items[end]) == current_class
        {
            end += 1;
        }
        ranges.push(start..end);
        start = end;
    }
    ranges
}

#[derive(Debug, Clone)]
pub struct AccountUploadItem {
    pub message_id: i32,
    pub path: String,
    pub(crate) source_cover: Option<std::path::PathBuf>,
    pub(crate) video: Option<Video>,
    pub file_name: String,
    /// image, video, or file
    pub media_type: String,
    pub(crate) caption: Caption,
    /// photo, video, or document
    pub send_mode: String,
}

fn effective_send_mode<'a>(item: &'a AccountUploadItem, default_mode: &'a str) -> &'a str {
    if item.send_mode.trim().is_empty() {
        default_mode
    } else {
        item.send_mode.as_str()
    }
}

fn account_error(error: impl std::fmt::Display) -> Error {
    Error::Message(format!("Telegram 账号上传失败: {error}"))
}

fn target_peer_id(chat_id: &str, chat_type: &str) -> Result<PeerId> {
    let id = chat_id
        .trim()
        .parse::<i64>()
        .map_err(|_| Error::bad_request("发布目标群组编号无效"))?;
    let peer_id = PeerId::from_bot_api_dialog_id(id)
        .ok_or_else(|| Error::bad_request("发布目标群组编号无效"))?;
    let expected_kind = match chat_type {
        "group" => PeerKind::Chat,
        "supergroup" | "channel" => PeerKind::Channel,
        _ => return Err(Error::bad_request("发布目标会话类型无效")),
    };
    if peer_id.kind() != expected_kind {
        return Err(Error::bad_request("发布目标群组编号与会话类型不匹配"));
    }
    Ok(peer_id)
}

async fn authorized_client(
    account_id: i64,
) -> Result<(
    grammers_client::Client,
    std::sync::Arc<grammers_session::storages::SqliteSession>,
)> {
    let cfg = TgAccountModel::get_login_config(account_id).await?;
    let entry = login_pool::get_or_create(account_id, cfg.api_id, &cfg.session_path).await?;
    let mut session = entry.lock().await;
    session.expire_pending();
    if !session
        .client
        .is_authorized()
        .await
        .map_err(account_error)?
    {
        return Err(Error::Message(
            "上传账号尚未登录，请先完成 TG 账号登录".into(),
        ));
    }
    let client = session.client.clone();
    session.touch();
    Ok((client, session.session.clone()))
}

async fn resolve_target(
    client: &grammers_client::Client,
    session: &grammers_session::storages::SqliteSession,
    chat_id: &str,
    chat_type: &str,
) -> Result<PeerRef> {
    let peer_id = target_peer_id(chat_id, chat_type)?;
    let peer = task_chat::resolve(client, session, peer_id)
        .await
        .map_err(|error| {
            Error::Message(format!(
                "无法解析发布目标群组；请确认上传账号已加入并有发言权限: {error}"
            ))
        })?;
    // A queued upload may resume after the sender has lost posting rights.
    if task_chat::Access::from_peer(&peer)
        .map_err(|e| Error::Message(e.into()))?
        .read_only
    {
        return Err(Error::Message(task_chat::NO_SEND.into()));
    }
    peer.to_ref()
        .await
        .map_err(account_error)?
        .ok_or_else(|| Error::Message("无法取得发布目标群组 access hash".into()))
}

struct ItemUpload {
    uploaded: Uploaded,
    scope: Option<TransferScope>,
    file: File,
    metadata: std::fs::Metadata,
}

async fn upload_item_file(
    client: &grammers_client::Client,
    item: &AccountUploadItem,
) -> Result<ItemUpload> {
    let path = Path::new(&item.path);
    let mut file = File::open(path).await.map_err(account_error)?;
    let metadata = file.metadata().await.map_err(account_error)?;
    let size = usize::try_from(metadata.len()).map_err(account_error)?;
    let scope = current_scope(item.message_id, Phase::Uploading, Some(size as u64));
    if let Some(scope) = &scope {
        scope.start();
    }
    let progress = scope.as_ref().map(TransferScope::handle);
    // Use the rendered name, not the processed path's basename.
    let uploaded = if size > BIG_FILE_SIZE {
        upload::upload_big(
            client,
            &mut file,
            size,
            item.file_name.clone(),
            progress,
            upload_chunk_concurrency(),
        )
        .await?
    } else {
        // grammers calculates the ordered MD5 required for small uploads.
        let mut reader = ProgressReader::new(&mut file, progress);
        client
            .upload_stream(&mut reader, size, item.file_name.clone())
            .await
            .map_err(account_error)?
    };
    // The caller owns the scope until Telegram confirms the message or album.
    Ok(ItemUpload {
        uploaded,
        scope,
        file,
        metadata,
    })
}

pub(super) async fn send_account_text(
    account_id: i64,
    chat_id: &str,
    chat_type: &str,
    text: &Caption,
    reply_to: Option<i32>,
) -> SendResult<i32> {
    let (client, session) = authorized_client(account_id).await?;
    let peer = resolve_target(&client, &session, chat_id, chat_type).await?;
    let message = client
        .send_message(
            peer,
            InputMessage::new()
                .text(&text.text)
                .fmt_entities(text.account_entities())
                .reply_to(reply_to),
        )
        .await
        .map_err(account_error)
        .map_err(SendFailure::submitted)?;
    Ok(message.id())
}

fn check_account_receipt(
    item: &AccountUploadItem,
    position: usize,
    message: &grammers_client::message::Message,
) {
    use grammers_client::media::Media;
    use grammers_tl_types::enums::{Document, DocumentAttribute, Photo};
    let Some(info) = &item.video else { return };
    let Some(Media::Document(media)) = message.media() else {
        info.check_receipt("account", position, None, false);
        return;
    };
    let size = match media.raw.document.as_ref() {
        Some(Document::Document(doc)) if !media.is_animated() => {
            doc.attributes.iter().find_map(|attr| {
                let DocumentAttribute::Video(v) = attr else {
                    return None;
                };
                Some((u32::try_from(v.w).ok()?, u32::try_from(v.h).ok()?))
            })
        }
        _ => None,
    };
    let cover = matches!(media.raw.video_cover, Some(Photo::Photo(_)));
    info.check_receipt("account", position, size, cover);
}

pub(super) async fn send_account_one(
    account_id: i64,
    chat_id: &str,
    chat_type: &str,
    item: &AccountUploadItem,
    caption: &Caption,
    reply_to: Option<i32>,
    send_mode: &str,
) -> SendResult<i32> {
    let _permit = acquire(account_id).await?;
    let (client, session) = authorized_client(account_id).await?;
    let peer = resolve_target(&client, &session, chat_id, chat_type).await?;
    let (media, _scope) = album::prepare(&client, peer, item, send_mode).await?;
    let message = client
        .send_message(
            peer,
            InputMessage::new()
                .text(&caption.text)
                .fmt_entities(caption.account_entities())
                .reply_to(reply_to)
                .media(media),
        )
        .await
        .map_err(account_error)
        .map_err(SendFailure::submitted)?;
    check_account_receipt(item, 1, &message);
    Ok(message.id())
}

// Replies and re-uploaded forwards retain each item's caption. An explicit album
// title belongs only on the first message, even if its source had no caption.
pub(super) fn album_caption<'a>(
    caption: Option<&'a Caption>,
    index: usize,
    source: &'a Caption,
) -> &'a Caption {
    match caption {
        Some(first) if index == 0 => first,
        Some(_) => Caption::empty(),
        None => source,
    }
}

fn preparation_failure(index: usize, count: usize, error: Error) -> SendFailure {
    let position = index + 1;
    SendFailure::preparing(
        index,
        Error::Message(format!(
            "相册第 {position}/{count} 个文件准备失败，本组尚未发送。{error}"
        )),
    )
}

pub(super) async fn send_account_album(
    account_id: i64,
    chat_id: &str,
    chat_type: &str,
    items: &[AccountUploadItem],
    caption: Option<&Caption>,
    reply_to: Option<i32>,
    send_mode: &str,
) -> SendResult<Publication> {
    if items.is_empty() {
        return Err(Error::bad_request("不能发送空相册").into());
    }
    if items.len() > ALBUM_LIMIT {
        return Err(Error::bad_request("单次 Telegram 相册最多发送 10 个媒体").into());
    }
    if compatible_album_ranges(items, |item| {
        album_class(
            &item.media_type,
            effective_send_mode(item, send_mode),
            &item.file_name,
        )
    })
    .len()
        != 1
    {
        return Err(Error::bad_request("相册包含不兼容的媒体发送类型").into());
    }
    let _permit = acquire(account_id).await?;
    let (client, session) = authorized_client(account_id).await?;
    let peer = resolve_target(&client, &session, chat_id, chat_type).await?;
    let mut medias = Vec::with_capacity(items.len());
    let mut scopes = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        // Resolve temporary parts before starting the next file. Only the
        // send_album call below can publish a message.
        let position = index + 1;
        let started = std::time::Instant::now();
        let (media, scope) = album::prepare(&client, peer, item, send_mode)
            .await
            .map_err(|error| {
                tracing::warn!(
                    position,
                    count = items.len(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "Telegram 相册文件准备失败，未提交本组"
                );
                preparation_failure(index, items.len(), error)
            })?;
        tracing::info!(
            position,
            count = items.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "Telegram 已确认相册文件，等待整组发送"
        );
        let caption = album_caption(caption, index, &item.caption);
        medias.push(
            InputMedia::new()
                .media(media)
                .caption(&caption.text)
                .fmt_entities(caption.account_entities())
                .reply_to(reply_to),
        );
        scopes.push(scope);
    }
    let sent = client
        .send_album(peer, medias)
        .await
        .map_err(account_error)
        .map_err(SendFailure::submitted)?;
    drop(scopes);
    let ids = checked_receipts(
        items.len(),
        sent.iter().map(|message| message.as_ref().map(|m| m.id())),
    )
    .map_err(SendFailure::submitted)?;
    for (i, (item, message)) in items.iter().zip(&sent).enumerate() {
        if let Some(message) = message {
            check_account_receipt(item, i + 1, message);
        }
    }
    Ok(Publication::album(
        ids,
        sent.iter()
            .map(|entry| entry.as_ref()?.grouped_id().map(|id| id.to_string())),
        reply_to,
    ))
}

/// A missing position must never shift later Telegram IDs to a different source.
pub(super) fn checked_receipts(
    expected: usize,
    ids: impl IntoIterator<Item = Option<i32>>,
) -> Result<Vec<i32>> {
    let ids: Vec<_> = ids.into_iter().collect();
    let mut seen = std::collections::HashSet::new();
    if expected == 0
        || ids.len() != expected
        || ids
            .iter()
            .any(|id| !id.is_some_and(|id| id > 0 && seen.insert(id)))
    {
        return Err(Error::Message(
            "Telegram 发送回执缺失或不匹配，请核对目标群组后再继续".into(),
        ));
    }
    Ok(ids.into_iter().flatten().collect())
}

fn forward_error(error: grammers_mtsender::InvocationError) -> Error {
    if error.is("CHAT_FORWARDS_RESTRICTED") {
        Error::Message(task_chat::PROTECTED.into())
    } else if error.is("CHAT_WRITE_FORBIDDEN")
        || error.is("CHAT_SEND_*")
        || error.is("CHAT_ADMIN_REQUIRED")
        || error.is("USER_BANNED_IN_CHANNEL")
    {
        Error::Message(task_chat::NO_SEND.into())
    } else {
        Error::Message(format!(
            "Telegram 转发失败，重试前请核对目标群回执。{error}"
        ))
    }
}

/// Forward source messages without downloading or re-uploading their media.
pub(super) async fn forward_account_messages(
    account_id: i64,
    source_chat_id: &str,
    source_chat_type: &str,
    destination_chat_id: &str,
    destination_chat_type: &str,
    message_ids: &[i32],
) -> SendResult<Vec<i32>> {
    if message_ids.is_empty() {
        return Ok(Vec::new());
    }
    let source = TaskChat::load(
        account_id,
        target_peer_id(source_chat_id, source_chat_type)?,
    )
    .await
    .map_err(|reason| Error::Message(format!("转发账号无法读取来源会话。{reason}")))?;
    if source.access.protected {
        return Err(Error::Message(task_chat::PROTECTED.into()).into());
    }
    let destination = TaskChat::load(
        account_id,
        target_peer_id(destination_chat_id, destination_chat_type)?,
    )
    .await
    .map_err(|reason| Error::Message(format!("无法读取转发目标。{reason}")))?;
    if destination.access.read_only {
        return Err(Error::Message(task_chat::NO_SEND.into()).into());
    }
    let forwarded = source
        .client
        .forward_messages(destination.peer, message_ids, source.peer)
        .await
        .map_err(forward_error)
        .map_err(SendFailure::submitted)?;
    checked_receipts(
        message_ids.len(),
        forwarded
            .into_iter()
            .map(|message| message.map(|item| item.id())),
    )
    .map_err(SendFailure::submitted)
}

#[cfg(test)]
mod tests {
    use super::{album_class, compatible_album_ranges};

    #[test]
    fn account_album_places_the_shared_title_once_and_does_not_change_forwards() {
        let sources = ["", "", "", "", "#旅行"];
        let captions = |title: Option<&str>| {
            let title = title.map(super::Caption::plain);
            sources
                .iter()
                .enumerate()
                .map(|(index, text)| {
                    super::album_caption(title.as_ref(), index, &super::Caption::plain(text))
                        .text
                        .clone()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(captions(Some("#旅行")), ["#旅行", "", "", "", ""]);
        assert_eq!(captions(None), sources);
        assert_eq!(captions(Some("")), [""; 5]);
    }

    #[test]
    fn albums_separate_documents_from_photos_and_videos_without_reordering() {
        let items = [
            ("image", "photo"),
            ("video", "video"),
            ("image", "document"),
            ("file", "document"),
            ("image", "photo"),
        ];
        let ranges = compatible_album_ranges(&items, |(kind, mode)| album_class(kind, mode, ""));
        assert_eq!(ranges, vec![0..2, 2..4, 4..5]);
    }

    #[test]
    fn albums_limit_ten_members_and_allow_empty_input() {
        let items = vec![("image", "photo"); 21];
        assert_eq!(
            compatible_album_ranges(&items, |(kind, mode)| album_class(kind, mode, "")),
            vec![0..10, 10..20, 20..21]
        );
        assert!(
            compatible_album_ranges::<(&str, &str)>(&[], |(kind, mode)| album_class(
                kind, mode, ""
            ))
            .is_empty()
        );
    }

    #[test]
    fn receipts_require_exact_positive_distinct_ids_in_every_position() {
        use super::checked_receipts;
        assert_eq!(checked_receipts(2, [Some(10), Some(11)]).unwrap(), [10, 11]);
        for ids in [
            vec![Some(10)],
            vec![None, Some(10)],
            vec![Some(0), Some(11)],
            vec![Some(10), Some(10)],
            vec![Some(1), Some(2), Some(3)],
        ] {
            assert!(checked_receipts(2, ids).is_err());
        }
    }
}
