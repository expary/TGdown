use crate::model::sys::entity::sys_role_api::{Column, Entity};
use crate::service::prelude::*;
use axum::Extension;
use sea_orm::QuerySelect;
use std::sync::Arc;

pub async fn role_permission_list(
    user: UserInfo,
    Extension(registered): Extension<Arc<Vec<String>>>,
) -> impl IntoResponse {
    if APPCOFIG.system.super_role.contains(&user.rid) {
        return ApiResponse::ok(registered);
    }
    let paths = Entity::find()
        .select_only()
        .column(Column::Api)
        .filter(Column::RoleId.eq(user.rid))
        .into_tuple::<String>()
        .all(DB().await)
        .await;
    ApiResponse::from_result(
        paths
            .map(|mut paths| {
                paths.retain(|path| registered.binary_search(path).is_ok());
                paths
            })
            .map_err(Into::into),
    )
}

pub async fn check_api_permission(rid: i64, api: &str, method: &str) -> bool {
    if APPCOFIG.system.super_role.contains(&rid) {
        return true;
    }
    has_permission(DB().await, rid, api, method).await
}

async fn has_permission(db: &DatabaseConnection, rid: i64, api: &str, method: &str) -> bool {
    // Legacy databases store "Get", while HTTP clients use "GET". Keep the
    // lookup index usable by matching both spellings without a SQL function.
    let legacy = match method {
        "GET" => "Get",
        "PUT" => "Put",
        "POST" => "Post",
        "DELETE" => "Delete",
        _ => return false,
    };
    Entity::find()
        .select_only()
        .column(Column::Id)
        .filter(Column::RoleId.eq(rid))
        .filter(Column::Api.eq(api))
        .filter(Column::Method.is_in([method, legacy]))
        .into_tuple::<i64>()
        .one(db)
        .await
        .is_ok_and(|row| row.is_some())
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn legacy_permissions_match_only_the_granted_role_method_and_path() {
        let db = sea_orm::Database::connect("sqlite::memory:").await.unwrap();
        db.execute_unprepared(
            "CREATE TABLE sys_role_api(id INTEGER, role_id INTEGER, api TEXT, method TEXT);
            INSERT INTO sys_role_api VALUES(1, 2, '/read', 'Get'), (2, 2, '/change', 'PUT');",
        )
        .await
        .unwrap();
        assert!(has_permission(&db, 2, "/read", "GET").await);
        assert!(has_permission(&db, 2, "/change", "PUT").await);
        assert!(!has_permission(&db, 2, "/read", "PUT").await);
        assert!(!has_permission(&db, 3, "/read", "GET").await);
        assert!(!has_permission(&db, 2, "/other", "GET").await);
    }
}
