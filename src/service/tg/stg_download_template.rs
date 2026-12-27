use crate::model::tg::args::atg_download_template::*;
use crate::model::tg::model::mtg_download_template::TgDownloadTemplateModel;
use crate::service::prelude::*;
use validator::Validate;

pub async fn list() -> impl IntoResponse {
    match TgDownloadTemplateModel::list().await {
        Ok(list) => ApiResponse::ok(list),
        Err(error) => ApiResponse::<TgDownloadTemplateList>::from_result(Err(error)),
    }
}

pub async fn save(VJson(arg): VJson<TgDownloadTemplateSave>) -> impl IntoResponse {
    if let Err(error) = arg.validate() {
        return ApiResponse::bad_request(format!("参数校验失败: {error}"));
    }
    ApiResponse::from_result(super::stg_download::save_template(arg).await)
}

pub async fn delete(VQuery(arg): VQuery<TgDownloadTemplateId>) -> impl IntoResponse {
    ApiResponse::from_result(TgDownloadTemplateModel::delete(arg.id).await)
}
