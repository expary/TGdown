use crate::model::prelude::*;

#[derive(Deserialize, Serialize)]
pub struct WhiteJwtAdd {
    pub uid: i64,
    pub token_id: i64,
    pub token_expr: i64,
    pub info_id: i64,
}

#[derive(Deserialize, Serialize)]
pub struct WhiteJwtEdit {
    pub token_id: i64,
    pub token_expr: i64,
}
