//! Resource counts are independent of the task's scan window and cursor.
use super::{registry::DOWNLOAD_TASKS, source::peer_ref};
use crate::common::error::{Error, Result};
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
    task_id: i64,
    #[serde(default)]
    refresh: bool,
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

pub(super) async fn overview(arg: ResourceQuery) -> Result<GroupOverview> {
    let snapshot = DOWNLOAD_TASKS
        .lock()
        .await
        .get(&arg.task_id)
        .map(|state| (state.task.clone(), state.resources.clone()));
    match snapshot {
        Some((task, cache)) => {
            let (titles, data) =
                tokio::join!(titles(&task), cache.get(arg.refresh, inspect(&task)));
            Ok(data.overview(titles))
        }
        None => Err(Error::not_found("任务不存在")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::tg::test_fixtures::filter_task;
    use grammers_tl_types::types::messages::SearchCounter as Counter;

    fn counter(filter: MessagesFilter, count: i32, inexact: bool) -> SearchCounter {
        SearchCounter::Counter(Counter {
            filter,
            count,
            inexact,
        })
    }

    #[test]
    fn counters_are_typed_not_positional_and_missing_is_not_zero() {
        let mut reply = vec![
            counter(InputMessagesFilterVideo, 12, true),
            counter(InputMessagesFilterDocument, 0, false),
        ];
        assert_eq!(counts(reply.clone()), None);
        reply.push(counter(InputMessagesFilterPhotos, 8, false));
        assert_eq!(
            counts(reply.clone()),
            Some(Counts {
                photos: 8,
                videos: 12,
                documents: 0,
                inexact: true
            })
        );
        reply.push(counter(InputMessagesFilterVideo, 1, false));
        assert_eq!(counts(reply), None);
        assert_eq!(
            counts(vec![
                counter(InputMessagesFilterPhotos, -1, false),
                counter(InputMessagesFilterDocument, 0, false),
                counter(InputMessagesFilterVideo, 0, false)
            ]),
            None
        );
    }

    #[test]
    fn reads_the_task_destination_only() {
        let mut task = filter_task();
        assert_eq!(
            destination(&task),
            Some((task.account_id, task.peer_id, "channel"))
        );
        task.rules.publish_mode = "forward".into();
        task.upload_account_id = Some(9);
        assert!(destination(&task).is_none());
        task.target_chat_id = Some("-123".into());
        task.target_chat_type = Some("group".into());
        assert_eq!(destination(&task), Some((9, -123, "group")));
        task.rules.preview_enabled = true;
        task.rules.preview_account_id = Some(7);
        task.rules.preview_target_chat_id = Some("-321".into());
        task.rules.preview_target_chat_type = Some("group".into());
        task.rules.publish_mode = "none".into();
        assert_eq!(destination(&task), Some((7, -321, "group")));
        task.upload_mode = "bot".into();
        assert!(destination(&task).is_none());
    }

    #[tokio::test]
    async fn verify_empty_and_incomplete_counters_before_showing_zero() {
        let empty = Counts {
            photos: 0,
            videos: 0,
            documents: 0,
            inexact: false,
        };
        let resolved = checked_counts(Some(empty.clone()), async {
            Ok([(23, false), (710, true), (7, false)])
        })
        .await
        .unwrap();
        assert_eq!(
            resolved,
            Counts {
                photos: 23,
                videos: 710,
                documents: 7,
                inexact: true
            }
        );
        assert_eq!(
            checked_counts(Some(resolved.clone()), async { panic!("redundant search") }).await,
            Ok(resolved)
        );
        assert_eq!(
            checked_counts(None, async { Ok([(0, false); 3]) }).await,
            Ok(empty.clone())
        );
        assert_eq!(
            checked_counts(Some(empty), async { Err(TIMED_OUT) }).await,
            Err(TIMED_OUT)
        );
    }

    #[test]
    fn search_total_uses_the_full_total_and_rejects_uncertain_zero() {
        use grammers_tl_types::types::messages::MessagesSlice;
        let slice = |count, inexact| {
            Messages::Slice(MessagesSlice {
                count,
                inexact,
                next_rate: None,
                offset_id_offset: None,
                search_flood: None,
                messages: vec![],
                topics: vec![],
                chats: vec![],
                users: vec![],
            })
        };
        assert_eq!(search_total(slice(7850, true)), Ok((7850, true)));
        assert_eq!(search_total(slice(0, false)), Ok((0, false)));
        assert_eq!(search_total(slice(0, true)), Err(MISSING));
        assert_eq!(search_total(slice(-1, false)), Err(MISSING));
    }

    #[test]
    fn unavailable_destination_never_inherits_the_source_count_or_title() {
        let source = Side {
            title: Some("source".into()),
            counts: Some(Counts {
                photos: 23,
                videos: 44,
                documents: 6,
                inexact: false,
            }),
            protected: Some(false),
            ..Default::default()
        };
        let data = ResourceSnapshot {
            source: source.clone(),
            target: Some(Side::unavailable(TIMED_OUT)),
            checked_at: 123,
        }
        .overview((None, Some("target".into())));
        assert_eq!(data.source_counts, source.counts);
        assert_eq!(data.source_title, source.title);
        assert_eq!(data.target_title.as_deref(), Some("target"));
        assert_eq!(data.target_error, Some(TIMED_OUT));
        assert!(data.counts.is_none() && data.target_protected.is_none());
        let local = ResourceSnapshot {
            source,
            target: None,
            checked_at: 123,
        }
        .overview((None, None));
        assert_eq!(local.counts, local.source_counts);
    }

    #[tokio::test]
    async fn refresh_retries_an_automatic_failure_but_coalesces_fast_repeat_clicks() {
        let cache = ResourceCache::default();
        let failed = cache
            .get(false, async {
                ResourceSnapshot {
                    source: Side::unavailable(TIMED_OUT),
                    ..Default::default()
                }
            })
            .await;
        assert_eq!(
            cache.get(false, async { panic!("automatic query") }).await,
            failed
        );
        let fresh = cache
            .get(true, async {
                ResourceSnapshot {
                    checked_at: 456,
                    ..Default::default()
                }
            })
            .await;
        assert_eq!(fresh.checked_at, 456);
        assert_eq!(
            cache.get(true, async { panic!("rapid repeat") }).await,
            fresh
        );
        cache.0.lock().await.as_mut().unwrap().at -= Duration::from_secs(4);
        assert_eq!(
            cache
                .get(true, async { ResourceSnapshot::default() })
                .await
                .checked_at,
            0
        );
    }

    #[tokio::test]
    async fn concurrent_views_share_a_single_request_even_on_failure() {
        let cache = ResourceCache::default();
        let first = cache.get(false, async {
            tokio::task::yield_now().await;
            ResourceSnapshot {
                source: Side::unavailable(TIMED_OUT),
                ..Default::default()
            }
        });
        let second = cache.get(true, async { panic!("duplicate query") });
        let (a, b) = tokio::join!(biased; first, second);
        assert_eq!(a, b);
        assert_eq!(a.source.error, Some(TIMED_OUT));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    #[ignore = "run alone with lowmem and TGDOWN_DATABASE_URL=sqlite::memory:"]
    async fn overview_uses_the_correct_account_and_keeps_task_state() {
        use super::super::{recovery::restore_snapshot, task_list, task_resources};
        use crate::model::tg::download_persistence::DownloadSnapshot;
        use crate::service::tg::test_fixtures::download_record;
        use axum::body::to_bytes;
        use sea_orm::ConnectionTrait;
        let databases = &crate::config::APPCOFIG.databases;
        assert!(databases.len() == 1 && databases[0].uri == "sqlite::memory:");
        let db = DB_WRITE().await;
        db.execute_unprepared("CREATE TABLE IF NOT EXISTS tg_group_cache (account_id INTEGER PRIMARY KEY, snapshot TEXT NOT NULL)").await.unwrap();
        for (id, peer, title) in [(2, -123, "来源群"), (8, -456, "发布频道")] {
            let snapshot = serde_json::json!([{"peer_id":peer.to_string(),"chat_type":"group","title":title,"username":"","joined":true}]);
            db.execute_unprepared(&format!(
                "INSERT INTO tg_group_cache (account_id,snapshot) VALUES ({id},'{snapshot}')"
            ))
            .await
            .unwrap();
        }
        let mut task = filter_task();
        task.status = "paused".into();
        task.chat_type = "group".into();
        task.peer_id = -123;
        task.upload_account_id = Some(8);
        task.target_chat_id = Some("-456".into());
        task.target_chat_type = Some("group".into());
        task.rules.publish_mode = "forward".into();
        task.target_count = 2;
        task.downloaded_count = 2;
        let task_id = task.task_id;
        let snapshot = DownloadSnapshot {
            task,
            records: std::sync::Arc::new(vec![
                download_record(20, None, "video", vec![18]),
                download_record(19, None, "message", vec![]),
            ]),
            last_scanned_message_id: Some(21),
            pending_scan_through: None,
            history_scan: None,
            pause_requested: true,
        };
        let state = restore_snapshot(snapshot);
        let expected = Counts {
            photos: 9,
            videos: 6,
            documents: 5,
            inexact: false,
        };
        state
            .resources
            .get(false, async {
                ResourceSnapshot {
                    source: Side {
                        counts: Some(Counts {
                            photos: 90,
                            videos: 80,
                            documents: 2,
                            inexact: true,
                        }),
                        protected: Some(false),
                        ..Side::default()
                    },
                    target: Some(Side {
                        counts: Some(expected),
                        protected: Some(true),
                        read_only: Some(false),
                        ..Side::default()
                    }),
                    checked_at: 12,
                }
            })
            .await;
        DOWNLOAD_TASKS.lock().await.insert(task_id, state);
        let response = task_resources(VQuery(ResourceQuery {
            task_id,
            refresh: false,
        }))
        .await
        .into_response();
        assert_eq!(response.status(), 200);
        let bytes = to_bytes(response.into_body(), 16384).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            body["data"],
            serde_json::json!({"source_title":"来源群","target_title":"发布频道","source_counts":{"photos":90,"videos":80,"documents":2,"inexact":true},"source_protected":false,"target_protected":true,"target_read_only":false,"sender_can_reference_source":null,"source_error":null,"target_error":null,"checked_at":12,"counts":{"photos":9,"videos":6,"documents":5,"inexact":false}})
        );
        let bytes = to_bytes(
            task_list(VQuery(Default::default()))
                .await
                .into_response()
                .into_body(),
            16384,
        )
        .await
        .unwrap();
        let list: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(list["data"]["list"][0]["forwarded_count"], 1);
        let removed = DOWNLOAD_TASKS.lock().await.remove(&task_id).unwrap();
        assert_eq!(removed.last_scanned_message_id, Some(21));
        assert_eq!(removed.records.len(), 2);
        assert!(removed.pause_requested);
        let response = task_resources(VQuery(ResourceQuery {
            task_id,
            refresh: false,
        }))
        .await
        .into_response();
        assert_eq!(response.status(), 404);
    }
}
