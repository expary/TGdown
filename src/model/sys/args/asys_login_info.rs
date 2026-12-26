use crate::model::prelude::*;

#[derive(Deserialize, Serialize, Clone, Default)]
pub struct LoginInfoAdd {
    pub user_name: String,
    pub uid: i64,
    pub device_type: Option<String>,
    pub ipaddr: Option<String>,
    pub login_location: Option<String>,
    pub browser: Option<String>,
    pub os: Option<String>,
    pub status: Option<String>,
    pub msg: Option<String>,
    pub login_time: Option<DateTime>,
    pub net_work: Option<String>,
}
