use super::*;
use crate::model::tg::args::atg_download_template::TgTemplateRules;
use crate::service::tg::test_fixtures::{download_record, filter_task};
use std::sync::{Arc, Mutex};

fn task() -> TgDownloadTask {
    let mut task = filter_task();
    task.rules.publish_mode = "album".into();
    task.rules.vaultdash_enabled = true;
    task.rules.vaultdash_api_id = Some(1);
    task
}

fn profile() -> TgVaultDashApiProfile {
    TgVaultDashApiProfile {
        id: 1,
        name: "Test API".into(),
        config: TgVaultDashApi {
            warehouse_id: 23,
            upload_key: "test-upload-key".into(),
            ..Default::default()
        },
    }
}

#[derive(Default)]
struct JournalState {
    saved: Mutex<Vec<TgDownloadRecord>>,
    fail: bool,
}

impl Journal for JournalState {
    async fn begin(&self, _: &[TgDownloadRecord], _: &[i32], _: u16) -> Result<bool> {
        panic!("A callback retry must not send media again");
    }
    async fn confirm(&self, batch: &[TgDownloadRecord]) -> Result<()> {
        if self.fail {
            return Err(pipeline_error("synthetic checkpoint failure"));
        }
        *self.saved.lock().unwrap() = batch.to_vec();
        Ok(())
    }
}

#[test]
fn vaultdash_manifest_preserves_destination_order_and_real_groups() {
    let mut task = task();
    task.rules.publish_mode = "cover_reply".into();
    let mut first = download_record(1, Some(999), "video", vec![22]);
    first.caption = "海岛 🌴\n更多内容".into();
    first.published_album_id = Some("actual-album".into());
    first.cover_frames_sent = 2;
    first.cover_message_ids = vec![20, 21];
    first.cover_media_groups = [(20, "covers".into()), (21, "covers".into())].into();
    first.preview_root_message_id = Some(9999);
    let mut second = download_record(2, Some(999), "image", vec![20]);
    second.cover_published = true; // A legacy association is not a second delivery.
    let request = manifest(&task, &[first, second], &profile()).unwrap();
    assert_eq!(
        request.request["messages"],
        json!([
            {"messageId":20,"mediaGroupId":"covers"},
            {"messageId":21,"mediaGroupId":"covers"},
            {"messageId":22,"mediaGroupId":"actual-album"}
        ])
    );
    assert_eq!(request.request["title"], "海岛 🌴");
    assert!(request.request.get("targetIds").is_none());
    assert_eq!(request.request["autoShare"], false);
    assert!(!serde_json::to_string(&request)
        .unwrap()
        .contains("test-upload-key"));
}

#[tokio::test]
async fn vaultdash_failed_callback_restarts_from_saved_manifest_without_sending_media() {
    use axum::{extract::State, routing::post, Json, Router};
    let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new()
        .route(
            "/tgBot/importTgMessages",
            post(
                |State(calls): State<Arc<Mutex<Vec<Value>>>>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    assert_eq!(headers["X-Upload-Key"], "test-upload-key");
                    let mut calls = calls.lock().unwrap();
                    calls.push(body);
                    Json(if calls.len() == 1 {
                        json!({"code":7,"msg":"synthetic failure test-upload-key confirmForward=2"})
                    } else {
                        json!({"code":0,"data":{"resourceId":42,"shareUrl":""}})
                    })
                },
            ),
        )
        .with_state(calls.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let task = task();
    let mut profile = profile();
    profile.config.url = format!("http://{address}/tgBot/importTgMessages");
    let mut records = vec![download_record(1, None, "video", vec![101])];
    let journal = JournalState::default();
    let error = import_with_profile(&task, &mut records, &journal, &profile)
        .await
        .unwrap_err()
        .to_string();
    assert!(!error.contains("test-upload-key"));
    assert!(error.contains("confirmForward=2"));
    assert_eq!(calls.lock().unwrap().len(), 1); // No blind HTTP retry.
    let saved = serde_json::to_vec(&*journal.saved.lock().unwrap()).unwrap();
    let mut restored: Vec<TgDownloadRecord> = serde_json::from_slice(&saved).unwrap();
    restored[0].caption = "Changed after checkpoint".into();
    import_with_profile(&task, &mut restored, &journal, &profile)
        .await
        .unwrap();
    assert_eq!(restored[0].published_message_ids, [101]);
    assert_eq!(
        restored[0].vaultdash_import.as_ref().unwrap().resource_id,
        Some(42)
    );
    assert!(!needs_vaultdash_import(&restored[0], &task.rules));
    import_with_profile(&task, &mut restored, &journal, &profile)
        .await
        .unwrap();
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);
    assert!(calls[0].get("confirmForward").is_none());
    server.abort();
}

#[tokio::test]
async fn vaultdash_failed_checkpoint_prevents_submission() {
    let task = task();
    let mut records = vec![download_record(1, None, "video", vec![101])];
    let error = import_with_profile(
        &task,
        &mut records,
        &JournalState {
            fail: true,
            ..Default::default()
        },
        &profile(),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("synthetic checkpoint failure"));
    assert!(records[0]
        .vaultdash_import
        .as_ref()
        .unwrap()
        .resource_id
        .is_none());
}

#[test]
fn vaultdash_configuration_rejects_invalid_routes_and_redacts_secrets() {
    let task = task();
    assert!(task.rules.validate_rules().is_ok());
    let original = profile();
    assert!(!serde_json::to_string(&original.clone().masked())
        .unwrap()
        .contains("test-upload-key"));
    assert!(!format!("{:?}", original).contains("test-upload-key"));
    for url in [
        "file:///tmp/importTgMessages",
        "https://user:password@example.test/importTgMessages",
        "http://127.0.0.1:9034/tgBot/importTgMessages?key=secret",
    ] {
        let mut config = original.config.clone();
        config.url = url.into();
        assert!(config.validate().is_err());
    }
    let mut api = original.config;
    api.auto_publish = true;
    assert!(api.validate().is_err());
    api.target_ids = vec!["10".into()];
    assert!(api.validate().is_ok());
    api.target_ids.push("010".into());
    assert!(api.validate().is_err());
    let legacy: TgTemplateRules = serde_json::from_str("{}").unwrap();
    assert!(!legacy.vaultdash_enabled && legacy.vaultdash_api_id.is_none());
    assert!(serde_json::to_value(legacy)
        .unwrap()
        .get("vaultdash_enabled")
        .is_none());
}

#[tokio::test]
async fn vaultdash_refuses_to_replay_an_unfinished_import_with_another_key_or_warehouse() {
    let task = task();
    let profile = profile();
    let mut records = vec![download_record(1, None, "video", vec![101])];
    records[0].vaultdash_import = Some(manifest(&task, &records, &profile).unwrap());
    for wrong_warehouse in [false, true] {
        let mut changed = profile.clone();
        if wrong_warehouse {
            changed.config.warehouse_id = 24;
        } else {
            changed.config.upload_key = "another-key".into();
        }
        let error = import_with_profile(&task, &mut records, &JournalState::default(), &changed)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("已更改"));
        assert_eq!(records[0].published_message_ids, [101]);
    }
}
