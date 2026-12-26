pub use super::args::asys_white_jwt::*;
use super::entity::sys_white_jwt;
pub use super::entity::sys_white_jwt::Model as SysWhiteJwtModel;
use crate::model::prelude::*;

impl SysWhiteJwtModel {
    pub async fn add(arg: WhiteJwtAdd) -> Result<SysWhiteJwtModel> {
        let db = DB().await;
        let id = GID().await;
        let now = Local::now().naive_local();
        let amodel = sys_white_jwt::ActiveModel {
            jid: Set(id),
            uid: Set(arg.uid),
            token_id: Set(arg.token_id),
            token_expr: Set(arg.token_expr),
            info_id: Set(arg.info_id),
            created_at: Set(now),
            update_at: Set(now),
            deleted_at: Set(None),
        };
        amodel.insert(db).await.map_err(Into::into)
    }
    pub async fn edit(arg: WhiteJwtEdit) -> Result<String> {
        let db = DB().await;
        sys_white_jwt::Entity::update_many()
            .col_expr(
                sys_white_jwt::Column::TokenExpr,
                Expr::value(arg.token_expr),
            )
            .filter(sys_white_jwt::Column::TokenId.eq(arg.token_id))
            .exec(db)
            .await?;
        Ok("Success".to_string())
    }

    pub async fn revoke(token_id: i64, uid: i64) -> Result<()> {
        let now = Local::now().naive_local();
        sys_white_jwt::Entity::update_many()
            .col_expr(sys_white_jwt::Column::DeletedAt, Expr::value(now))
            .col_expr(sys_white_jwt::Column::UpdateAt, Expr::value(now))
            .filter(sys_white_jwt::Column::TokenId.eq(token_id))
            .filter(sys_white_jwt::Column::Uid.eq(uid))
            .exec(DB().await)
            .await?;
        Ok(())
    }
}
