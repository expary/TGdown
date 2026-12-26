use super::s_sys_upload;
use crate::{cache::CacheManager, service::prelude::*};
use headers::HeaderMap;
use model::sys::model::{
    msys_login_info::{LoginInfoAdd, SysLoginInfoModel},
    msys_user::{LoginParams, ResetPasswordParams, SysUserModel, UserAvatarEdit, UserInfoRes},
    msys_white_jwt::{SysWhiteJwtModel, WhiteJwtAdd, WhiteJwtEdit},
};

pub async fn login(header: HeaderMap, VJson(arg): VJson<LoginParams>) -> impl IntoResponse {
    let mut login_add = LoginInfoAdd {
        user_name: arg.username.clone(),
        ipaddr: Some(get_remote_ip(&header)),
        login_time: Some(Local::now().naive_local()),
        ..Default::default()
    };
    if APPCOFIG.system.captcha_enable {
        let id = arg.captchaid.unwrap_or_default();
        let Ok(captcha) = CacheManager::instance().take(id).await else {
            return ApiResponse::bad_request("Invalid or expired verification code");
        };
        if arg.client_id != captcha.client_id
            || !arg.captcha.eq_ignore_ascii_case(&captcha.cache_text)
        {
            login_add.status = Some("1".into());
            login_add.msg = Some("Verification code incorrect".into());
            let _ = SysLoginInfoModel::add(login_add).await;
            return ApiResponse::bad_request("Verification code error");
        }
    }

    let ouser = if let Some(email) = arg.email {
        SysUserModel::find_by_email(email.as_str()).await
    } else {
        SysUserModel::find_by_username(arg.username.as_str()).await
    };

    let user = match ouser {
        Some(user) => user,
        None => {
            login_add.status = Some("1".into());
            login_add.msg = Some("User does not exist".into());
            let _ = SysLoginInfoModel::add(login_add).await;
            return ApiResponse::bad_request("User does not exist");
        }
    };

    let password = arg.password;
    let hash = user.password;
    let valid = util::password_job(move || Ok(util::verify_password(&password, &hash))).await;
    let Ok(valid) = valid else {
        return ApiResponse::service_unavailable("Password service unavailable");
    };
    if !valid {
        login_add.status = Some("1".into());
        login_add.msg = Some("Incorrect password".into());
        let _ = SysLoginInfoModel::add(login_add).await;
        return ApiResponse::bad_request("Incorrect password");
    }

    let authplay = AuthPayload {
        uid: user.id,
        did: user.dept_id,
        rid: user.role_id,
        username: user.user_name.clone(),
    };
    let token_id: i64 = GID().await;
    let token = jwt::authorize(authplay.clone(), token_id).await.unwrap();

    login_add.status = Some("0".into());
    login_add.msg = Some("Success".into());
    login_add.uid = user.id;
    let login_info_add = match SysLoginInfoModel::add(login_add).await {
        Ok(model) => model,
        Err(e) => return ApiResponse::bad_request(e.to_string()),
    };

    let addjwt = WhiteJwtAdd {
        token_id,
        uid: authplay.uid,
        token_expr: token.exp,
        info_id: login_info_add.info_id,
    };
    let _ = match SysWhiteJwtModel::add(addjwt).await {
        Ok(model) => model,
        Err(e) => {
            return ApiResponse::bad_request(e.to_string());
        }
    };

    let serverconfig = &APPCOFIG.server;
    let userinfo = UserInfoRes {
        username: user.user_name,
        nickname: user.nick_name,
        email: user.email,
        phone: user.phonenumber,
        did: user.dept_id,
        rid: user.role_id,
        avatar: match user.avatar {
            Some(a) => Some(format!("{}/{}", serverconfig.domainname, a)),
            None => None,
        },
    };
    ApiResponse::ok(json!({ "token":token,"userinfo":userinfo}))
}

pub async fn refersh_token(userinfo: UserInfo) -> impl IntoResponse {
    let authplay = AuthPayload {
        uid: userinfo.uid,
        did: userinfo.did,
        rid: userinfo.rid,
        username: userinfo.username,
    };
    let token_id: i64 = userinfo.token_id;
    let token = jwt::authorize(authplay.clone(), token_id).await.unwrap();
    let white_edit = WhiteJwtEdit {
        token_expr: token.exp,
        token_id,
    };
    if let Err(e) = SysWhiteJwtModel::edit(white_edit).await {
        return ApiResponse::bad_request(e.to_string());
    }
    ApiResponse::ok(token)
}

pub async fn login_out(user: UserInfo) -> impl IntoResponse {
    ApiResponse::from_result(
        SysWhiteJwtModel::revoke(user.token_id, user.uid)
            .await
            .map(|_| "ok"),
    )
}

pub async fn reset_password(
    user: UserInfo,
    VJson(arg): VJson<ResetPasswordParams>,
) -> impl IntoResponse {
    let user = SysUserModel::reset_password(user.uid, arg).await;
    ApiResponse::from_result(user)
}
pub async fn update_avatar(
    userinfo: UserInfo,
    VJson(arg): VJson<UserAvatarEdit>,
) -> impl IntoResponse {
    match s_sys_upload::save_base64_img(&arg.avatar, "avatar").await {
        Ok((domain_avatar, avatar)) => {
            if let Err(error) = SysUserModel::update_avatar(userinfo.uid, avatar).await {
                return ApiResponse::bad_request(error.to_string());
            }
            ApiResponse::ok(domain_avatar)
        }
        Err(e) => ApiResponse::bad_request(e.to_string()),
    }
}

fn get_remote_ip(header: &HeaderMap) -> String {
    header
        .get("X-Forwarded-For")
        .or_else(|| header.get("X-Real-IP"))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .unwrap_or("Unknown IP")
        .to_string()
}
