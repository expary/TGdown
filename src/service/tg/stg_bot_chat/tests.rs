//! Exercise Telegram's acknowledgement boundary against a local, destructive queue.
use super::*;
use crate::model::tg::{model::mtg_account::TgAccountModel, schema::ensure_schema_on};
use axum::{body::Bytes, http::Uri, routing::post, Json, Router};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

async fn database() -> DatabaseConnection {
    let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
    ensure_schema_on(&db).await.unwrap();
    db.execute_unprepared("INSERT INTO tg_account (id,account_type,name,api_id,api_hash,bot_token,phone,session_path,login_type,app_id,app_hash,status) VALUES (1,'bot','one',0,'','','','','',0,'','0'),(2,'bot','two',0,'','','','','',0,'','0')").await.unwrap();
    db
}
fn chat(id: i64) -> ChatInfo {
    ChatInfo {
        chat_id: id,
        chat_type: "group".into(),
        title: "before".into(),
        username: "old".into(),
    }
}
fn member() -> Verification {
    Verification::Member {
        admin: true,
        rights: "post_messages".into(),
        count: Some(123),
    }
}
async fn rows(db: &DatabaseConnection) -> Vec<TgBotChatModel> {
    let mut records = TgBotChatModel::for_bot_on(db, 1).await.unwrap();
    records.sort_by_key(|r| -r.chat_id);
    records
}
#[derive(Default)]
struct Queue {
    updates: Vec<Value>,
    offsets: Vec<i64>,
    fail: Option<i64>,
    checked: Vec<i64>,
    statuses: std::collections::HashMap<i64, Value>,
    counts: std::collections::HashMap<i64, Value>,
    block: bool,
}
struct Service {
    client: BotApiClient,
    queue: Arc<Mutex<Queue>>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Service {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Service {
    async fn start(count: i64) -> Self {
        let queue = Arc::new(Mutex::new(Queue::default()));
        queue.lock().unwrap().updates=(1..=count).map(|i| {
            let id=if i==1 {-1} else if i==count {-3} else {-2};
            json!({"update_id":i,"message":{"chat":{"id":id,"type":"group","title":format!("title-{i}")}}})
        }).collect();
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let shared = (queue.clone(), entered.clone(), release.clone());
        let app = Router::new().route(
            "/{method}",
            post(move |uri: Uri, body: Bytes| {
                let (state, entered, release) = shared.clone();
                async move {
                    let method = uri.path();
                    let b: Value = serde_json::from_slice(&body).unwrap_or_default();
                    let chat = b["chat_id"].as_i64().unwrap_or_default();
                    let block = state.lock().unwrap().block;
                    if method == "/getChatMember" && block {
                        entered.notify_one();
                        release.notified().await;
                    }
                    let mut q = state.lock().unwrap();
                    let result = match method {
                        "/getWebhookInfo" => json!({"url":""}),
                        "/getUpdates" => {
                            let offset = b["offset"].as_i64().unwrap_or(0);
                            q.offsets.push(offset);
                            q.updates
                                .retain(|u| u["update_id"].as_i64().unwrap() >= offset);
                            if q.fail == Some(offset) {
                                q.fail = None;
                                return Json(json!({"ok":false,"description":"timeout"}));
                            }
                            json!(q.updates.iter().take(100).collect::<Vec<_>>())
                        }
                        "/getChat" => json!({"id":chat,"title":"renamed", "type":"group"}),
                        "/getChatMember" => {
                            q.checked.push(chat);
                            q.statuses
                                .get(&chat)
                                .cloned()
                                .unwrap_or(json!({"status":"member"}))
                        }
                        "/getChatMemberCount" => q.counts.get(&chat).cloned().unwrap_or(json!(45)),
                        _ => panic!("unexpected {method}"),
                    };
                    Json(json!({"ok":!result.is_null(),"result":result}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = BotApiClient::fixture(format!("http://{}", listener.local_addr().unwrap()));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            client,
            queue,
            entered,
            release,
            server,
        }
    }
    async fn sync(&self, db: &DatabaseConnection) -> Result<String> {
        sync_chats(db, &self.client, 1, 99).await
    }
}

#[tokio::test]
async fn acknowledges_only_persisted_pages_and_continues_after_limit_or_error() {
    for (n, fail) in [(999, None), (1000, None), (1001, None), (999, Some(501))] {
        let db = database().await;
        let api = Service::start(n).await;
        api.queue.lock().unwrap().fail = fail;
        let first = api.sync(&db).await;
        assert_eq!(first.is_err(), fail.is_some());
        if let Ok(msg) = first {
            assert_eq!(msg.contains("1000"), n >= 1000);
        }
        assert!(api.queue.lock().unwrap().offsets.len() <= 10);
        let got = rows(&db).await;
        assert_eq!(got[0].chat_id, -1);
        if fail.is_none() {
            assert_eq!(got[1].title, format!("title-{}", (n - 1).min(1000)));
            assert_eq!(api.queue.lock().unwrap().checked.len(), got.len());
        }
        api.sync(&db).await.unwrap();
        let got = rows(&db).await;
        assert_eq!(
            got.iter().map(|r| r.chat_id).collect::<Vec<_>>(),
            [-1, -2, -3]
        );
        assert_eq!(got[0].title, "renamed");
        assert!(got.iter().all(|r| r.member_count == 45));
    }
}

#[tokio::test]
async fn failed_page_transaction_never_sends_a_higher_offset() {
    let db = database().await;
    db.execute_unprepared("CREATE TRIGGER fail_insert BEFORE INSERT ON tg_bot_chat WHEN NEW.chat_id=-2 BEGIN SELECT RAISE(ABORT,'stop'); END").await.unwrap();
    let api = Service::start(101).await;
    assert!(api.sync(&db).await.is_err());
    assert_eq!(api.queue.lock().unwrap().offsets, [0]);
    assert!(rows(&db).await.is_empty());
    db.execute_unprepared("DROP TRIGGER fail_insert")
        .await
        .unwrap();
    api.sync(&db).await.unwrap();
    assert_eq!(rows(&db).await.len(), 3);
}

#[tokio::test]
async fn departures_partial_metadata_and_counts_are_independent_and_recoverable() {
    let db = database().await;
    for i in 1..=6 {
        TgBotChatModel::verify_on(&db, 1, &chat(-i), member())
            .await
            .unwrap();
    }
    let api = Service::start(0).await;
    {
        let mut q = api.queue.lock().unwrap();
        q.updates = vec![
            json!({"update_id":1,"my_chat_member":{"chat":{"id":-7,"type":"channel","title":"left"}}}),
            json!({"update_id":2,"edited_message":{"chat":{"id":-8,"type":"group","title":"new"}}}),
        ];
        q.statuses = [
            (-1, json!({"status":"left"})),
            (-2, json!({"status":"kicked"})),
            (-3, json!({"status":"restricted","is_member":false})),
            (-4, Value::Null),
            (-7, json!({"status":"left"})),
        ]
        .into();
        q.counts = [(-5, Value::Null), (-6, json!(0)), (-8, Value::Null)].into();
    }
    let result = api.sync(&db).await.unwrap();
    assert!(
        result.contains("人数查询失败 2")
            && result.contains("权限查询失败 1")
            && result.contains("已离群 4")
    );
    let got = rows(&db).await;
    for i in [0, 1, 2, 6] {
        assert_eq!(got[i].membership, "left");
        assert_eq!(got[i].is_admin, "0");
        assert!(got[i].admin_rights.is_empty());
        assert!(TgBotChatModel::ensure_target(&db, 1, got[i].chat_id)
            .await
            .is_err());
    }
    assert_eq!(got[3].is_admin, "1");
    assert_eq!(got[3].permission_fresh, 0);
    assert_eq!(got[4].is_admin, "0");
    assert_eq!(got[4].permission_fresh, 1);
    assert_eq!(got[4].member_count, 123);
    assert_eq!(got[4].member_count_state, "stale");
    assert_eq!(got[5].member_count, 0);
    assert_eq!(got[5].member_count_state, "fresh");
    assert_eq!(got[7].member_count_state, "unknown");
    {
        let mut q = api.queue.lock().unwrap();
        q.updates.clear();
        q.statuses.clear();
        q.counts.clear();
    }
    api.sync(&db).await.unwrap();
    for r in rows(&db).await {
        assert_eq!(r.membership, "member");
        assert_eq!(r.permission_fresh, 1);
        assert_eq!(r.member_count, 45);
        assert_eq!(r.member_count_state, "fresh");
        assert_eq!(r.title, "renamed");
        assert!(r.username.is_empty());
        TgBotChatModel::ensure_target(&db, 1, r.chat_id)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn concurrent_writes_are_unique_and_late_results_cannot_recreate_an_orphan() {
    for fail in [false, true] {
        let db = database().await;
        let info = chat(-42);
        let page = [info.clone()];
        let (a, b, c) = tokio::join!(
            TgBotChatModel::verify_on(&db, 1, &info, member()),
            TgBotChatModel::verify_on(&db, 1, &info, member()),
            TgBotChatModel::save_page(&db, 1, &page)
        );
        a.unwrap();
        b.unwrap();
        c.unwrap();
        TgBotChatModel::verify_on(&db, 2, &info, member())
            .await
            .unwrap();
        assert_eq!(rows(&db).await.len(), 1);
        let api = Service::start(0).await;
        {
            let mut q = api.queue.lock().unwrap();
            q.block = true;
            if fail {
                q.statuses.insert(-42, Value::Null);
            }
        }
        let deletion = async {
            tokio::time::timeout(std::time::Duration::from_secs(5), api.entered.notified())
                .await
                .unwrap();
            TgAccountModel::delete_on(&db, 1).await.unwrap();
            api.release.notify_one();
        };
        let ((), result) = tokio::join!(deletion, api.sync(&db));
        assert!(result.is_err());
        assert!(rows(&db).await.is_empty());
        assert!(TgBotChatModel::save_page(&db, 1, &page).await.is_err());
        assert_eq!(TgBotChatModel::for_bot_on(&db, 2).await.unwrap().len(), 1);
    }
}
