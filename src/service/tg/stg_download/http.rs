//! HTTP adapters only. Keep application commands independent of Axum.
use super::{commands, fetch::download_impl, queries, resources, scanning::scan_impl};
use crate::model::tg::args::atg_download::{
    TaskView, TgDownloadTaskCreate, TgDownloadTaskId, TgMediaDownload, TgMediaScan,
    TgTaskDetailQuery, TgTaskListQuery,
};
use crate::service::prelude::{ApiResponse, Error, IntoResponse, VJson, VQuery};
use tokio_util::sync::CancellationToken;

pub async fn scan(VJson(arg): VJson<TgMediaScan>) -> impl IntoResponse {
    ApiResponse::from_result(scan_impl(arg).await)
}

pub async fn download(VJson(arg): VJson<TgMediaDownload>) -> impl IntoResponse {
    ApiResponse::from_result(
        download_impl(arg, None, CancellationToken::new())
            .await
            .and_then(|item| {
                item.map(|fetched| fetched.item)
                    .ok_or_else(|| Error::Message("下载已暂停".into()))
            }),
    )
}

pub async fn create_task(VJson(arg): VJson<TgDownloadTaskCreate>) -> impl IntoResponse {
    ApiResponse::from_result(queries::with_name(commands::create(arg).await).await)
}

pub async fn delete_task(VQuery(arg): VQuery<TgDownloadTaskId>) -> impl IntoResponse {
    ApiResponse::from_result(commands::delete(arg.task_id).await)
}

pub async fn pause_task(VJson(arg): VJson<TgDownloadTaskId>) -> impl IntoResponse {
    ApiResponse::from_result(queries::with_name(commands::pause(arg.task_id).await).await)
}

pub async fn resume_task(VJson(arg): VJson<TgDownloadTaskId>) -> impl IntoResponse {
    ApiResponse::from_result(queries::with_name(commands::resume(arg.task_id).await).await)
}

pub async fn task_list(VQuery(query): VQuery<TgTaskListQuery>) -> impl IntoResponse {
    match query.view {
        TaskView::Download => ApiResponse::ok(queries::download_page(query).await),
        TaskView::Full => ApiResponse::ok(queries::list_tasks().await),
        TaskView::Workplace | TaskView::Analysis => ApiResponse::ok(queries::summary(query).await),
    }
}

pub async fn task_resources(VQuery(arg): VQuery<resources::ResourceQuery>) -> impl IntoResponse {
    ApiResponse::from_result(queries::resource_overview(arg).await)
}

pub async fn task_detail(VQuery(arg): VQuery<TgTaskDetailQuery>) -> impl IntoResponse {
    if arg.grouped_id.is_some() && arg.reply_to_message_id.is_some() {
        return ApiResponse::bad_request("相册和回复筛选只能选择一项");
    }
    let result = queries::detail(arg.task_id).await;
    // Large histories must not block the single HTTP worker while encoding.
    tokio::task::spawn_blocking(move || {
        if arg.paged() {
            ApiResponse::from_result(result.map(|detail| queries::detail_page(detail, arg)))
        } else {
            ApiResponse::from_result(result)
        }
    })
    .await
    .unwrap_or_else(|_| ApiResponse::internal_server_error("下载任务详情编码中断"))
}
