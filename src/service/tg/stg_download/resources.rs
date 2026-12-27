//! Resource counts are independent of the task's scan window and cursor.
use super::source::{destination, peer_ref};
use crate::common::ser::i64_to_string;
use crate::model::tg::args::atg_download::TgDownloadTask;
use crate::service::prelude::*;
use crate::service::tg::{
    stg_login::cached_groups,
    task_chat::{read_error, TaskChat},
};
use grammers_tl_types::{
    enums::{
        messages::{Messages, SearchCounter},
        MessagesFilter,
        MessagesFilter::*,
    },
    functions::messages::{GetSearchCounters, Search},
};
use serde::Serialize;
use std::future::Future;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use validator::Validate;

#[derive(Clone, Debug, PartialEq, Serialize)]
struct Counts {
    photos: u32,
    videos: u32,
    documents: u32,
    inexact: bool,
}

// A missing or partial response must never be reported as an empty group.
fn counts(counters: Vec<SearchCounter>) -> Option<Counts> {
    let (mut photos, mut videos, mut documents) = (None, None, None);
    let mut inexact = false;
    for SearchCounter::Counter(item) in counters {
        let slot = match item.filter {
            InputMessagesFilterPhotos => &mut photos,
            InputMessagesFilterVideo => &mut videos,
            InputMessagesFilterDocument => &mut documents,
            _ => continue,
        };
        if slot.replace(u32::try_from(item.count).ok()?).is_some() {
            return None;
        }
        inexact |= item.inexact;
    }
    Some(Counts {
        photos: photos?,
        videos: videos?,
        documents: documents?,
        inexact,
    })
}

type QueryResult<T> = std::result::Result<T, &'static str>;
const MISSING: &str = "统计结果不完整，请刷新重试";
const TIMED_OUT: &str = "统计超时，请刷新重试";

// The count on a slice is the server's full search total. Do not mistake
// the number of messages in the first page for the size of a channel.
fn search_total(reply: Messages) -> QueryResult<(u32, bool)> {
    let (count, inexact, received) = match reply {
        Messages::Messages(m) => return Ok((m.messages.len() as u32, false)),
        Messages::Slice(m) => (m.count, m.inexact, m.messages.len()),
        Messages::ChannelMessages(m) => (m.count, m.inexact, m.messages.len()),
        Messages::NotModified(_) => return Err(MISSING),
    };
    let count = u32::try_from(count).map_err(|_| MISSING)?;
    if (count as usize) < received || (count == 0 && inexact) {
        return Err(MISSING);
    }
    Ok((count, inexact))
}

async fn search_count(chat: &TaskChat, filter: MessagesFilter) -> QueryResult<(u32, bool)> {
    // Request one match only. No media is downloaded or posted by the dashboard.
    let reply = chat
        .client
        .invoke(&Search {
            peer: chat.peer.into(),
            q: String::new(),
            from_id: None,
            saved_peer_id: None,
            saved_reaction: None,
            top_msg_id: None,
            filter,
            min_date: 0,
            max_date: 0,
            offset_id: 0,
            add_offset: 0,
            limit: 1,
            max_id: 0,
            min_id: 0,
            hash: 0,
        })
        .await
        .map_err(|e| read_error(&e))?;
    search_total(reply)
}

async fn checked_counts(
    fast: Option<Counts>,
    verify: impl Future<Output = QueryResult<[(u32, bool); 3]>>,
) -> QueryResult<Counts> {
    if let Some(counts) = fast.filter(|c| c.photos != 0 || c.videos != 0 || c.documents != 0) {
        return Ok(counts);
    }
    // An empty counter reply is ambiguous, especially for basic groups. Only
    // show zero after all three independent searches succeeded.
    let [(photos, p), (videos, v), (documents, d)] = verify.await?;
    Ok(Counts {
        photos,
        videos,
        documents,
        inexact: p || v || d,
    })
}

async fn fetch(chat: &TaskChat) -> QueryResult<Counts> {
    let counters = chat
        .client
        .invoke(&GetSearchCounters {
            peer: chat.peer.into(),
            saved_peer_id: None,
            top_msg_id: None,
            filters: vec![
                InputMessagesFilterPhotos,
                InputMessagesFilterVideo,
                InputMessagesFilterDocument,
            ],
        })
        .await;
    let fast = match counters {
        Ok(items) => counts(items),
        Err(e)
            if e.is("METHOD_INVALID")
                || e.is("INPUT_FILTER_INVALID")
                || e.is("FILTER_NOT_SUPPORTED") =>
        {
            None
        }
        Err(e) => return Err(read_error(&e)),
    };
    checked_counts(fast, async {
        let (photos, videos, files) = tokio::try_join!(
            search_count(chat, InputMessagesFilterPhotos),
            search_count(chat, InputMessagesFilterVideo),
            search_count(chat, InputMessagesFilterDocument),
        )?;
        Ok([photos, videos, files])
    })
    .await
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Side {
    title: Option<String>,
    counts: Option<Counts>,
    error: Option<&'static str>,
    protected: Option<bool>,
    read_only: Option<bool>,
    sender_can_reference_source: Option<bool>,
}

impl Side {
    fn unavailable(error: &'static str) -> Self {
        Self {
            error: Some(error),
            ..Self::default()
        }
    }
}

async fn read_side(
    (account, id, kind): (i64, i64, &str),
    other_source: Option<grammers_session::types::PeerId>,
) -> Side {
    let Ok(peer) = peer_ref(id, kind) else {
        return Side::unavailable("群组或频道信息无效");
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(9);
    let chat = match tokio::time::timeout_at(deadline, TaskChat::load(account, peer)).await {
        Ok(Ok(chat)) => chat,
        Ok(Err(reason)) => return Side::unavailable(reason),
        Err(_) => return Side::unavailable(TIMED_OUT),
    };
    // Checking direct-forward eligibility cannot invalidate successful counters.
    let (fetch_result, sender_can_reference_source) =
        tokio::join!(tokio::time::timeout_at(deadline, fetch(&chat)), async {
            let source = other_source?;
            tokio::time::timeout_at(deadline, chat.can_reference_source(source))
                .await
                .ok()?
                .ok()
        });
    let result = fetch_result.unwrap_or(Err(TIMED_OUT));
    let (counts, error) = match result {
        Ok(n) => (Some(n), None),
        Err(reason) => (None, Some(reason)),
    };
    Side {
        title: chat.title,
        counts,
        error,
        protected: Some(chat.access.protected),
        read_only: Some(chat.access.read_only),
        sender_can_reference_source,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct ResourceSnapshot {
    source: Side,
    target: Option<Side>,
    checked_at: i64,
}

async fn inspect(task: &TgDownloadTask) -> ResourceSnapshot {
    let source = (task.account_id, task.peer_id, task.chat_type.as_str());
    let has_target = task.rules.publish_mode != "none" || task.rules.preview_enabled;
    let (source, target) = match destination(task) {
        _ if !has_target => (read_side(source, None).await, None),
        Some(to) if to == source => {
            let info = read_side(source, None).await;
            (info.clone(), Some(info))
        }
        Some(to) => {
            let other_source = if task.rules.publish_mode == "forward" && to.0 != task.account_id {
                peer_ref(task.peer_id, &task.chat_type).ok()
            } else {
                None
            };
            let (from, to) = tokio::join!(read_side(source, None), read_side(to, other_source));
            (from, Some(to))
        }
        None => {
            let reason = if task.upload_mode == "bot" {
                "Bot 无法读取群历史"
            } else {
                "缺少目标群组或频道信息"
            };
            (
                read_side(source, None).await,
                Some(Side::unavailable(reason)),
            )
        }
    };
    ResourceSnapshot {
        source,
        target,
        checked_at: chrono::Utc::now().timestamp_millis(),
    }
}

// Single-flight per task, independent from the transfer and persistence locks.
#[derive(Default)]
pub(super) struct ResourceCache(Mutex<Option<CachedResources>>);

struct CachedResources {
    at: Instant,
    manual: bool,
    value: ResourceSnapshot,
}

impl ResourceCache {
    async fn get(
        &self,
        refresh: bool,
        load: impl Future<Output = ResourceSnapshot>,
    ) -> ResourceSnapshot {
        let started = Instant::now();
        let mut cache = self.0.lock().await;
        if let Some(CachedResources { at, manual, value }) = cache.as_ref() {
            let ttl = if refresh {
                // Retry immediately after an automatic response, but coalesce
                // overlapping requests and rapid repeat clicks.
                if *manual {
                    3
                } else {
                    0
                }
            } else if value.source.error.is_some()
                || value.target.as_ref().is_some_and(|s| s.error.is_some())
            {
                15
            } else {
                60
            };
            if *at >= started || at.elapsed() < Duration::from_secs(ttl) {
                return value.clone();
            }
        }
        let value = load.await;
        *cache = Some(CachedResources {
            at: Instant::now(),
            manual: refresh,
            value: value.clone(),
        });
        value
    }
}

#[derive(Deserialize, Validate)]
pub struct ResourceQuery {
    #[serde(with = "i64_to_string")]
    pub(super) task_id: i64,
    #[serde(default)]
    pub(super) refresh: bool,
}

#[derive(Serialize)]
pub(super) struct GroupOverview {
    source_title: Option<String>,
    target_title: Option<String>,
    // Compatibility: destination for publishing tasks, source for local downloads.
    counts: Option<Counts>,
    source_counts: Option<Counts>,
    source_error: Option<&'static str>,
    target_error: Option<&'static str>,
    source_protected: Option<bool>,
    target_protected: Option<bool>,
    target_read_only: Option<bool>,
    sender_can_reference_source: Option<bool>,
    checked_at: i64,
}

impl ResourceSnapshot {
    fn overview(self, (from, to): (Option<String>, Option<String>)) -> GroupOverview {
        let source = self.source;
        let counts = self.target.as_ref().unwrap_or(&source).counts.clone();
        let target = self.target.unwrap_or_default();
        GroupOverview {
            source_title: source.title.or(from),
            target_title: target.title.or(to),
            counts,
            source_counts: source.counts,
            source_error: source.error,
            target_error: target.error,
            source_protected: source.protected,
            target_protected: target.protected,
            target_read_only: target.read_only,
            sender_can_reference_source: target.sender_can_reference_source,
            checked_at: self.checked_at,
        }
    }
}

// Read existing group names only. Never refresh an account's whole dialog list here.
async fn titles(task: &TgDownloadTask) -> (Option<String>, Option<String>) {
    let db = DB_WRITE().await;
    let source = cached_groups(db, task.account_id)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let from = source
        .iter()
        .find(|chat| chat.peer_id == task.peer_id)
        .map(|chat| chat.title.clone());
    let Some((account, peer, _)) = destination(task) else {
        return (from, None);
    };
    let chats = if account == task.account_id {
        source
    } else {
        cached_groups(db, account)
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
    };
    let to = chats
        .into_iter()
        .find(|chat| chat.peer_id == peer)
        .map(|chat| chat.title);
    (from, to)
}

pub(super) async fn overview(
    task: &TgDownloadTask,
    cache: &ResourceCache,
    refresh: bool,
) -> GroupOverview {
    let (titles, data) = tokio::join!(titles(task), cache.get(refresh, inspect(task)));
    data.overview(titles)
}

#[cfg(test)]
mod tests;
