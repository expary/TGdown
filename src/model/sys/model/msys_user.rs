pub use super::args::asys_user::*;
pub use super::entity::sys_user::{self, Model as SysUserModel};
use super::entity::sys_white_jwt;
use crate::model::prelude::*;

impl SysUserModel {
    // One indexed lookup per request. Do not cache user roles or revoked login sessions.
    pub async fn session_roles(uid: i64, token_id: i64) -> Result<Option<(i64, i64)>> {
        Ok(sys_user::Entity::find()
            .select_only()
            .columns([sys_user::Column::DeptId, sys_user::Column::RoleId])
            .join(
                JoinType::InnerJoin,
                sys_user::Entity::belongs_to(sys_white_jwt::Entity)
                    .from(sys_user::Column::Id)
                    .to(sys_white_jwt::Column::Uid)
                    .into(),
            )
            .filter(sys_user::Column::Id.eq(uid))
            .filter(sys_white_jwt::Column::TokenId.eq(token_id))
            .filter(sys_white_jwt::Column::DeletedAt.is_null())
            .into_tuple::<(i64, i64)>()
            .one(DB().await)
            .await?)
    }

    pub async fn find_by_username(username: &str) -> Option<SysUserModel> {
        let db = DB().await;
        sys_user::Entity::find()
            .filter(sys_user::Column::UserName.eq(username))
            .one(db)
            .await
            .unwrap_or_default()
    }

    pub async fn find_by_email(email: &str) -> Option<SysUserModel> {
        let db = DB().await;
        sys_user::Entity::find()
            .filter(sys_user::Column::Email.eq(email))
            .one(db)
            .await
            .unwrap_or_default()
    }
    pub async fn find_by_id(id: i64) -> Option<SysUserModel> {
        let db = DB().await;
        sys_user::Entity::find_by_id(id)
            .one(db)
            .await
            .unwrap_or_default()
    }

    pub async fn update_avatar(id: i64, avatar: String) -> Result<String> {
        let db = DB().await;
        sys_user::Entity::update_many()
            .col_expr(sys_user::Column::Avatar, Expr::value(avatar))
            .filter(sys_user::Column::Id.eq(id))
            .exec(db)
            .await?;
        Ok("Success".to_string())
    }

    pub async fn reset_password(uid: i64, arg: ResetPasswordParams) -> Result<String> {
        let db = DB().await;
        let ouser = SysUserModel::find_by_id(uid).await;
        let user = if let Some(user) = ouser {
            user
        } else {
            return Err("Old Password Error".into());
        };
        let hash = user.password.clone();
        let new_password = util::password_job(move || {
            if !util::verify_password(&arg.old_password, &hash) {
                return Err("Password Error".into());
            }
            util::hash_password(&arg.new_password)
        })
        .await?;
        let mut user_active: sys_user::ActiveModel = user.into();

        user_active.password = Set(new_password);
        user_active.update(db).await?;
        Ok("Success".into())
    }
}
