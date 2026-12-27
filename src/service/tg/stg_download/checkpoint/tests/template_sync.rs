use super::*;
use crate::model::tg::args::atg_download_template::TgDownloadTemplate;
use crate::service::tg::stg_download::{delivery, recovery, template_sync};

fn album(id: i64) -> DownloadSnapshot {
    let mut task = filter_task();
    task.task_id = id;
    task.template_id = Some(id);
    task.template_name = Some("已发布的相册".into());
    task.order = "asc".into();
    task.rules.download_mode = "history".into();
    task.rules.backfill_mode = "all".into();
    task.rules.publish_mode = "album".into();
    task.rules.group_mode = "album".into();
    task.rules.preview_enabled = true;
    task.rules.preview_target_chat_id = Some("-322".into());
    task.rules.preview_target_chat_type = Some("group".into());
    task.upload_account_id = Some(20);
    task.target_chat_id = Some("-321".into());
    task.target_chat_type = Some("group".into());
    task.monitor = false;
    task.target_count = 5;
    task.downloaded_count = 5;
    task.status = "completed".into();
    let mut snapshot = DownloadTaskState::new(task).snapshot();
    snapshot.last_scanned_message_id = Some(35371);
    snapshot.records = Arc::new(
        (0..5)
            .map(|i| {
                let mut r = download_record(35367 + i, Some(10), "video", vec![109 + i]);
                r.preview_root_message_id = Some(109 + i);
                r.preview_published = true;
                r
            })
            .collect(),
    );
    snapshot
}

fn edited(snapshot: &DownloadSnapshot, mode: &str) -> TgDownloadTemplate {
    let task = &snapshot.task;
    let mut rules = task.rules.clone();
    rules.download_mode = mode.into();
    rules.caption_mode = "template".into();
    rules.caption_template = "新标题".into();
    rules.cleanup_local_files = true;
    TgDownloadTemplate {
        revision: format!("rev-{mode}"),
        unavailable_reason: None,
        id: task.template_id.unwrap(),
        name: "更新的模板".into(),
        remark: None,
        initial_limit: 100,
        order: "desc".into(),
        media_types: vec!["video".into()],
        caption_keywords: vec!["视频".into()],
        rules,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

async fn install(snapshot: &DownloadSnapshot) -> Checkpoints<Store> {
    let cp = Checkpoints(Store::default());
    cp.0.save(Write::Create, snapshot).await.unwrap();
    registry::register(restore_snapshot(cp.0.durable()))
        .await
        .unwrap();
    cp
}

#[tokio::test]
async fn completed_album_wakes_from_committed_cursor_without_republishing_or_cleaning_history() {
    for (id, mode) in [(-31001, "both"), (-31002, "monitor")] {
        let snapshot = album(id);
        let cp = install(&snapshot).await;
        let old = registry::read(id, |s| {
            assert!(s.archived.is_some());
            s.record_version.token
        })
        .await
        .unwrap();
        let revised = Arc::new(edited(&snapshot, mode));
        assert_eq!(registry::queue_template(revised.clone()).await, [id]);
        assert!(cp.sync_template(id).await.unwrap());
        let saved = cp.0.durable();
        assert_eq!(saved.task.status, "monitoring");
        assert_eq!(saved.task.limit, 100);
        assert_eq!(saved.task.order, "desc");
        assert_eq!(saved.task.caption_keywords, ["视频"]);
        assert_eq!(saved.task.upload_account_id, Some(20));
        assert_eq!(saved.task.target_chat_id, snapshot.task.target_chat_id);
        assert_eq!(saved.task.downloaded_count, 5);
        assert_eq!(saved.task.target_count, 5);
        assert!(snapshot.records.iter().eq(saved.records.iter()));
        assert!(delivery::plan_batches(&saved.task, &saved.records).is_empty());
        assert!(registry::queue_template(revised).await.is_empty());
        assert_eq!(cp.0.attempts(), [Write::Create, Write::Template]);
        registry::read(id, |s| {
            assert!(s.archived.is_none());
            assert_ne!(s.record_version.token, old);
            assert_eq!(s.record_positions.len(), 5);
            assert!(s.template_update().is_none());
        })
        .await
        .unwrap();
        let mut restored = restore_snapshot(saved);
        let cycle = state::admit(&mut restored).unwrap();
        assert_eq!(cycle.after_message_id, Some(35371));
        assert!(!cycle.seed_monitor_cursor);
        assert!(cycle.was_monitoring);
        remove(id).await;
    }
}

#[tokio::test]
async fn history_only_edit_keeps_cold_history_and_switching_off_monitor_prevents_rewind() {
    let id = -31003;
    let mut snapshot = album(id);
    snapshot.last_scanned_message_id = None;
    let cp = install(&snapshot).await;
    for (mode, ready) in [("history", false), ("both", true), ("history", false)] {
        registry::queue_template(Arc::new(edited(&snapshot, mode))).await;
        assert_eq!(cp.sync_template(id).await.unwrap(), ready);
        let saved = cp.0.durable();
        assert_eq!(saved.last_scanned_message_id, Some(35371));
        assert_eq!(saved.task.template_history.len(), 1);
        assert_eq!(saved.records.len(), 5);
        assert_eq!(saved.task.monitor, ready);
        assert_eq!(
            registry::read(id, |s| s.archived.is_none()).await.unwrap(),
            ready
        );
        assert_eq!(runner::ready_ids().await.contains(&id), ready);
    }
    remove(id).await;
}

#[tokio::test]
async fn paused_and_stopped_tasks_do_not_start_on_save_or_resume_initial_history_again() {
    for (id, status) in [(-31004, "paused"), (-31005, "error")] {
        let mut snapshot = album(id);
        snapshot.pause_requested = status == "paused";
        snapshot.task.status = status.into();
        snapshot.task.monitor = true;
        snapshot.task.rules.download_mode = "both".into();
        let cp = install(&snapshot).await;
        registry::queue_template(Arc::new(edited(&snapshot, "history"))).await;
        assert!(!cp.sync_template(id).await.unwrap());
        assert_eq!(cp.0.durable().task.status, status);
        assert!(!runner::ready_ids().await.contains(&id));
        assert_eq!(cp.control(id, false).await.unwrap().status, "completed");
        assert!(!runner::ready_ids().await.contains(&id));
        remove(id).await;
    }
}

#[tokio::test]
async fn frozen_or_running_batch_finishes_once_before_the_latest_revision_takes_effect() {
    let id = -31006;
    let mut snapshot = album(id);
    snapshot.task.status = "pending".into();
    snapshot.pending_scan_through = Some(35371);
    snapshot.last_scanned_message_id = None;
    let cp = install(&snapshot).await;
    registry::queue_template(Arc::new(edited(&snapshot, "monitor"))).await;
    assert!(!cp.sync_template(id).await.unwrap());
    let cycle = registry::update(id, |s| Ok(state::admit(s)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cycle.task.rules.download_mode, "history");
    assert_eq!(cycle.pending_scan_through, Some(35371));
    registry::queue_template(Arc::new(edited(&snapshot, "both"))).await;
    assert!(!cp.sync_template(id).await.unwrap());
    assert!(registry::read(id, |s| s
        .template_update()
        .unwrap()
        .message
        .contains("批次"))
    .await
    .unwrap());
    cp.finish(id, Ok(Some(35371)), false, |_, _| Ok(()))
        .await
        .unwrap();
    assert!(!runner::ready_ids().await.contains(&id));
    assert!(cp.sync_template(id).await.unwrap());
    assert_eq!(cp.0.durable().task.rules.download_mode, "both");
    assert_eq!(
        cp.0.attempts(),
        [Write::Create, Write::Finish, Write::Template]
    );
    remove(id).await;
}

#[tokio::test]
async fn failed_change_preserves_prior_state_and_lost_reply_requires_matching_disk() {
    for (id, fault) in [(-31007, Fault::Reject), (-31008, Fault::LoseReply)] {
        let snapshot = album(id);
        let cp = install(&snapshot).await;
        cp.0.fail(Write::Template, fault);
        registry::queue_template(Arc::new(edited(&snapshot, "both"))).await;
        let first = cp.sync_template(id).await;
        if fault == Fault::Reject {
            assert!(first.is_err());
            assert!(!runner::ready_ids().await.contains(&id));
            assert_eq!(cp.0.durable().task.status, "completed");
            assert!(registry::read(id, |s| s
                .template_update()
                .unwrap()
                .message
                .contains("自动重试"))
            .await
            .unwrap());
            assert!(cp.sync_template(id).await.unwrap());
        } else {
            assert!(first.unwrap());
        }
        assert_eq!(cp.0.durable().task.status, "monitoring");
        assert!(runner::ready_ids().await.contains(&id));
        remove(id).await;
    }
}

#[tokio::test]
async fn missing_bot_or_echo_target_holds_only_the_affected_task_until_a_compatible_save() {
    let id = -31009;
    let mut snapshot = album(id);
    snapshot.task.status = "monitoring".into();
    snapshot.task.monitor = true;
    snapshot.task.rules.download_mode = "both".into();
    let cp = install(&snapshot).await;
    for (bot, reason) in [(true, "未绑定机器人"), (false, "来源会话")] {
        let mut invalid = edited(&snapshot, "monitor");
        if bot {
            invalid.rules.upload_mode = "bot".into();
        } else {
            invalid.rules.preview_target_chat_id = Some(snapshot.task.peer_id.to_string());
        }
        registry::queue_template(Arc::new(invalid)).await;
        assert!(!cp.sync_template(id).await.unwrap());
        assert!(registry::read(id, |s| s
            .template_update()
            .unwrap()
            .message
            .contains(reason))
        .await
        .unwrap());
        assert!(!runner::ready_ids().await.contains(&id));
        assert_eq!(cp.0.attempts(), [Write::Create]);
    }
    registry::queue_template(Arc::new(edited(&snapshot, "both"))).await;
    assert!(cp.sync_template(id).await.unwrap());
    assert_eq!(cp.0.durable().task.upload_account_id, Some(20));
    remove(id).await;
}

#[test]
fn changed_preview_destination_scopes_old_receipts_and_does_not_extend_a_settled_album() {
    let mut snapshot = album(-31010);
    let mut change = edited(&snapshot, "both");
    change.rules.preview_target_chat_id = Some("-777".into());
    assert!(template_sync::apply(&mut snapshot, &change).unwrap());
    let mut rows = snapshot.records.iter().cloned().collect::<Vec<_>>();
    let new = download_record(35372, Some(10), "video", vec![]);
    rows.push(new);
    let plans = delivery::publish_batches(&snapshot.task, &rows.clone().into());
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].len(), 1);
    assert_eq!(plans[0][0].message_id, 35372);
    rows[5].preview_root_message_id = Some(109);
    rows[5].preview_published = true;
    rows[5].published_message_ids = vec![114];
    snapshot.records = Arc::new(rows.clone().into());
    let restored = recovery::normalize_snapshot(snapshot.clone());
    assert_eq!(restored.task.status, "monitoring");
    let counts = registry::ReceiptCounts::read(&restored.records, &restored.task);
    assert_eq!(
        (counts.previews, counts.confirmed, counts.videos),
        (6, 6, 6)
    );
    snapshot.task.rules.preview_target_chat_id = Some("-322".into());
    assert_eq!(recovery::normalize_snapshot(snapshot).task.status, "error");
}

#[test]
fn enabling_original_replies_does_not_requeue_skipped_photos() {
    let mut snapshot = album(-31014);
    snapshot.task.rules.publish_mode = "cover_reply".into();
    snapshot.task.rules.cover_source = "video".into();
    for (index, row) in Arc::make_mut(&mut snapshot.records).iter_mut().enumerate() {
        row.cover_published = true;
        row.cover_frames_sent = 1;
        row.publish_root_message_id = Some(108);
        if index == 0 {
            row.cover_message_ids = vec![108];
        } else {
            row.media_type = "image".into();
            row.published_message_ids.clear();
            row.preview_published = false;
            row.preview_root_message_id = None;
        }
    }
    let mut change = edited(&snapshot, "both");
    change.media_types.push("image".into());
    change.rules.cover_source = "video_reply".into();
    change.rules.cover_count = 2;
    change.rules.cover_reply_image_limit = Some(3);
    template_sync::apply(&mut snapshot, &change).unwrap();
    let restored = recovery::normalize_snapshot(snapshot);
    assert_eq!(restored.task.status, "monitoring");
    assert_eq!(restored.task.rules, change.rules);
    assert!(delivery::plan_batches(&restored.task, &restored.records).is_empty());
    let counts = registry::ReceiptCounts::read(&restored.records, &restored.task);
    assert_eq!((counts.confirmed, counts.excluded), (1, 4));
}

#[test]
fn newly_enabled_previews_ignore_earlier_downloads_after_restart() {
    let mut snapshot = album(-31011);
    let change = edited(&snapshot, "both");
    snapshot.task.rules.preview_enabled = false;
    snapshot.task.rules.publish_mode = "none".into();
    for r in Arc::make_mut(&mut snapshot.records).iter_mut() {
        r.published_message_ids.clear();
        r.preview_published = false;
        r.preview_root_message_id = None;
    }
    template_sync::apply(&mut snapshot, &change).unwrap();
    let restored = recovery::normalize_snapshot(snapshot);
    assert_eq!(restored.task.status, "monitoring");
    let counts = registry::ReceiptCounts::read(&restored.records, &restored.task);
    assert_eq!((counts.excluded, counts.videos, counts.previews), (5, 0, 0));
    assert!(delivery::plan_batches(&restored.task, &restored.records).is_empty());
}

/// Exercise the production database, HTTP projections, save notification and
/// boot reconciliation with a cold album. Never start a Telegram client.
#[cfg(feature = "sqlite")]
#[tokio::test]
#[ignore = "isolated process with the lowmem sqlite::memory: test configuration"]
async fn sqlite_template_sync_and_live_account_names_survive_restart() {
    use crate::model::tg::{
        args::{
            atg_download::{TaskView, TgTaskListQuery},
            atg_download_template::TgDownloadTemplateSave,
        },
        model::mtg_download_template::TgDownloadTemplateModel as Templates,
    };
    use crate::service::tg::stg_download::queries;
    use sea_orm::ConnectionTrait;
    let databases = &crate::config::APPCOFIG.databases;
    assert!(databases.len() == 1 && databases[0].uri == "sqlite::memory:");
    crate::model::tg::schema::ensure_schema().await.unwrap();
    let db = crate::db::DB_WRITE().await;
    assert!(TgDownloadPersistence::load_all().await.unwrap().is_empty());
    db.execute_unprepared("INSERT INTO tg_account (id,account_type,name,api_id,api_hash,bot_token,phone,session_path,login_type,app_id,app_hash,status) VALUES (2,'tg','新TG账号 1700000000001',0,'','','','fixture','',0,'','0')").await.unwrap();
    db.execute_unprepared(
        "INSERT INTO tg_account_profile(account_id,user_id,display_name) VALUES (2,200,'小林')",
    )
    .await
    .unwrap();
    db.execute_unprepared("INSERT INTO tg_download_template(id,name,initial_limit,download_order,media_types,caption_keywords,rules_json) VALUES (37,'相册',50,'asc','','','{}')").await.unwrap();
    db.execute_unprepared(r#"INSERT INTO tg_download_keyword_library(id,name,keywords) VALUES (100,'屏蔽词','["拦截"]')"#).await.unwrap();
    let id = -31012;
    let mut snapshot = album(id);
    snapshot.task.template_id = Some(37);
    TgDownloadPersistence::save_state(&snapshot).await.unwrap();
    registry::register(restore_snapshot(snapshot.clone()))
        .await
        .unwrap();
    let mut request = TgDownloadTemplateSave {
        id: Some(37),
        name: "调整顺序".into(),
        remark: None,
        initial_limit: 12,
        order: "desc".into(),
        media_types: vec!["video".into()],
        caption_keywords: vec![],
        rules: snapshot.task.rules.clone(),
    };
    request.rules.keyword_library_id = Some(100);
    let saved = template_sync::save_template(request.clone()).await.unwrap();
    assert!(saved.rules.exclude_keywords.is_empty());
    let first = TgDownloadPersistence::load_one(id).await.unwrap();
    assert_eq!(first.task.template_revision.as_ref(), Some(&saved.revision));
    assert_eq!(first.task.rules.exclude_keywords, ["拦截"]);
    assert_eq!(first.task.status, "completed");
    assert_eq!(first.task.order, "desc");
    assert_eq!(first.task.limit, 12);
    for name in ["小林", "松风"] {
        let page = serde_json::to_value(
            queries::download_page(TgTaskListQuery {
                view: TaskView::Download,
                keyword: Some(name.into()),
                ..Default::default()
            })
            .await,
        )
        .unwrap();
        assert_eq!(page["list"][0]["account_name"], name);
        let work = serde_json::to_value(
            queries::summary(TgTaskListQuery {
                view: TaskView::Workplace,
                ..Default::default()
            })
            .await,
        )
        .unwrap();
        assert_eq!(work["list"][0]["account_name"], name);
        assert_eq!(
            queries::list_tasks().await.list[0]
                .task
                .account_name
                .as_deref(),
            Some(name)
        );
        assert_eq!(
            queries::detail(id)
                .await
                .unwrap()
                .task
                .account_name
                .as_deref(),
            Some(name)
        );
        assert!(TgDownloadPersistence::load_one(id)
            .await
            .unwrap()
            .task
            .account_name
            .is_none());
        db.execute_unprepared(
            "UPDATE tg_account_profile SET display_name='松风' WHERE account_id=2",
        )
        .await
        .unwrap();
    }
    let words = crate::model::tg::args::atg_keyword_library::TgKeywordLibrarySave {
        id: Some(100),
        name: "改词库".into(),
        keywords: vec!["新的屏蔽词".into()],
    };
    template_sync::save_library(words).await.unwrap();
    assert_eq!(
        TgDownloadPersistence::load_one(id)
            .await
            .unwrap()
            .task
            .rules
            .exclude_keywords,
        ["新的屏蔽词"]
    );
    // Simulate a previous release or a process exit after committing only the template.
    request.rules.download_mode = "both".into();
    request.name = "历史并持续监听".into();
    let (latest, _) = Templates::save(request).await.unwrap();
    assert!(Templates::confirmed(37, Some(&saved.revision))
        .await
        .is_err());
    remove(id).await;
    for _ in 0..2 {
        registry::register(restore_snapshot(
            TgDownloadPersistence::load_one(id).await.unwrap(),
        ))
        .await
        .unwrap();
        template_sync::restore().await;
        template_sync::refresh_ready().await;
        let saved = TgDownloadPersistence::load_one(id).await.unwrap();
        assert_eq!(saved.task.status, "monitoring");
        assert_eq!(
            saved.task.template_revision.as_ref(),
            Some(&latest.revision)
        );
        assert_eq!(saved.task.template_history.len(), 1);
        assert_eq!(saved.last_scanned_message_id, Some(35371));
        assert_eq!(saved.task.rules.exclude_keywords, ["新的屏蔽词"]);
        assert!(saved.records.iter().eq(snapshot.records.iter()));
        assert!(delivery::plan_batches(&saved.task, &saved.records).is_empty());
        assert!(runner::ready_ids().await.contains(&id));
        remove(id).await;
    }
}
