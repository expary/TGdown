use super::web_path::{WebPath, WebPathType};
use crate::service::tg::*;
use axum::{
    routing::{delete, get, post, put},
    Router,
};

/// TG 下载工具模块路由
pub fn router_tg() -> WebPath {
    WebPath::new().nest(
        "/tg",
        WebPath::new()
            .nest("/account", tg_account())
            .nest("/login", tg_login_routes())
            .nest("/proxy", tg_proxy_routes())
            .nest("/app_config", tg_app_config_routes())
            .nest("/local_tools", tg_local_tools())
            .nest("/bot_chat", tg_bot_chat())
            .nest("/download", tg_download_routes()),
    )
}

fn tg_local_tools() -> WebPath {
    WebPath::new()
        .route(
            "/vaultdash/list",
            WebPathType::Get,
            Some("查看入库 API 配置"),
            get(stg_vaultdash_api::list),
        )
        .route(
            "/vaultdash/save",
            WebPathType::Post,
            Some("保存入库 API 配置"),
            post(stg_vaultdash_api::save),
        )
        .route(
            "/vaultdash/delete",
            WebPathType::Delete,
            Some("删除入库 API 配置"),
            delete(stg_vaultdash_api::delete),
        )
        .route(
            "/status",
            WebPathType::Get,
            Some("检测本地组件"),
            get(local_tools::status),
        )
        .route(
            "/action",
            WebPathType::Post,
            Some("管理本地组件"),
            post(local_tools::action),
        )
}

fn tg_download_routes() -> WebPath {
    WebPath::new()
        .route(
            "/vaultdash_apis",
            WebPathType::Get,
            Some("获取入库 API 选项"),
            get(stg_vaultdash_api::options),
        )
        .route(
            "/scan",
            WebPathType::Post,
            Some("扫描群组媒体"),
            post(stg_download::scan),
        )
        .route(
            "/download",
            WebPathType::Post,
            Some("下载群组媒体"),
            post(stg_download::download),
        )
        .route(
            "/tasks",
            WebPathType::Get,
            Some("获取 TG 下载任务"),
            get(stg_download::task_list),
        )
        .route(
            "/tasks/detail",
            WebPathType::Get,
            Some("获取 TG 下载任务详情"),
            get(stg_download::task_detail),
        )
        .route(
            "/tasks/resources",
            WebPathType::Get,
            Some("获取任务群组资源统计"),
            get(stg_download::task_resources),
        )
        .route(
            "/tasks/create",
            WebPathType::Post,
            Some("创建 TG 下载任务"),
            post(stg_download::create_task),
        )
        .route(
            "/tasks/delete",
            WebPathType::Delete,
            Some("删除 TG 下载任务"),
            delete(stg_download::delete_task),
        )
        .route(
            "/tasks/pause",
            WebPathType::Post,
            Some("暂停 TG 下载任务"),
            post(stg_download::pause_task),
        )
        .route(
            "/tasks/resume",
            WebPathType::Post,
            Some("继续 TG 下载任务"),
            post(stg_download::resume_task),
        )
        .route(
            "/templates",
            WebPathType::Get,
            Some("获取 TG 下载任务模板"),
            get(stg_download_template::list),
        )
        .route(
            "/templates/save",
            WebPathType::Post,
            Some("保存 TG 下载任务模板"),
            post(stg_download_template::save),
        )
        .route(
            "/templates/delete",
            WebPathType::Delete,
            Some("删除 TG 下载任务模板"),
            delete(stg_download_template::delete),
        )
        .route(
            "/keyword-libraries",
            WebPathType::Get,
            Some("获取 TG 下载关键词词库"),
            get(stg_keyword_library::list),
        )
        .route(
            "/keyword-libraries/save",
            WebPathType::Post,
            Some("保存 TG 下载关键词词库"),
            post(stg_keyword_library::save),
        )
        .route(
            "/keyword-libraries/delete",
            WebPathType::Delete,
            Some("删除 TG 下载关键词词库"),
            delete(stg_keyword_library::delete),
        )
}

/// 无需鉴权的白名单路由（账号模块暂无）
pub fn white_tg() -> Router {
    Router::new()
}

/// 机器人所在群聊/频道
fn tg_bot_chat() -> WebPath {
    WebPath::new()
        .route(
            "/list",
            WebPathType::Get,
            Some("获取机器人所在会话列表"),
            get(stg_bot_chat::list),
        )
        .route(
            "/sync",
            WebPathType::Post,
            Some("同步机器人所在会话"),
            post(stg_bot_chat::sync),
        )
        .route(
            "/add",
            WebPathType::Post,
            Some("添加机器人所在群组或频道"),
            post(stg_bot_chat::add),
        )
        .route(
            "/del",
            WebPathType::Delete,
            Some("删除会话记录"),
            delete(stg_bot_chat::delete),
        )
        .route(
            "/avatar",
            WebPathType::Get,
            Some("获取机器人头像"),
            get(stg_bot_chat::avatar),
        )
        .route(
            "/chat_avatar",
            WebPathType::Get,
            Some("获取机器人所在会话头像"),
            get(stg_bot_chat::chat_avatar),
        )
}

/// TG 账号登录与群组
fn tg_login_routes() -> WebPath {
    WebPath::new()
        .route(
            "/do",
            WebPathType::Post,
            Some("执行登录流程"),
            post(stg_login::login),
        )
        .route(
            "/groups",
            WebPathType::Get,
            Some("获取已加入的群组与频道"),
            get(stg_login::groups),
        )
        .route(
            "/groups/avatar",
            WebPathType::Get,
            Some("获取群组或频道头像"),
            get(stg_login::group_avatar),
        )
        .route(
            "/profile",
            WebPathType::Get,
            Some("获取已登录 TG 账号资料"),
            get(stg_login::profile),
        )
}

/// 应用凭据设置
fn tg_app_config_routes() -> WebPath {
    WebPath::new()
        .route(
            "/get",
            WebPathType::Get,
            Some("获取应用配置"),
            get(stg_app_config::get),
        )
        .route(
            "/save",
            WebPathType::Post,
            Some("保存应用配置"),
            post(stg_app_config::save),
        )
}

/// 代理设置
fn tg_proxy_routes() -> WebPath {
    WebPath::new()
        .route(
            "/test_direct",
            WebPathType::Post,
            Some("检测本机直连 Telegram"),
            post(stg_proxy::test_direct),
        )
        .route(
            "/get",
            WebPathType::Get,
            Some("获取代理配置"),
            get(stg_proxy::get),
        )
        .route(
            "/save",
            WebPathType::Post,
            Some("保存代理配置"),
            post(stg_proxy::save),
        )
        .route(
            "/test",
            WebPathType::Post,
            Some("测试代理连通性"),
            post(stg_proxy::test),
        )
        .route(
            "/test_saved",
            WebPathType::Post,
            Some("测试已保存的代理"),
            post(stg_proxy::test_saved),
        )
}

/// 账号管理
fn tg_account() -> WebPath {
    WebPath::new()
        .route(
            "/list",
            WebPathType::Get,
            Some("获取TG账号列表"),
            get(stg_account::list),
        )
        .route(
            "/add",
            WebPathType::Post,
            Some("新增TG账号"),
            post(stg_account::add),
        )
        .route(
            "/edit",
            WebPathType::Put,
            Some("编辑TG账号"),
            put(stg_account::edit),
        )
        .route(
            "/del",
            WebPathType::Delete,
            Some("删除TG账号"),
            delete(stg_account::delete),
        )
        .route(
            "/check",
            WebPathType::Get,
            Some("检测账号状态"),
            get(stg_account::check),
        )
        .route(
            "/refresh_status",
            WebPathType::Post,
            Some("批量刷新账号状态"),
            post(stg_account::refresh_status),
        )
}
