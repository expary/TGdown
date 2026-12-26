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
    state.records = Arc::new(vec![
        download_record(1, None, "video", vec![91, 92]),
        download_record(2, None, "video", vec![]),
        download_record(3, None, "image", vec![]),
    ]);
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
    for view in [TaskView::Full, TaskView::Analysis, TaskView::Workplace] {
        let mut micros = Vec::new();
        let mut bytes = 0;
        for _ in 0..7 {
            let now = std::time::Instant::now();
            let response = task_list(VQuery(TgTaskListQuery {
                view,
                page: Some(1),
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
            }
        }
        micros.sort_unstable();
        println!("{view:?} bytes={bytes} median_us={}", micros[3]);
    }
    registry::test_tasks().await.clear();
}
