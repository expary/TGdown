use super::web_path::{WebPath, WebPathType};
use crate::service::sys::*;
use axum::{
    routing::{get, post, put},
    Router,
};

pub fn router_sys() -> WebPath {
    WebPath::new().nest(
        "/sys",
        WebPath::new()
            .route(
                "/menu/all_router",
                WebPathType::Get,
                Some("全部路由"),
                get(s_sys_menu::all_router),
            )
            .route(
                "/roleapi/role_permission_list",
                WebPathType::Get,
                Some("角色权限"),
                get(s_sys_role_api::role_permission_list),
            )
            .route(
                "/serverinfo/server_update",
                WebPathType::Get,
                Some("服务器状态"),
                get(s_sys_server_info::server_event),
            )
            .route(
                "/user/reset_password",
                WebPathType::Put,
                Some("重置密码"),
                put(s_sys_user::reset_password),
            )
            .route(
                "/user/update_avatar",
                WebPathType::Put,
                Some("更新头像"),
                put(s_sys_user::update_avatar),
            )
            .route(
                "/user/refersh_token",
                WebPathType::Put,
                Some("刷新令牌"),
                put(s_sys_user::refersh_token),
            )
            .route(
                "/user/login_out",
                WebPathType::Get,
                Some("用户退出"),
                get(s_sys_user::login_out),
            ),
    )
}

pub fn white_sys() -> Router {
    Router::new()
        .route("/sys/auth/login", post(s_sys_user::login))
        .route("/sys/auth/get_captcha", get(s_sys_captcha::get_captcha))
}
