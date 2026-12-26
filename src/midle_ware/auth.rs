use super::jwt::UserInfo;
use crate::service::sys::s_sys_role_api;
use axum::{
    extract::{OriginalUri, Request},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

// Authorize from the verified identity, method and original path only. Leave the body
// untouched for Axum's size-limited JSON and multipart extractors.
pub async fn api_fn_mid(
    user: UserInfo,
    OriginalUri(uri): OriginalUri,
    req: Request,
    next: Next,
) -> Response {
    let path = uri.path().strip_prefix("/api").unwrap_or(uri.path());
    let method = req.method().as_str();
    if !s_sys_role_api::check_api_permission(user.rid, path, method).await {
        tracing::warn!(uid = user.uid, method, path, "没有 API 权限");
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "没有API权限"})),
        )
            .into_response();
    }
    tracing::debug!(method, path, "http-request");
    next.run(req).await
}
