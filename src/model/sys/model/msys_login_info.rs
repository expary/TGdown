pub use super::args::asys_login_info::*;
pub use super::entity::sys_login_info::{self, ActiveModel, Model as SysLoginInfoModel};
use crate::model::prelude::*;

impl SysLoginInfoModel {
    pub async fn add(arg: LoginInfoAdd) -> Result<SysLoginInfoModel> {
        let db = DB().await;
        let id = GID().await;
        let amodel = sys_login_info::ActiveModel {
            info_id: Set(id),
            user_name: Set(arg.user_name),
            uid: Set(arg.uid),
            device_type: Set(arg.device_type),
            ipaddr: Set(arg.ipaddr),
            login_location: Set(arg.login_location),
            browser: Set(arg.browser),
            os: Set(arg.os),
            status: Set(arg.status),
            net_work: Set(arg.net_work),
            msg: Set(arg.msg),
            login_time: Set(arg.login_time),
        };
        amodel.insert(db).await.map_err(Into::into)
    }
}
