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
    use super::super::{recovery::restore_snapshot, registry, task_list, task_resources};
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
        records: std::sync::Arc::new(
            vec![
                download_record(20, None, "video", vec![18]),
                download_record(19, None, "message", vec![]),
            ]
            .into(),
        ),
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
    registry::test_tasks().await.insert(task_id, state);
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
    let removed = registry::test_tasks().await.remove(&task_id).unwrap();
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
