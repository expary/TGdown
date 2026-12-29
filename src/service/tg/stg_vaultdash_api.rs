use crate::model::tg::args::atg_vaultdash_api::{TgVaultDashApiId, TgVaultDashApiSave};
use crate::model::tg::model::mtg_vaultdash_api::TgVaultDashApiModel;
use crate::service::prelude::*;
use axum::{response::Response, Extension};

pub async fn list(Extension(user): Extension<UserInfo>) -> Response {
    if !APPCOFIG.system.super_role.contains(&user.rid) {
        return ApiResponse::forbidden("仅管理员可管理入库 API");
    }
    ApiResponse::from_result(TgVaultDashApiModel::list().await.map(|list| {
        json!({"list": list.into_iter().map(|profile| profile.masked()).collect::<Vec<_>>()})
    }))
}

pub async fn options() -> Response {
    ApiResponse::from_result(TgVaultDashApiModel::list().await.map(|list| {
        json!({"list": list.into_iter().map(|profile| json!({"id": profile.id.to_string(), "name": profile.name, "warehouse_id": profile.config.warehouse_id})).collect::<Vec<_>>()})
    }))
}

pub async fn save(
    Extension(user): Extension<UserInfo>,
    VJson(arg): VJson<TgVaultDashApiSave>,
) -> Response {
    if !APPCOFIG.system.super_role.contains(&user.rid) {
        return ApiResponse::forbidden("仅管理员可管理入库 API");
    }
    ApiResponse::from_result(
        TgVaultDashApiModel::save(arg)
            .await
            .map(|profile| profile.masked()),
    )
}

pub async fn delete(
    Extension(user): Extension<UserInfo>,
    VQuery(arg): VQuery<TgVaultDashApiId>,
) -> Response {
    if !APPCOFIG.system.super_role.contains(&user.rid) {
        return ApiResponse::forbidden("仅管理员可管理入库 API");
    }
    if super::stg_download::vaultdash_api_in_use(arg.id).await {
        return ApiResponse::bad_request("该 API 正被未完成的任务使用，请先完成或删除相关任务");
    }
    ApiResponse::from_result(TgVaultDashApiModel::delete(arg.id).await)
}
