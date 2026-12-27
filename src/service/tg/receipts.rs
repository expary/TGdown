//! Receipt identity is scoped to a destination. Legacy cover references are
//! associations, never proof of another upload. Keep invalid evidence intact
//! and distinguish it from an empty list that can still be sent.
use crate::common::error::{Error, Result};
use crate::model::tg::args::atg_download::{TgDownloadRecord as Record, TgDownloadTask};
use crate::model::tg::args::atg_download_template::TgTemplateRules;
use std::collections::{HashMap, HashSet};

/// One Telegram response. Only a common ID returned for every member proves
/// an album. Missing metadata must never cause a delivered request to retry.
#[derive(Debug)]
pub(super) struct Publication {
    pub ids: Vec<i32>,
    pub album_id: Option<String>,
}

impl Publication {
    pub fn single(id: i32) -> Self {
        Self {
            ids: vec![id],
            album_id: None,
        }
    }

    pub fn album(
        ids: Vec<i32>,
        groups: impl ExactSizeIterator<Item = Option<String>>,
        reply_to: Option<i32>,
    ) -> Self {
        let mut groups = groups;
        let album_id = (ids.len() >= 2 && groups.len() == ids.len())
            .then(|| groups.next().flatten())
            .flatten()
            .filter(|id| !id.trim().is_empty() && groups.all(|g| g.as_ref() == Some(id)));
        if let Some(album) = &album_id {
            tracing::info!(%album, count=ids.len(), first=ids[0], ?reply_to, "Telegram 已确认整组相册");
        } else {
            tracing::warn!(
                count = ids.len(),
                ?reply_to,
                "Telegram 消息已确认，未返回一致的相册编号，保留回执且不重发"
            );
        }
        Self { ids, album_id }
    }
}

pub(super) fn confirmed(ids: &[i32]) -> bool {
    match ids {
        [] => false,
        [id] => *id > 0,
        _ => {
            let mut seen = HashSet::new();
            ids.iter().all(|&id| id > 0 && seen.insert(id))
        }
    }
}

pub(super) fn associated(r: &Record, cover_reply: bool) -> bool {
    cover_reply
        && r.media_type != "video"
        && r.cover_published
        && !r.cover_image_confirmed
        && !r.cover_image_reply
}

pub(super) fn preview_confirmed(r: &Record) -> bool {
    r.preview_published && r.preview_root_message_id.is_some_and(|id| id > 0)
}

#[derive(Clone, Copy)]
pub(super) struct Scope {
    // None is the primary chat. A template may change the preview chat.
    preview_chat: Option<i64>,
    cover_reply: bool,
}

impl Scope {
    pub(super) fn new(rules: &TgTemplateRules, primary: Option<&str>) -> Self {
        Self::from_chats(
            primary,
            rules.preview_target_chat_id.as_deref(),
            &rules.publish_mode,
        )
    }

    fn from_chats(primary: Option<&str>, preview: Option<&str>, mode: &str) -> Self {
        let chat = |s: Option<&str>| s.and_then(|id| id.trim().parse::<i64>().ok());
        let (main, preview) = (chat(primary), chat(preview));
        Self {
            preview_chat: (main.is_none() || main != preview).then_some(preview.unwrap_or(0)),
            cover_reply: mode == "cover_reply",
        }
    }

    pub(super) fn for_task(task: &TgDownloadTask) -> Self {
        Self::new(&task.rules, task.target_chat_id.as_deref())
    }
}

// A message number is unique only in its destination chat.
type Key = (Option<i64>, i32);
fn keys(r: &Record, scope: Scope) -> impl Iterator<Item = Key> + '_ {
    r.published_message_ids
        .iter()
        .filter(move |_| !associated(r, scope.cover_reply))
        .chain(&r.cover_message_ids)
        .map(|&id| (None, id))
        .chain(
            r.preview_root_message_id
                .iter()
                .chain(&r.preview_frame_message_ids)
                .map(move |&id| (scope.preview_chat, id)),
        )
}

fn conflict(source: i32) -> Error {
    Error::Message(format!(
        "来源消息 {source} 的回执无效或消息号重复，请人工核对目标群组和消息号。已保留文件和进度"
    ))
}

// A selected original may be pending. Its own receipt must be distinct
// from the cover, even for old snapshots that have no cover owner.
fn valid_image_reply(r: &Record) -> bool {
    if !r.cover_image_reply {
        return true;
    }
    if r.media_type != "image" || r.cover_image_confirmed {
        return false;
    }
    match r.published_message_ids.as_slice() {
        [] => true,
        [id] => r.cover_published && r.publish_root_message_id.is_some_and(|root| root != *id),
        _ => false,
    }
}

fn check_record(r: &Record, preview: bool) -> Result<()> {
    if (!r.published_message_ids.is_empty() && !confirmed(&r.published_message_ids))
        || (r.cover_image_confirmed && r.published_message_ids.is_empty())
        || !valid_image_reply(r)
        || r.publish_root_message_id.is_some_and(|id| id <= 0)
        || r.preview_root_message_id.is_some_and(|id| id <= 0)
        || (preview
            && (r.preview_published
                || (r.preview_frames_sent > 0 && r.preview_reply_to_message_id.is_none()))
            && r.preview_root_message_id.is_none())
        || (r.published_album_id.is_some() && r.published_message_ids.is_empty())
        || (r.preview_album_id.is_some() && r.preview_root_message_id.is_none())
        || r.preview_reply_to_message_id.is_some_and(|root| {
            !preview
                || r.media_type != "video"
                || r.grouped_id.is_none()
                || root <= 0
                || r.preview_frames_sent != r.preview_frame_message_ids.len()
                || r.preview_published != r.preview_root_message_id.is_some()
        })
        || r.preview_frame_message_ids.len() > r.preview_frames_sent
    {
        return Err(conflict(r.message_id));
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Index(HashMap<Key, i32>);

impl Index {
    pub(super) fn build<'a>(
        task: &TgDownloadTask,
        records: impl IntoIterator<Item = &'a Record>,
    ) -> Result<Self> {
        let mut index = Self::default();
        let current = Scope::for_task(task);
        // A daily limit can divide one source album across multiple days.
        // Each delivery must refer to its own real frame in the preview chat.
        let mut parents = HashMap::new();
        for r in records {
            let (scope, preview) = match task.delivery_window(r.message_id) {
                Some(window) => (
                    Scope::from_chats(
                        task.target_chat_id.as_deref(),
                        window.preview_target_chat_id.as_deref(),
                        &window.publish_mode,
                    ),
                    window.preview_enabled,
                ),
                None => (current, task.rules.preview_enabled),
            };
            check_record(r, preview)?;
            if let Some(root) = r.preview_reply_to_message_id {
                let delivery = (
                    scope.preview_chat,
                    r.grouped_id,
                    r.publish_root_message_id,
                    root,
                );
                let (_, found) = parents.entry(delivery).or_insert((r.message_id, false));
                *found |= r.preview_frame_message_ids.first() == Some(&root);
            }
            for key in keys(r, scope) {
                if key.1 <= 0 || index.0.insert(key, r.message_id).is_some() {
                    return Err(conflict(r.message_id));
                }
            }
        }
        if let Some((source, _)) = parents.values().find(|(_, found)| !*found) {
            return Err(conflict(*source));
        }
        Ok(index)
    }

    /// Acknowledgements only grow. Validate the entire update before installing
    /// new keys, so a bad last reply cannot partially change the index.
    pub(super) fn extend(&mut self, task: &TgDownloadTask, batch: &[Record]) -> Result<()> {
        let updates = Self::build(task, batch)?;
        for (key, &source) in &updates.0 {
            if self.0.get(key).is_some_and(|&old| old != source) {
                return Err(conflict(source));
            }
        }
        self.0.extend(updates.0);
        Ok(())
    }
}

pub(super) fn validate<'a>(
    task: &TgDownloadTask,
    records: impl IntoIterator<Item = &'a Record>,
) -> Result<()> {
    Index::build(task, records).map(drop)
}

/// Validate a successful network response before mutating the send copy.
/// Include old title roots even when the original snapshot didn't store an owner.
pub(super) fn check_new(
    batch: &[Record],
    ids: &[i32],
    preview: bool,
    destinations: Scope,
) -> Result<()> {
    let scope = if preview {
        destinations.preview_chat
    } else {
        None
    };
    if !confirmed(ids)
        || batch.iter().any(|r| {
            (scope.is_none()
                && r.publish_root_message_id
                    .is_some_and(|root| ids.contains(&root)))
                || keys(r, destinations).any(|(other, id)| scope == other && ids.contains(&id))
        })
    {
        return Err(Error::Message(
            "Telegram 返回重复或无效的消息号，请人工核对目标群组和消息号，已保留整组文件".into(),
        ));
    }
    Ok(())
}
