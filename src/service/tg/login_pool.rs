use crate::common::error::{Error, Result};
use grammers_client::{
    client::{LoginToken, PasswordToken},
    peer::Peer,
    Client,
};
use grammers_mtsender::SenderPool;
use grammers_session::storages::SqliteSession;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

use grammers_session::updates::UpdatesLike;

pub enum Phase {
    Idle,
    Code(LoginToken),
    Qr { token: String, expires: i32 },
    Password(PasswordToken),
    Authorized(crate::model::tg::model::mtg_account::TelegramIdentity),
}
pub struct LoginSession {
    pub client: Client,
    pub session: Arc<SqliteSession>,
    pub session_path: String,
    pub phase: Phase,
    pub(super) group_scan: Option<super::tg_groups::GroupScan>,
    /// Peers returned by the latest dialog listing. Keeping these objects preserves
    /// the channel access hash needed by avatar downloads.
    pub group_peers: HashMap<(i64, String), Peer>,
    /// Serialize cross-DC avatar downloads for this account. The Telegram sender
    /// may need to copy the authorization key when a photo lives on another DC.
    pub avatar_gate: Arc<tokio::sync::Semaphore>,
    updates: tokio::sync::mpsc::Receiver<UpdatesLike>,
    last_activity: Instant,
}
type AccountSession = Arc<Mutex<LoginSession>>;
static SESSIONS: Mutex<Option<HashMap<i64, AccountSession>>> = Mutex::const_new(None);
const SESSION_TTL: Duration = Duration::from_secs(600);

pub async fn clear(account_id: i64) {
    if let Some(map) = SESSIONS.lock().await.as_mut() {
        map.remove(&account_id);
    }
}

/// Remove an invalid Telegram authorization key from the active pool while
/// keeping the old session file as a recoverable backup. Telegram returns
/// AUTH_KEY_UNREGISTERED when a persisted key has been revoked remotely; a
/// normal QR/phone login cannot proceed until that key is no longer reused.
pub async fn reset_invalid_session(account_id: i64, configured_session_path: &str) -> Result<()> {
    clear(account_id).await;
    let session_path = if configured_session_path.trim().is_empty() {
        format!("./data/tg_sessions/{account_id}.session")
    } else {
        configured_session_path.to_string()
    };
    let path = std::path::Path::new(&session_path);
    if !path.exists() {
        return Ok(());
    }
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or_default();
    let backup = format!("{session_path}.invalid-{suffix}");
    std::fs::rename(path, &backup)
        .map_err(|error| Error::Message(format!("备份失效 Telegram 会话失败: {error}")))?;
    Ok(())
}

/// Drop cached clients so the next operation picks up updated global TG settings.
pub async fn clear_all() {
    if let Some(map) = SESSIONS.lock().await.as_mut() {
        map.clear();
    }
}

pub async fn get_or_create(
    account_id: i64,
    api_id: i32,
    configured_session_path: &str,
) -> Result<AccountSession> {
    if let Some(entry) = cached_session(account_id).await {
        return Ok(entry);
    }
    let session_path = if configured_session_path.trim().is_empty() {
        format!("./data/tg_sessions/{account_id}.session")
    } else {
        configured_session_path.to_string()
    };
    if let Some(parent) = std::path::Path::new(&session_path).parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| Error::Message(format!("创建 Telegram 会话目录失败: {e}")))?;
    }

    // 读取代理配置（若已启用则让 MTProto 走 socks5）
    let proxy_url = crate::model::tg::model::mtg_proxy::TgProxyModel::active_proxy_url().await?;

    // 代理已启用但不可达时，直接给出可操作的提示，而不是让底层报英文错误
    if let Some(url) = &proxy_url {
        if let Err(e) = probe_proxy(url).await {
            return Err(Error::Message(format!(
                "代理不可用，登录请求无法发出。{e}。请到「TG 下载 → 账号设置 → 代理设置」检查代理地址与端口，或暂时关闭代理。"
            )));
        }
    }

    // Recheck the cache after the external probe, then release the global map
    // lock before waiting for an account session or doing any asynchronous I/O.
    if let Some(entry) = cached_session(account_id).await {
        return Ok(entry);
    }
    // Per-account initialization lock serializes simultaneous first use without
    // blocking lookups and operations for unrelated Telegram accounts.
    let initialization_lock = session_initialization_lock(account_id).await;
    let _initialization_guard = initialization_lock.lock().await;
    if let Some(entry) = cached_session(account_id).await {
        return Ok(entry);
    }

    if let Some(parent) = std::path::Path::new(&session_path).parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| Error::Message(format!("创建 Telegram 会话目录失败: {e}")))?;
    }

    let mtproto_proxy_url = proxy_url
        .as_deref()
        .and_then(mtproto_proxy_url)
        .or_else(|| proxy_url.clone());
    let params = grammers_mtsender::ConnectionParams {
        proxy_url: mtproto_proxy_url,
        ..Default::default()
    };

    let session = Arc::new(
        SqliteSession::open(&session_path)
            .await
            .map_err(|e| Error::Message(format!("打开 Telegram 会话失败: {e}")))?,
    );
    let pool = SenderPool::with_configuration(session.clone(), api_id, params);
    let client = Client::new(pool.handle);

    let runner = pool.runner;
    tokio::spawn(async move {
        runner.run().await;
    });

    let entry = Arc::new(Mutex::new(LoginSession {
        client,
        session,
        session_path,
        phase: Phase::Idle,
        group_peers: HashMap::new(),
        group_scan: None,
        avatar_gate: Arc::new(tokio::sync::Semaphore::new(1)),
        updates: pool.updates,
        last_activity: Instant::now(),
    }));
    let mut guard = SESSIONS.lock().await;
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some(existing) = map.get(&account_id) {
        return Ok(existing.clone());
    }
    map.insert(account_id, entry.clone());
    Ok(entry)
}

async fn cached_session(account_id: i64) -> Option<AccountSession> {
    let entry = SESSIONS
        .lock()
        .await
        .as_ref()
        .and_then(|sessions| sessions.get(&account_id))
        .cloned()?;
    let expired = {
        let session = entry.lock().await;
        !matches!(session.phase, Phase::Authorized(_))
            && session.last_activity.elapsed() >= SESSION_TTL
    };
    if !expired {
        return Some(entry);
    }
    let mut sessions = SESSIONS.lock().await;
    if let Some(map) = sessions.as_mut() {
        if map
            .get(&account_id)
            .is_some_and(|current| Arc::ptr_eq(current, &entry))
        {
            map.remove(&account_id);
        }
    }
    None
}

static SESSION_INITIALIZATION_LOCKS: Mutex<Option<HashMap<i64, Arc<Mutex<()>>>>> =
    Mutex::const_new(None);

async fn session_initialization_lock(account_id: i64) -> Arc<Mutex<()>> {
    let mut locks = SESSION_INITIALIZATION_LOCKS.lock().await;
    let map = locks.get_or_insert_with(HashMap::new);
    map.retain(|_, lock| Arc::strong_count(lock) > 1);
    map.entry(account_id)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Normalize URL aliases to the SOCKS scheme supported by grammers. Its SOCKS
/// transport resolves the configured proxy hostname locally before connecting.
fn mtproto_proxy_url(proxy_url: &str) -> Option<String> {
    let remainder = proxy_url
        .strip_prefix("socks5h://")
        .or_else(|| proxy_url.strip_prefix("socks://"))
        .or_else(|| proxy_url.strip_prefix("socks5://"));
    let remainder = remainder?;
    if remainder.is_empty() {
        return None;
    }
    Some(format!("socks5://{remainder}"))
}

#[cfg(test)]
mod proxy_tests {
    use super::mtproto_proxy_url;

    #[test]
    fn proxy_normalizes_supported_socks_aliases_and_keeps_ip_literals() {
        assert_eq!(
            mtproto_proxy_url("socks5://user:pass@proxy.example:1080").as_deref(),
            Some("socks5://user:pass@proxy.example:1080")
        );
        assert_eq!(
            mtproto_proxy_url("socks5h://proxy.example:1080").as_deref(),
            Some("socks5://proxy.example:1080")
        );
        assert_eq!(
            mtproto_proxy_url("socks5://127.0.0.1:1080").as_deref(),
            Some("socks5://127.0.0.1:1080")
        );
        assert_eq!(mtproto_proxy_url("http://proxy.example:8080"), None);
    }
}

impl LoginSession {
    pub fn set_phase(&mut self, phase: Phase) {
        if !matches!((&self.phase, &phase), (Phase::Authorized(a), Phase::Authorized(b)) if a.user_id == b.user_id)
        {
            self.group_scan = None;
        }
        self.phase = phase;
        self.last_activity = Instant::now();
    }

    pub fn touch(&mut self) {
        self.last_activity = Instant::now();
    }

    pub fn expire_pending(&mut self) {
        if !matches!(self.phase, Phase::Authorized(_))
            && self.last_activity.elapsed() >= SESSION_TTL
        {
            self.set_phase(Phase::Idle);
        }
    }

    /// Invalidate the in-memory login authorization state after a failed one-time code or
    /// a confirmed expired QR token. This avoids reusing stale phone/password tokens.
    pub fn reset_pending_auth(&mut self) {
        if !matches!(self.phase, Phase::Authorized(_)) {
            self.set_phase(Phase::Idle);
        }
    }
    pub fn qr_changed(&mut self) -> bool {
        use grammers_tl_types::enums::{Update, Updates};
        let mut changed = false;
        while let Ok(event) = self.updates.try_recv() {
            changed |= match event {
                UpdatesLike::Updates(Updates::UpdateShort(u)) => u.update == Update::LoginToken,
                UpdatesLike::Updates(Updates::Combined(u)) => {
                    u.updates.contains(&Update::LoginToken)
                }
                UpdatesLike::Updates(Updates::Updates(u)) => {
                    u.updates.contains(&Update::LoginToken)
                }
                // A dropped transport is not proof the QR token changed. Treating
                // disconnects as a new QR event invalidates still-scannable codes.
                UpdatesLike::ConnectionClosed | UpdatesLike::MalformedUpdates => false,
                _ => false,
            };
        }
        changed
    }
}
/// 探测代理是否可达（只做 TCP 连通性检查，不产生业务流量）
async fn probe_proxy(proxy_url: &str) -> std::result::Result<(), String> {
    let proxy = reqwest::Proxy::all(proxy_url).map_err(|e| format!("代理地址格式错误: {e}"))?;

    let client = reqwest::Client::builder()
        .proxy(proxy)
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .map_err(|e| format!("创建代理客户端失败: {e}"))?;

    match client
        .get("https://www.cloudflare.com/cdn-cgi/trace")
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => Ok(()),
        Ok(r) => Err(format!("代理返回异常状态 HTTP {}", r.status())),
        Err(e) => {
            // reqwest 的错误链里包含更具体的原因（如 ConnectionRefused）
            let full = format!("{e:?}");
            let lower = full.to_lowercase();
            if lower.contains("connectionrefused") || lower.contains("refused") {
                Err("代理端口无进程监听（连接被拒绝），请确认代理软件已启动".to_string())
            } else if lower.contains("unreachable") || lower.contains("connect error") {
                Err("无法连接到代理服务器，请检查地址与端口".to_string())
            } else if lower.contains("timeout") || lower.contains("timed out") {
                Err("连接代理超时，代理响应过慢或网络不通".to_string())
            } else if lower.contains("dns") || lower.contains("resolve") {
                Err("代理地址域名解析失败，请检查地址拼写".to_string())
            } else {
                Err("代理连接失败，请检查代理配置".to_string())
            }
        }
    }
}
