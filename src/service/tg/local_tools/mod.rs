//! Private application tools. Status is passive. Only a super role may explicitly
//! install a pinned package or manage TGdown's own loopback Bot API child.
mod install;
mod packages;
mod process;
#[cfg(test)]
mod tests;

use crate::service::prelude::{ApiResponse, UserInfo, VJson, APPCOFIG};
use axum::{response::Response, Extension};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::env::consts::{ARCH, EXE_SUFFIX, OS};
use std::path::{Path, PathBuf};
use tokio::sync::Mutex as AsyncMutex;

type Outcome<T> = Result<T, String>;
const ROOT: &str = "data/local-tools";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Tool {
    BotApi,
    Ffmpeg,
}

impl Tool {
    fn executable(self) -> &'static str {
        match self {
            Self::BotApi => "telegram-bot-api",
            Self::Ffmpeg => "ffmpeg",
        }
    }

    fn directory(self) -> PathBuf {
        Path::new(ROOT).join(self.executable())
    }
}

// Only generated revision names are valid. The pointer is committed atomically
// after both programs in a media package have passed their version checks.
fn active_dir(root: &Path) -> Option<PathBuf> {
    let name = std::fs::read_to_string(root.join("current")).ok()?;
    let id = name.strip_prefix("rev-")?;
    if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(root.join(name))
}

fn executable(dir: Option<&Path>, name: &str) -> PathBuf {
    match dir {
        Some(dir) => dir.join(format!("{name}{EXE_SUFFIX}")),
        None => name.into(),
    }
}

pub(super) fn ffmpeg() -> PathBuf {
    executable(active_dir(&Tool::Ffmpeg.directory()).as_deref(), "ffmpeg")
}

pub(super) fn ffprobe() -> PathBuf {
    executable(active_dir(&Tool::Ffmpeg.directory()).as_deref(), "ffprobe")
}

#[derive(Clone, Debug, Serialize)]
struct Progress {
    tool: Tool,
    busy: bool,
    received: u64,
    total: u64,
    log: Vec<String>,
    error: Option<String>,
}

static JOB: Mutex<Option<Progress>> = Mutex::new(None);
static OPERATION: AsyncMutex<()> = AsyncMutex::const_new(());

fn log(message: impl Into<String>) {
    if let Some(job) = JOB.lock().as_mut() {
        job.log.push(message.into());
    }
}

#[derive(Serialize)]
struct Status {
    os: &'static str,
    arch: &'static str,
    bot_api: process::Component,
    ffmpeg: process::Component,
    bot_state: process::BotState,
    bot_url: &'static str,
    job: Option<Progress>,
}

pub async fn status(Extension(user): Extension<UserInfo>) -> Response {
    if !APPCOFIG.system.super_role.contains(&user.rid) {
        return ApiResponse::forbidden("仅管理员可查看本地组件");
    }
    let (bot_api, ffmpeg, bot_state) = tokio::join!(
        process::component(Tool::BotApi),
        process::component(Tool::Ffmpeg),
        process::bot_state()
    );
    ApiResponse::ok(Status {
        os: OS,
        arch: ARCH,
        bot_api,
        ffmpeg,
        bot_state,
        bot_url: process::BOT_URL,
        job: JOB.lock().clone(),
    })
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    InstallBotApi,
    InstallFfmpeg,
    StartBotApi,
    StopBotApi,
}

#[derive(Debug, Deserialize, validator::Validate)]
#[serde(deny_unknown_fields)]
pub struct Action {
    action: Operation,
}

pub async fn action(
    Extension(user): Extension<UserInfo>,
    VJson(request): VJson<Action>,
) -> Response {
    if !APPCOFIG.system.super_role.contains(&user.rid) {
        return ApiResponse::forbidden("仅管理员可管理本地组件");
    }
    let Ok(guard) = OPERATION.try_lock() else {
        return ApiResponse::bad_request("本地组件操作正在进行，请稍后重试");
    };
    let tool = match request.action {
        Operation::InstallFfmpeg => Tool::Ffmpeg,
        _ => Tool::BotApi,
    };
    let install = matches!(
        request.action,
        Operation::InstallFfmpeg | Operation::InstallBotApi
    );
    let package = packages::select(tool, OS, ARCH);
    if install && package.is_none() {
        return ApiResponse::bad_request("暂无匹配的安装包，请将对应版本安装至系统 PATH");
    }
    *JOB.lock() = Some(Progress {
        tool,
        busy: true,
        received: 0,
        total: if install {
            package.map_or(0, |p| p.size)
        } else {
            0
        },
        log: vec![format!("{} · {OS} / {ARCH}", tool.executable())],
        error: None,
    });
    // An HTTP disconnect must not interrupt extraction or a process transition.
    tokio::spawn(async move {
        let _guard = guard;
        let result = tokio::spawn(async move {
            match request.action {
                Operation::StartBotApi => process::start().await,
                Operation::StopBotApi => process::stop().await,
                _ => install::run(tool, package.ok_or("没有可用安装包")?).await,
            }
        })
        .await
        .unwrap_or_else(|_| Err("组件操作意外中断，请重新检测".into()));
        process::invalidate().await;
        if let Some(job) = JOB.lock().as_mut() {
            job.error = result.err();
            job.busy = false;
        }
    });
    ApiResponse::ok("已提交")
}
