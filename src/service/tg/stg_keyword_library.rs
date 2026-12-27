use crate::model::tg::args::atg_keyword_library::*;
use crate::model::tg::model::mtg_keyword_library::TgKeywordLibraryModel;
use crate::service::prelude::*;

pub async fn list() -> impl IntoResponse {
    ApiResponse::from_result(
        TgKeywordLibraryModel::list()
            .await
            .map(|list| TgKeywordLibraryList { list }),
    )
}

pub async fn save(VJson(arg): VJson<TgKeywordLibrarySave>) -> impl IntoResponse {
    ApiResponse::from_result(super::stg_download::save_library(arg).await)
}

pub async fn delete(VQuery(arg): VQuery<TgKeywordLibraryId>) -> impl IntoResponse {
    ApiResponse::from_result(TgKeywordLibraryModel::delete(arg.id).await)
}
