use super::{active_dir, executable, log, packages, Outcome, Tool, ARCH, OS, ROOT};
use crate::model::tg::model::mtg_app_config::TgAppConfigModel;
use serde::Serialize;
use std::{
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    sync::Mutex,
    time::{sleep, timeout},
};

pub(super) const BOT_URL: &str = "http://127.0.0.1:18081";
const ADDRESS: &str = "127.0.0.1:18081";

#[derive(Clone, Serialize)]
pub(super) struct Component {
    pub(super) version: Option<String>,
    pub(super) probe_version: Option<String>,
    managed: bool,
    package: Option<packages::Package>,
    pub(super) can_install: bool,
}

#[derive(Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub(super) enum BotState {
    Running,
    Stopped,
    Occupied,
}

static BOT: Mutex<Option<Child>> = Mutex::const_new(None);
type Cache = Mutex<Option<(Instant, Component)>>;
static MEDIA: Cache = Mutex::const_new(None);
static SERVER: Cache = Mutex::const_new(None);

pub(super) async fn invalidate() {
    *MEDIA.lock().await = None;
    *SERVER.lock().await = None;
}

// Keep secrets for other TGdown components out of a helper process's environment.
fn command(dir: Option<&Path>, name: &str) -> Command {
    let mut program = Command::new(executable(dir, name));
    program.env_clear().stdin(Stdio::null()).kill_on_drop(true);
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "TMPDIR",
        "LANG",
        "LD_LIBRARY_PATH",
    ] {
        if let Some(value) = std::env::var_os(key) {
            program.env(key, value);
        }
    }
    #[cfg(windows)]
    program.creation_flags(0x08000000); // CREATE_NO_WINDOW
    program
}

pub(super) fn parse_version(name: &str, output: &str) -> Option<String> {
    let header = if name == "telegram-bot-api" {
        "Bot API ".into()
    } else {
        format!("{name} version ")
    };
    let value = output
        .lines()
        .find_map(|s| s.trim().strip_prefix(&header))?
        .split_whitespace()
        .next()?;
    if value.len() > 100 || !value.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(value.to_owned())
}

async fn version(dir: Option<&Path>, name: &str) -> Option<String> {
    let flag = if name == "telegram-bot-api" {
        "--version"
    } else {
        "-version"
    };
    let out = timeout(
        Duration::from_secs(6),
        command(dir, name).arg(flag).output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_version(name, &String::from_utf8_lossy(&out.stdout))
        .or_else(|| parse_version(name, &String::from_utf8_lossy(&out.stderr)))
}

pub(super) fn numeric_version(value: &str) -> Option<[u32; 3]> {
    let mut parts = value
        .trim_start_matches('n')
        .split(|c: char| c != '.' && !c.is_ascii_digit())
        .next()?
        .split('.');
    Some([
        parts.next()?.parse().ok()?,
        parts.next().unwrap_or("0").parse().ok()?,
        parts.next().unwrap_or("0").parse().ok()?,
    ])
}

pub(super) async fn inspect(tool: Tool, dir: Option<&Path>) -> Component {
    let (version, probe_version) = tokio::join!(version(dir, tool.executable()), async {
        if tool == Tool::Ffmpeg {
            version(dir, "ffprobe").await
        } else {
            None
        }
    });
    let package = packages::select(tool, OS, ARCH);
    let can_install = package.is_some_and(|p| {
        let older = |v: &Option<String>| {
            v.as_deref().and_then(numeric_version) < numeric_version(p.version)
        };
        older(&version) || (tool == Tool::Ffmpeg && older(&probe_version))
    });
    Component {
        version,
        probe_version,
        managed: dir.is_some(),
        package,
        can_install,
    }
}

pub(super) async fn component(tool: Tool) -> Component {
    let cache = if tool == Tool::BotApi {
        &SERVER
    } else {
        &MEDIA
    };
    let mut stored = cache.lock().await;
    if let Some((at, data)) = &*stored {
        if at.elapsed() < Duration::from_secs(2)
            || super::JOB.lock().as_ref().is_some_and(|j| j.busy)
        {
            return data.clone();
        }
    }
    let data = inspect(tool, active_dir(&tool.directory()).as_deref()).await;
    *stored = Some((Instant::now(), data.clone()));
    data
}

// A service bound by another application is never identified, adopted or stopped.
pub(super) async fn bot_state() -> BotState {
    let mut slot = BOT.lock().await;
    if let Some(child) = slot.as_mut() {
        if matches!(child.try_wait(), Ok(None)) {
            return BotState::Running;
        }
        *slot = None;
    }
    if TcpListener::bind(ADDRESS).await.is_ok() {
        BotState::Stopped
    } else {
        BotState::Occupied
    }
}

pub(super) async fn start() -> Outcome<()> {
    match bot_state().await {
        BotState::Running => return Err("TGdown 的 Bot API 已在运行".into()),
        BotState::Occupied => return Err("本机 18081 端口不可用，未更改已有服务".into()),
        BotState::Stopped => {}
    }
    let dir = active_dir(&Tool::BotApi.directory());
    if version(dir.as_deref(), "telegram-bot-api").await.is_none() {
        return Err("请先安装可运行的 Telegram Bot API".into());
    }
    let (id, hash) = TgAppConfigModel::effective()
        .await
        .map_err(|_| "无法读取 Telegram 应用设置")?;
    let work = Path::new(ROOT).join("bot-data");
    super::install::private_dir(&work)?;
    // Hold only our child handle. Never use a pid file, process name or a token in argv.
    let mut slot = BOT.lock().await;
    log("正在启动本地 Bot API，等待端口就绪");
    let mut child = command(dir.as_deref(), "telegram-bot-api")
        .args([
            "--local",
            "--http-ip-address=127.0.0.1",
            "--http-port=18081",
            "--verbosity=0",
        ])
        .arg("--dir")
        .arg(work.canonicalize().map_err(|_| "无法读取工作目录")?)
        .env("TELEGRAM_API_ID", id.to_string())
        .env("TELEGRAM_API_HASH", hash)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Bot API 启动失败，请检查执行权限和运行库")?;
    for _ in 0..60 {
        sleep(Duration::from_millis(150)).await;
        if child
            .try_wait()
            .map_err(|_| "无法确认 Bot API 进程状态")?
            .is_some()
        {
            return Err("Bot API 已退出，请检查应用设置、数据目录权限和 18081 端口".into());
        }
        if TcpStream::connect(ADDRESS).await.is_ok() {
            *slot = Some(child);
            log(format!("已启动 · {BOT_URL}"));
            return Ok(());
        }
    }
    Err("Bot API 启动超时，已结束本次启动".into())
}

pub(super) async fn stop() -> Outcome<()> {
    let mut slot = BOT.lock().await;
    let child = slot.as_mut().ok_or("TGdown 尚未启动 Bot API")?;
    if child.try_wait().map_err(|_| "无法获取进程状态")?.is_none() {
        log("正在停止 TGdown 的 Bot API");
        #[cfg(unix)]
        {
            use rustix::process::{kill_process, Pid, Signal};
            if let Some(pid) = child.id().and_then(|id| Pid::from_raw(id as i32)) {
                let _ = kill_process(pid, Signal::TERM);
            }
            timeout(Duration::from_secs(15), child.wait())
                .await
                .map_err(|_| "Bot API 仍在退出，请稍后重新检测")?
                .map_err(|_| "无法等待 Bot API 停止")?;
        }
        #[cfg(not(unix))]
        child.kill().await.map_err(|_| "无法停止 Bot API")?;
    }
    *slot = None;
    log("已停止 TGdown 的 Bot API");
    Ok(())
}
