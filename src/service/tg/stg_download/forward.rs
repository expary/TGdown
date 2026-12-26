//! Decide before the first send. A missing Telegram receipt or a network error
//! is never a reason to start a second upload.
use super::source::{check_download_source, ensure_message_peer, media_info, peer_ref};
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadRecord, TgDownloadTask, TgMediaItem};
use crate::service::tg::{
    media_pipeline::needs_primary,
    task_chat::{self, Access, TaskChat},
};

// Keep a Telegram album on one transport. This runs on one filtered group,
// so a single restricted post never changes the route of unrelated messages.
pub(super) fn group_transport(items: &mut [TgMediaItem]) {
    if items.iter().any(|item| item.direct_forward_restricted) {
        for item in items {
            item.direct_forward_restricted = true;
        }
    }
}

fn upload_for_target(access: Access, items: &[TgMediaItem], can_reference: bool) -> Result<bool> {
    if items.iter().any(|item| !access.allows(&item.media_type)) {
        return Err(Error::Message(task_chat::NO_SEND.into()));
    }
    // Protection on the receiving chat pertains to its outgoing content. This
    // app chooses a fresh upload for eligible incoming media in that case.
    if items
        .iter()
        .any(|i| i.media_type == "message" && (!can_reference || i.direct_forward_restricted))
    {
        return Err(Error::Message(
            "来源含无法直接转发的纯文字消息。纯文字没有可下载的文件，请在模板中只选择所需媒体类型。".into(),
        ));
    }
    Ok((access.protected || !can_reference)
        && items.iter().any(|item| item.media_type != "message"))
}

pub(super) async fn plan(task: &TgDownloadTask, items: &[TgMediaItem]) -> Result<bool> {
    if task.rules.publish_mode != "forward" || items.is_empty() {
        return Ok(false);
    }
    let (account, id, kind) = super::resources::destination(task)
        .ok_or_else(|| Error::Message("缺少转发目标群组或频道".into()))?;
    let target = TaskChat::load(account, peer_ref(id, kind)?)
        .await
        .map_err(|e| Error::Message(format!("读取转发目标失败。{e}")))?;
    // No need to resolve the reader's chat in a second account when every
    // selected post already requires a file transfer.
    let can_reference = if items.iter().all(|i| i.direct_forward_restricted) {
        false
    } else if account == task.account_id || target.access.read_only {
        true
    } else {
        target
            .can_reference_source(peer_ref(task.peer_id, &task.chat_type)?)
            .await
            .map_err(|e| Error::Message(format!("核对转发账号失败。{e}")))?
    };
    upload_for_target(target.access, items, can_reference)
}

// A previously downloaded file can survive a pause or a settings change.
// Before sending, recheck the source and every unconfirmed attachment.
pub(super) async fn check_batch(task: &TgDownloadTask, batch: &[TgDownloadRecord]) -> Result<()> {
    let id = peer_ref(task.peer_id, &task.chat_type)?;
    let source = TaskChat::load(task.account_id, id)
        .await
        .map_err(|e| Error::Message(format!("核对来源会话失败。{e}")))?;
    let pending = batch
        .iter()
        .filter(|r| needs_primary(r, &task.rules))
        .collect::<Vec<_>>();
    for chunk in pending.chunks(100) {
        let ids = chunk.iter().map(|r| r.message_id).collect::<Vec<_>>();
        let messages = source
            .client
            .get_messages_by_id(source.peer, &ids)
            .await
            .map_err(|e| Error::Message(task_chat::read_error(&e).into()))?;
        if messages.len() != chunk.len() {
            return Err(Error::Message("来源消息不完整，已停止上传".into()));
        }
        for (record, message) in chunk.iter().zip(messages) {
            let message = message.ok_or_else(|| {
                Error::Message(format!(
                    "来源消息 {} 已不可用，已停止上传",
                    record.message_id
                ))
            })?;
            ensure_message_peer(id, message.peer_id())?;
            let (_, kind, size, identity) = message
                .media()
                .as_ref()
                .and_then(media_info)
                .ok_or_else(|| Error::Message("来源附件已不可用，已停止上传".into()))?;
            check_download_source(
                record,
                message.id(),
                message.grouped_id(),
                identity,
                &kind,
                size,
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::tg::test_fixtures::media_item;

    #[test]
    fn protected_text_is_not_queued_as_a_file_or_sent_as_an_empty_message() {
        let mut text = media_item(2, "text");
        text.media_type = "message".into();
        text.direct_forward_restricted = true;
        assert!(upload_for_target(Access::default(), &[text], true)
            .unwrap_err()
            .to_string()
            .contains("纯文字"));
    }

    #[test]
    fn only_a_writable_protected_target_requests_media_uploads() {
        let video = media_item(1, "caption");
        let mut text = media_item(2, "text");
        text.media_type = "message".into();
        let mut access = Access::default();
        assert!(!upload_for_target(access, std::slice::from_ref(&video), true).unwrap());
        assert!(upload_for_target(access, std::slice::from_ref(&video), false).unwrap());
        assert!(upload_for_target(access, std::slice::from_ref(&text), false).is_err());
        access.protected = true;
        assert!(!upload_for_target(access, std::slice::from_ref(&text), true).unwrap());
        assert!(upload_for_target(access, &[text, video.clone()], true).unwrap());
        access.read_only = true;
        let err = upload_for_target(access, &[video], true).unwrap_err();
        assert!(err.to_string().contains(task_chat::NO_SEND));
    }
}
