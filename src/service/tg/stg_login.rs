use super::login_pool;
use super::login_pool::Phase;
use super::tg_groups;
use super::tg_login;
use crate::common::error::{Error, Result};
use crate::model::prelude::*;
use crate::model::tg::group_cache;
use crate::model::tg::model::mtg_account::TgAccountModel;
use serde::Deserialize;
use validator::Validate;

/// 登录请求参数
#[derive(Debug, Clone, Deserialize, Validate)]
pub struct TgLoginParams {
    #[serde(with = "i64_to_string")]
    pub id: i64,
    /// 登录方式：phone / qr / password
    #[validate(length(min = 1))]
    pub method: String,
    pub phone: Option<String>,
    pub code: Option<String>,
    pub password: Option<String>,
    pub qr_token: Option<String>,
}

impl TgLoginParams {
    fn validate_method(&self) -> Result<()> {
        if matches!(self.method.as_str(), "phone" | "password" | "qr") {
            Ok(())
        } else {
            Err(Error::bad_request("不支持的登录方式"))
        }
    }
}

#[cfg(test)]
mod login_method_tests {
    use super::TgLoginParams;

    fn params(method: &str) -> TgLoginParams {
        TgLoginParams {
            id: 1,
            method: method.to_string(),
            phone: None,
            code: None,
            password: None,
            qr_token: None,
        }
    }

    #[test]
    fn accepts_supported_login_methods_without_network_work() {
        for method in ["phone", "password", "qr"] {
            assert!(params(method).validate_method().is_ok());
        }
        for method in ["session", "unknown", ""] {
            assert!(params(method).validate_method().is_err());
        }
    }
}

/// 登录结果
#[derive(Default, serde::Serialize)]
pub struct TgLoginResult {
    /// need_code | need_password | need_qr | success
    pub step: String,
    pub message: String,
    pub qr_url: Option<String>,
    pub qr_token: Option<String>,
    pub expires_in: Option<i32>,
    pub hint: Option<String>,
    pub username: Option<String>,
    pub user_id: Option<i64>,
}

/// 执行登录流程
pub async fn login(VJson(arg): VJson<TgLoginParams>) -> impl IntoResponse {
    let r = login_impl(arg).await;
    ApiResponse::from_result(r)
}

async fn login_impl(arg: TgLoginParams) -> Result<TgLoginResult> {
    login_impl_attempt(arg, true).await
}

async fn login_impl_attempt(
    arg: TgLoginParams,
    reset_invalid_session: bool,
) -> Result<TgLoginResult> {
    arg.validate()
        .map_err(|e| Error::Message(format!("参数校验失败: {e}")))?;
    arg.validate_method()?;

    let cfg = TgAccountModel::get_login_config(arg.id).await?;

    let entry = login_pool::get_or_create(arg.id, cfg.api_id, &cfg.session_path).await?;
    let mut sess = entry.lock().await;
    sess.expire_pending();
    // The in-memory phase is reset when the service restarts, but the Telegram
    // session file can still be authorized. Restore that state before handling
    // a new phone/QR request; otherwise an already logged-in account receives
    // AUTH_RESTART from auth.exportLoginToken and the UI loops on a dead QR.
    let authorized = match tg_groups::is_logged_in(&sess.client).await {
        Ok(value) => value,
        Err(error)
            if reset_invalid_session && error.to_string().contains("AUTH_KEY_UNREGISTERED") =>
        {
            drop(sess);
            drop(entry);
            login_pool::reset_invalid_session(arg.id, &cfg.session_path).await?;
            return std::pin::Pin::from(Box::new(login_impl_attempt(arg, false))).await;
        }
        Err(error) => return Err(error),
    };
    if authorized {
        if !matches!(sess.phase, Phase::Authorized(_)) {
            let me = sess
                .client
                .get_me()
                .await
                .map_err(|e| Error::Message(format!("读取 Telegram 账号资料失败: {e}")))?;
            sess.set_phase(Phase::Authorized(super::tg_groups::identity(&me)));
        }
    } else if matches!(sess.phase, Phase::Authorized(_)) {
        sess.set_phase(Phase::Idle);
    }
    // Explicitly starting a new phone or QR flow must discard pending tokens from
    // the other method (the UI can switch tabs without recreating this server session).
    let starts_new_flow = (arg.method == "phone" && arg.code.is_none())
        || (arg.method == "qr" && arg.qr_token.is_none());
    if starts_new_flow {
        sess.reset_pending_auth();
    }
    if !matches!(sess.phase, Phase::Authorized(_)) {
        sess.touch();
        match arg.method.as_str() {
            "phone" => {
                let starts_phone_login = arg.code.is_none();
                if let Err(error) = sess
                    .phone(arg.phone.as_deref(), arg.code.as_deref(), &cfg.api_hash)
                    .await
                {
                    return Err(error);
                }
                if starts_phone_login {
                    if let Some(phone) = arg
                        .phone
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        TgAccountModel::update_phone(arg.id, phone).await?;
                    }
                }
            }
            "password" => {
                sess.password(arg.password.as_deref().unwrap_or_default())
                    .await?
            }
            "qr" => {
                sess.qr(arg.qr_token.as_deref(), cfg.api_id, &cfg.api_hash)
                    .await?
            }
            _ => unreachable!("login method was validated before accessing Telegram"),
        }
    }
    match &sess.phase {
        Phase::Idle => Err(Error::Message("请重新登录".into())),
        Phase::Code(_) => Ok(TgLoginResult {
            step: "need_code".into(),
            message: "验证码已发送，请查看 Telegram 官方服务通知".into(),
            ..Default::default()
        }),
        Phase::Password(token) => Ok(TgLoginResult {
            step: "need_password".into(),
            message: "请输入 Telegram 两步验证密码".into(),
            hint: token.hint().map(str::to_owned),
            ..Default::default()
        }),
        Phase::Qr { token, expires } => Ok(TgLoginResult {
            step: "need_qr".into(),
            message: "请在 Telegram 手机端确认登录".into(),
            qr_url: Some(format!("tg://login?token={token}")),
            qr_token: Some(token.clone()),
            expires_in: Some(tg_login::remaining_seconds(*expires)),
            ..Default::default()
        }),
        Phase::Authorized(identity) => {
            TgAccountModel::save_identity(arg.id, identity, Some(&sess.session_path)).await?;
            Ok(TgLoginResult {
                step: "success".into(),
                message: format!("登录成功，当前账号：{}", identity.display_name),
                username: Some(identity.username.clone()),
                user_id: Some(identity.user_id),
                ..Default::default()
            })
        }
    }
}
/// 列出已加入的群组与频道
pub async fn groups(VQuery(arg): VQuery<super::tg_groups::GroupQuery>) -> impl IntoResponse {
    let r = groups_impl(arg).await;
    ApiResponse::from_result(r)
}

/// 获取当前已登录 TG 账号的资料和头像。
pub async fn profile(VQuery(arg): VQuery<super::tg_groups::GroupQuery>) -> impl IntoResponse {
    let result = async {
        let cfg = TgAccountModel::get_login_config(arg.id).await?;
        let entry = login_pool::get_or_create(arg.id, cfg.api_id, &cfg.session_path).await?;
        let sess = entry.lock().await;
        if !tg_groups::is_logged_in(&sess.client).await? {
            return Err(Error::Message("该账号尚未登录，请先完成登录".into()));
        }
        let (identity, profile) = tg_groups::profile(&sess.client).await?;
        TgAccountModel::save_identity(arg.id, &identity, None).await?;
        Ok::<_, Error>(profile)
    }
    .await;
    ApiResponse::from_result(result)
}

#[derive(Debug, Clone, Deserialize, validator::Validate)]
pub struct GroupAvatarQuery {
    #[serde(with = "i64_to_string")]
    pub id: i64,
    #[serde(with = "i64_to_string")]
    pub peer_id: i64,
    #[validate(length(min = 1, max = 16))]
    pub chat_type: String,
}

/// 获取群组/频道头像（缺少头像时返回 null）。
pub async fn group_avatar(VQuery(arg): VQuery<GroupAvatarQuery>) -> impl IntoResponse {
    let result = async {
        let db = DB_WRITE().await;
        TgAccountModel::ensure_logged_in_personal(arg.id).await?;
        tg_groups::avatar_peer_id(arg.peer_id, &arg.chat_type)?;
        let Some((photo_id, cached)) = group_cache::avatar(db, arg.id, arg.peer_id).await? else {
            return Ok(None);
        };
        if cached.is_some() {
            return Ok(cached);
        }
        let cfg = TgAccountModel::get_login_config(arg.id).await?;
        let entry = login_pool::get_or_create(arg.id, cfg.api_id, &cfg.session_path).await?;
        let sess = entry.lock().await;
        let peer = sess
            .group_peers
            .get(&(arg.peer_id, arg.chat_type.clone()))
            .cloned();
        let client = sess.client.clone();
        let avatar_gate = sess.avatar_gate.clone();
        drop(sess);
        let _permit = avatar_gate
            .acquire_owned()
            .await
            .map_err(|_| Error::Message("头像下载队列已关闭，请刷新群组列表".into()))?;
        // Another page may have saved the same image or synced a different
        // photo while this request was waiting for the per-account gate.
        match group_cache::avatar(db, arg.id, arg.peer_id).await? {
            Some((current, cached)) if current == photo_id => {
                if cached.is_some() {
                    return Ok(cached);
                }
            }
            _ => return Ok(None),
        }
        let avatar = match peer {
            Some(peer) => tg_groups::group_avatar_from_peer(&client, &peer).await?,
            None => tg_groups::group_avatar(&client, arg.peer_id, &arg.chat_type).await?,
        };
        if let Some(url) = &avatar {
            if !group_cache::save_avatar(db, arg.id, arg.peer_id, photo_id, url).await? {
                return Ok(None);
            }
        }
        Ok::<_, Error>(avatar)
    }
    .await;
    ApiResponse::from_result(result)
}

pub(super) async fn cached_groups(
    db: &DatabaseConnection,
    id: i64,
) -> Result<Option<Vec<tg_groups::TgChatItem>>> {
    Ok(group_cache::read(db, id)
        .await?
        .and_then(|s| serde_json::from_str(&s).ok()))
}

#[derive(serde::Serialize)]
#[serde(untagged)]
enum GroupPage {
    Complete(Vec<tg_groups::TgChatItem>),
    More { continuation: String },
}

async fn groups_impl(query: tg_groups::GroupQuery) -> Result<GroupPage> {
    let id = query.id;
    let refresh = query.refresh || query.continuation.is_some();
    let db = DB_WRITE().await;
    TgAccountModel::ensure_logged_in_personal(id).await?;
    if !refresh {
        if let Some(items) = cached_groups(db, id).await? {
            return Ok(GroupPage::Complete(items));
        }
    }
    let cfg = TgAccountModel::get_login_config(id).await?;
    let entry = login_pool::get_or_create(id, cfg.api_id, &cfg.session_path).await?;
    let mut sess = entry.lock().await;
    // A concurrent first open may have populated the cache while we waited.
    if !refresh {
        if let Some(items) = cached_groups(db, id).await? {
            return Ok(GroupPage::Complete(items));
        }
    }
    sess.expire_pending();

    if !tg_groups::is_logged_in(&sess.client).await? {
        return Err(Error::Message("该账号尚未登录，请先完成登录".into()));
    }
    let mut scan = if let Some(token) = query.continuation {
        if !query.paged
            || !sess
                .group_scan
                .as_ref()
                .is_some_and(|scan| scan.continuation == token)
        {
            return Err(Error::bad_request("群组同步进度已失效，请重新刷新"));
        }
        sess.group_scan.take().unwrap()
    } else {
        sess.group_scan = None;
        tg_groups::GroupScan::new(&sess.client)
    };
    // Legacy callers still receive an array. They share the same bounded
    // batches and timeout, never a truncated array masquerading as complete.
    let complete = tokio::time::timeout(std::time::Duration::from_secs(25), async {
        loop {
            let done = scan.advance().await?;
            if done || query.paged {
                return Ok::<_, Error>(done);
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .map_err(|_| Error::Message("群组同步超时，已保留原列表，请重新刷新".into()))??;
    if !complete {
        let continuation = scan.continuation.clone();
        // Drop abandoned refreshes even if an authorized account stays in the
        // login pool for the lifetime of this server.
        let owner = std::sync::Arc::downgrade(&entry);
        let expected = continuation.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(90)).await;
            if let Some(entry) = owner.upgrade() {
                let mut session = entry.lock().await;
                if session
                    .group_scan
                    .as_ref()
                    .is_some_and(|s| s.continuation == expected)
                {
                    session.group_scan = None;
                }
            }
        });
        sess.group_scan = Some(scan);
        return Ok(GroupPage::More { continuation });
    }
    let tg_groups::JoinedGroups { items, peers } = scan.groups;
    let snapshot =
        serde_json::to_string(&items).map_err(|_| Error::Message("保存群组列表失败".into()))?;
    let photos = items
        .iter()
        .filter_map(|item| Some((item.peer_id, item.photo_id?)))
        .collect();
    group_cache::replace(db, id, &snapshot, &photos).await?;
    sess.group_peers = peers;
    Ok(GroupPage::Complete(items))
}
