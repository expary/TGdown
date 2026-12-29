use super::super::{task_list, tests::running_state};
use super::*;
use crate::service::prelude::{IntoResponse, VQuery};
use crate::service::tg::test_fixtures::download_record;
fn sample(id: i64, time: &str, status: &str) -> DownloadTaskState {
    let mut s = running_state();
    s.task.task_id = id;
    s.task.status = status.into();
    s.task.created_at = time.into();
    s.created_instant = chrono::DateTime::parse_from_rfc3339(time).ok();
    s
}
#[test]
fn chronological_order_precedes_workplace_page_boundaries() {
    let rows = [
        "2026-01-10T10:00:00+08:00",
        "2026-01-10T04:00:00Z",
        "legacy",
        "2026-01-10T05:00:00Z",
        "2026-01-10T06:00:00Z",
        "2026-01-10T06:00:00Z",
        "2026-01-10T07:00:00Z",
    ];
    let tasks = rows
        .into_iter()
        .enumerate()
        .map(|(n, time)| {
            let id = n as i64 + 1;
            (
                id,
                sample(id, time, if id == 2 { "running" } else { "completed" }),
            )
        })
        .collect();
    let query = |view, page| {
        Selection::capture(
            &tasks,
            TgTaskListQuery {
                view,
                page: Some(page),
                ..Default::default()
            },
        )
        .finish()
    };
    let first = query(TaskView::Workplace, 1);
    let ids = |page: &Summary| {
        page.list
            .iter()
            .map(|r| r.task_id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&first), ["7", "6", "5", "4", "2"]);
    assert_eq!(first.total, 7);
    let last = query(TaskView::Workplace, usize::MAX);
    assert_eq!(last.page, 2);
    assert_eq!(ids(&last), ["1", "3"]);
    let active = query(TaskView::Analysis, 1);
    assert_eq!(active.counts["completed"], 6);
    assert_eq!(ids(&active), ["2"]);
    assert!(serde_json::to_value(active).unwrap()["list"][0]
        .get("rules")
        .is_none());
}
#[test]
fn confirmation_counts_are_versioned_and_independent_of_download_counts() {
    let mut state = sample(1, "now", "error");
    state.task.target_count = 3;
    state.task.downloaded_count = 3;
    state.task.rules.publish_mode = "single".into();
    state.task.rules.preview_enabled = true;
    state.records = Arc::new(
        vec![
            download_record(1, None, "video", vec![91, 92]),
            download_record(2, None, "video", vec![]),
            download_record(3, None, "image", vec![]),
        ]
        .into(),
    );
    let row = |s: &DownloadTaskState| SummaryRow::new(&s.task).finish(1, Receipts::capture(s));
    let first = row(&state);
    assert_eq!(
        (first.published_count, first.publish_total),
        (Some(1), Some(3))
    );
    assert_eq!(
        (first.preview_count, first.preview_total),
        (Some(0), Some(2))
    );
    let old = Receipts::capture(&state);
    let records = state.record_version.edit(&mut state.records);
    records[1].preview_published = true;
    records[1].preview_root_message_id = Some(510);
    records[1].published_message_ids.push(93);
    let second = row(&state);
    assert_eq!(old.read().confirmed, 1);
    assert_eq!(
        (second.published_count, second.preview_count),
        (Some(2), Some(1))
    );
    state.task.rules.publish_mode = "forward".into();
    state.task.rules.preview_enabled = false;
    assert_eq!(row(&state).forwarded_count, Some(2));
    state.record_version.edit(&mut state.records)[2]
        .published_message_ids
        .push(94);
    assert_eq!(row(&state).forwarded_count, Some(3));
    let restored = super::super::recovery::restore_snapshot(state.snapshot());
    assert_eq!(row(&restored).forwarded_count, Some(3));
}
#[tokio::test]
#[ignore = "run alone: local 300-task response size and handler timing comparison"]
async fn profile_dashboard_queries() {
    let mut tasks = registry::test_tasks().await;
    assert!(tasks.is_empty());
    for id in 1..=300 {
        tasks.insert(id, sample(id, "2026-01-01T00:00:00Z", "completed"));
    }
    drop(tasks);
    for view in [
        TaskView::Full,
        TaskView::Analysis,
        TaskView::Workplace,
        TaskView::Download,
    ] {
        let mut micros = Vec::new();
        let mut bytes = 0;
        for _ in 0..7 {
            let now = std::time::Instant::now();
            let response = task_list(VQuery(TgTaskListQuery {
                view,
                page: Some(1),
                ..Default::default()
            }))
            .await
            .into_response();
            let body = axum::body::to_bytes(response.into_body(), 1_000_000)
                .await
                .unwrap();
            micros.push(now.elapsed().as_micros());
            bytes = body.len();
            let data = serde_json::from_slice::<serde_json::Value>(&body).unwrap();
            let rows = data["data"]["list"].as_array().unwrap();
            match view {
                TaskView::Full => assert_eq!(rows.len(), 300),
                TaskView::Analysis => assert!(rows.is_empty()),
                TaskView::Workplace => assert_eq!(rows.len(), 5),
                TaskView::Download => assert_eq!(rows.len(), 20),
            }
        }
        micros.sort_unstable();
        println!("{view:?} bytes={bytes} median_us={}", micros[3]);
    }
    registry::test_tasks().await.clear();
}

#[cfg(feature = "sqlite")]
#[tokio::test]
#[ignore = "run alone with lowmem and TGDOWN_DATABASE_URL=sqlite::memory:"]
async fn sqlite_completed_history_is_loaded_only_for_detail_and_never_rewritten() {
    use super::super::{commands, restore_tasks, runner};
    use sea_orm::ConnectionTrait;
    let databases = &crate::config::APPCOFIG.databases;
    assert!(databases.len() == 1 && databases[0].uri == "sqlite::memory:");
    let db = crate::db::DB_WRITE().await;
    assert_eq!(db.get_database_backend(), sea_orm::DbBackend::Sqlite);
    assert!(TgDownloadPersistence::load_all().await.unwrap().is_empty());
    let id = 38001;
    let mut original = sample(id, "2026-01-01T01:10:00Z", "completed").snapshot();
    original.task.monitor = false;
    original.task.rules.publish_mode = "forward".into();
    original.task.target_count = 65;
    original.task.downloaded_count = 65;
    original.records = Arc::new(
        (1..=65)
            .map(|n| download_record(n, None, "video", vec![n + 500]))
            .collect(),
    );
    original.last_scanned_message_id = Some(65);
    TgDownloadPersistence::save_state(&original).await.unwrap();
    let mut paused = original.clone();
    paused.task.task_id = id + 1;
    paused.task.status = "paused".into();
    paused.pause_requested = true;
    paused.last_scanned_message_id = Some(15);
    paused.pending_scan_through = Some(65);
    TgDownloadPersistence::save_state(&paused).await.unwrap();
    db.execute_unprepared(
        "INSERT INTO tg_download_task_state (task_id,snapshot_json) VALUES (0,'broken')",
    )
    .await
    .unwrap();
    restore_tasks().await.unwrap();
    assert!(runner::ready_ids().await.is_empty());
    let list = list_tasks().await.list;
    assert_eq!(list.len(), 2);
    let item = list.iter().find(|item| item.task.task_id == id).unwrap();
    assert_eq!(item.forwarded_count, Some(65));
    assert_eq!(item.task.status, "completed");
    let workplace = summary(TgTaskListQuery {
        view: TaskView::Workplace,
        page: Some(1),
        ..Default::default()
    })
    .await;
    assert_eq!(workplace.counts["completed"], 1);
    assert_eq!(workplace.total, 2);
    assert!(workplace.list.iter().all(|r| r.forwarded_count == Some(65)));
    let frozen = registry::task_snapshot(id + 1).await.unwrap();
    assert_eq!(frozen.records, original.records);
    assert_eq!(frozen.pending_scan_through, Some(65));
    assert_eq!(frozen.last_scanned_message_id, Some(15));
    assert_eq!(
        registry::read(id + 1, |s| s.record_positions[&65])
            .await
            .unwrap(),
        64
    );
    for _ in 0..2 {
        let full = detail(id).await.unwrap();
        assert_eq!(full.records, original.records);
        assert_eq!(full.task.record_version, item.task.record_version);
        registry::read(id, |s| {
            assert_eq!(s.archived.unwrap().record_count, 65);
            assert!(s.records.is_empty() && s.record_positions.is_empty());
            assert!(s.writable_snapshot().is_err());
        })
        .await
        .unwrap();
    }
    assert!(commands::pause(id).await.is_err());
    assert!(commands::resume(id).await.is_err());
    assert_eq!(
        TgDownloadPersistence::load_one(id).await.unwrap().records,
        original.records
    );
    db.execute_unprepared("DELETE FROM tg_download_task_part WHERE task_id=38001 AND part_num=1")
        .await
        .unwrap();
    assert!(detail(id).await.is_err());
    assert_eq!(list_tasks().await.list.len(), 2);
    commands::delete(id).await.unwrap();
    assert!(detail(id).await.is_err());
    assert!(TgDownloadPersistence::load_one(id).await.is_err());
    assert_eq!(detail(id + 1).await.unwrap().records, original.records);
    commands::delete(id + 1).await.unwrap();
    assert!(list_tasks().await.list.is_empty());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
#[ignore = "run alone with lowmem and TGDOWN_DATABASE_URL=sqlite::memory:"]
async fn sqlite_idle_monitor_details_and_resume_use_the_same_durable_version() {
    use super::super::{checkpoint::CHECKPOINTS, recovery::restore_snapshot};
    let db = &crate::config::APPCOFIG.databases;
    assert!(db.len() == 1 && db[0].uri == "sqlite::memory:");
    assert!(TgDownloadPersistence::load_all().await.unwrap().is_empty());
    let id = 88007;
    let mut original = sample(id, "2026-01-01T01:10:00Z", "paused").snapshot();
    original.task.monitor = true;
    original.task.rules.publish_mode = "individual".into();
    original.task.target_count = 65;
    original.task.downloaded_count = 65;
    original.pause_requested = true;
    original.last_scanned_message_id = Some(65);
    original.records = Arc::new(
        (1..=65)
            .map(|i| download_record(i, None, "video", vec![i + 500]))
            .collect(),
    );
    TgDownloadPersistence::save_state(&original).await.unwrap();
    let saved = TgDownloadPersistence::load_one(id).await.unwrap();
    registry::register(restore_snapshot(saved)).await.unwrap();
    assert!(registry::read(id, |s| s.archived.is_some()).await.unwrap());
    let mut bad = original.clone();
    Arc::make_mut(&mut bad.records)[8].published_message_ids = vec![9001];
    TgDownloadPersistence::save_state(&bad).await.unwrap();
    assert!(detail(id).await.is_err());
    assert!(CHECKPOINTS.control(id, false).await.is_err());
    assert_eq!(
        TgDownloadPersistence::load_one(id).await.unwrap().records,
        bad.records
    );
    TgDownloadPersistence::save_state(&original).await.unwrap();
    let (a, b) = tokio::join!(detail(id), detail(id));
    assert_eq!(a.unwrap().records, original.records);
    assert_eq!(b.unwrap().records, original.records);
    assert!(registry::read(id, |s| s.records.is_empty()).await.unwrap());
    let writer = registry::lock_task(id).await.unwrap();
    let mut resume = Box::pin(CHECKPOINTS.control(id, false));
    assert!(futures::poll!(&mut resume).is_pending());
    let mut late = Box::pin(detail(id));
    assert!(futures::poll!(&mut late).is_pending());
    assert_eq!(list_tasks().await.list[0].task.status, "paused");
    drop(writer);
    assert_eq!(resume.await.unwrap().status, "pending");
    assert!(late.await.is_err());
    assert_eq!(detail(id).await.unwrap().records, original.records);
    assert_eq!(
        CHECKPOINTS.control(id, true).await.unwrap().status,
        "paused"
    );
    let writer = registry::lock_task(id).await.unwrap();
    let mut deletion = Box::pin(CHECKPOINTS.delete(id));
    assert!(futures::poll!(&mut deletion).is_pending());
    let mut late = Box::pin(detail(id));
    assert!(futures::poll!(&mut late).is_pending());
    drop(writer);
    deletion.await.unwrap();
    assert!(late.await.is_err());
    assert!(list_tasks().await.list.is_empty());
}

#[test]
fn details_page_records_and_relations_independently_and_keep_global_receipts() {
    let mut state = sample(6001, "2026-01-01T00:00:00Z", "running");
    state.task.rules.publish_mode = "forward".into();
    let first = i64::MAX - 1000;
    let records = Arc::new(
        (1..=5000)
            .map(|n| {
                let group = first + i64::from((n - 1) / 5);
                let mut row = download_record(
                    n,
                    Some(group),
                    "video",
                    if n <= 4998 { vec![n + 10000] } else { vec![] },
                );
                row.size = Some(42);
                row.reply_to_message_id = (n > 1).then_some(if n == 5000 { 6000 } else { n - 1 });
                row.forward_via_upload = n >= 4998;
                row.publish_in_progress = n == 4999;
                if n == 5000 {
                    row.error = Some("failed".into());
                }
                row
            })
            .collect(),
    );
    let detail = TgDownloadTaskDetail {
        task: state.task_view(),
        records,
    };
    let page = |query: TgTaskDetailQuery| {
        serde_json::to_value(detail_page(detail.clone(), query)).unwrap()
    };
    let query = |p| TgTaskDetailQuery {
        task_id: 6001,
        page: Some(p),
        ..Default::default()
    };
    let one = page(query(1));
    let encoded = serde_json::to_vec(&one).unwrap().len();
    eprintln!(
        "5000 message response: full={} page={encoded}",
        serde_json::to_vec(&detail).unwrap().len()
    );
    assert!(encoded < 20000);
    assert_eq!(one["total"], 5000);
    assert_eq!(one["matched"], 5000);
    assert_eq!(one["records"].as_array().unwrap().len(), 10);
    assert_eq!(one["album_total"], 1000);
    assert_eq!(one["album_items"], 5000);
    assert_eq!(one["albums"].as_array().unwrap().len(), 10);
    assert_eq!(one["albums"][0]["group_id"], first.to_string());
    assert_eq!(one["albums"][0]["total_size"], 210);
    assert_eq!(one["album_sizes"][first.to_string()], 5);
    assert_eq!(one["reply_total"], 4999);
    assert_eq!(one["replies"].as_array().unwrap().len(), 10);
    assert_eq!(one["delivery"]["confirmed"], 4998);
    assert_eq!(one["delivery"]["failed"], 1);
    assert_eq!(one["delivery"]["uncertain"], 1);
    assert_eq!(one["delivery"]["upload"]["confirmed"], 1);
    let last = page(TgTaskDetailQuery {
        album_page: Some(usize::MAX),
        reply_page: Some(usize::MAX),
        ..query(usize::MAX)
    });
    assert_eq!(last["page"], 500);
    assert_eq!(last["album_page"], 100);
    assert_eq!(last["reply_page"], 500);
    assert_eq!(last["records"][0]["message_id"], 4991);
    assert_eq!(last["albums"][0]["group_id"], (first + 990).to_string());
    assert_eq!(last["replies"][8]["target_exists"], false);
    assert!(last["reply_targets"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!(4990)));
    let filtered = page(TgTaskDetailQuery {
        grouped_id: Some(first + 150),
        ..query(300)
    });
    assert_eq!(filtered["matched"], 5);
    assert_eq!(filtered["page"], 1);
    assert_eq!(filtered["delivery"], one["delivery"]);
    assert_eq!(filtered["records"][0]["message_id"], 751);
    let chain = page(TgTaskDetailQuery {
        reply_to_message_id: Some(2000),
        ..query(1)
    });
    assert_eq!(chain["matched"], 2);
    assert_eq!(chain["records"][1]["message_id"], 2001);
    let absent = page(TgTaskDetailQuery {
        reply_to_message_id: Some(9000),
        ..query(9)
    });
    assert_eq!(absent["page"], 1);
    assert_eq!(absent["matched"], 0);
    assert_eq!(absent["records"], serde_json::json!([]));
}

#[tokio::test]
async fn task_cards_limit_response_and_search_all_pages_and_keep_open_detail() {
    // Use a distinctive query prefix so parallel tests' tasks stay independent.
    let prefix = "cards84-";
    let query = |page, keyword: &str| TgTaskListQuery {
        view: TaskView::Download,
        page: Some(page),
        keyword: Some(keyword.to_owned()),
        selected_task_id: Some(840001),
        ..Default::default()
    };
    let mut next = 1;
    for total in [20, 100, 500] {
        {
            let mut tasks = registry::test_tasks().await;
            for i in next..=total {
                let id = 840000 + i;
                let mut s = sample(id, "2026-01-01T00:00:00Z", "completed");
                s.task.template_name = Some(format!("{prefix}{i:03}"));
                s.task.account_id = 840000 + i;
                s.task.download_threads = 6;
                s.task.rules.publish_mode = "forward".into();
                s.task.rules.caption_template = "very long".repeat(100);
                s.records = Arc::new(vec![download_record(1, None, "video", vec![1])].into());
                tasks.insert(id, s);
            }
        }
        next = total + 1;
        let reply = task_list(VQuery(query(1, prefix))).await.into_response();
        let body = axum::body::to_bytes(reply.into_body(), 20000)
            .await
            .unwrap();
        eprintln!(
            "{total} tasks, 20 cards and selected header: {} B",
            body.len()
        );
        let value = serde_json::from_slice::<serde_json::Value>(&body).unwrap();
        let data = &value["data"];
        assert_eq!(data["total"], total);
        assert_eq!(data["list"].as_array().unwrap().len(), 20);
        let row = &data["list"][0];
        assert_eq!(row["task_id"], (840000 + total).to_string());
        assert_eq!(row["forwarded_count"], 1);
        assert_eq!(row["download_threads"], 6);
        assert!(row["rules"].get("caption_template").is_none() && row.get("records").is_none());
        if total > 20 {
            assert_eq!(data["selected"]["task_id"], "840001");
            assert_eq!(data["selected"]["download_threads"], 6);
        } else {
            assert!(data.get("selected").is_none());
        }
    }
    let last = serde_json::to_value(download_page(query(999, prefix)).await).unwrap();
    assert_eq!(last["page"], 25);
    assert_eq!(last["list"][19]["task_id"], "840001");
    let found = serde_json::to_value(download_page(query(8, "CARDS84-062")).await).unwrap();
    assert_eq!(found["page"], 1);
    assert_eq!(found["total"], 1);
    assert_eq!(found["list"][0]["task_id"], "840062");
    let alias = serde_json::to_value(
        download_page(TgTaskListQuery {
            account_ids: Some("840499".into()),
            ..query(1, "某账号")
        })
        .await,
    )
    .unwrap();
    assert_eq!(alias["list"][0]["task_id"], "840499");
    registry::test_tasks()
        .await
        .retain(|id, _| !(840001..=840500).contains(id));
}

#[tokio::test]
async fn http_pagination_is_opt_in_and_query_ids_are_not_floats() {
    use axum::extract::Query;
    use validator::Validate;
    let id = 603300;
    let mut s = sample(id, "2026-01-01T00:00:00Z", "paused");
    s.records = Arc::new(
        (1..=13)
            .map(|n| download_record(n, Some(i64::MAX), "video", vec![]))
            .collect(),
    );
    registry::test_tasks().await.insert(id, s);
    let parse = |suffix: &str| {
        Query::<TgTaskDetailQuery>::try_from_uri(
            &format!("/tasks/detail?task_id={id}{suffix}")
                .parse()
                .unwrap(),
        )
        .unwrap()
        .0
    };
    let query = parse("&page=2&grouped_id=9223372036854775807");
    assert_eq!(query.grouped_id, Some(i64::MAX));
    assert!(parse("&page=0").validate().is_err());
    for (input, len) in [(parse(""), 13), (query, 3)] {
        let response = super::super::task_detail(VQuery(input))
            .await
            .into_response();
        let body = axum::body::to_bytes(response.into_body(), 32000)
            .await
            .unwrap();
        let json = serde_json::from_slice::<serde_json::Value>(&body).unwrap();
        let data = &json["data"];
        assert_eq!(data["records"].as_array().unwrap().len(), len);
        assert_eq!(data.get("page").is_some(), len == 3);
        assert_eq!(data["records"][0]["grouped_id"], i64::MAX.to_string());
    }
    let conflict = parse("&grouped_id=1&reply_to_message_id=2");
    let reply = super::super::task_detail(VQuery(conflict))
        .await
        .into_response();
    assert_eq!(reply.status(), axum::http::StatusCode::BAD_REQUEST);
    let list = Query::<TgTaskListQuery>::try_from_uri(
        &"/tasks?view=download&page=1&account_ids=1%2C2&selected_task_id=603300"
            .parse()
            .unwrap(),
    )
    .unwrap()
    .0;
    assert_eq!(list.selected_task_id, Some(id));
    assert_eq!(list.account_ids.as_deref(), Some("1,2"));
    registry::test_tasks().await.remove(&id);
}
