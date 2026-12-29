use super::{active_dir, log, packages::Package, process, Outcome, Tool, JOB};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    time::Duration,
};
use tempfile::{Builder, NamedTempFile, TempDir};
use tokio::io::AsyncWriteExt;

pub(super) fn private_dir(path: &Path) -> Outcome<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .recursive(true)
        .create(path)
        .map_err(|_| "无法创建本地组件目录，请检查 data 目录写入权限".to_owned())
}

fn storage_error(e: io::Error) -> String {
    format!("安装文件读写失败，请检查磁盘空间和目录权限（{}）", e.kind())
}

pub(super) fn verify(package: Package, bytes: u64, digest: Sha256) -> Outcome<()> {
    if bytes != package.size || hex::encode(digest.finalize()) != package.sha256 {
        return Err("安装包大小或 SHA-256 校验失败，已放弃安装".into());
    }
    Ok(())
}

async fn download(root: &Path, package: Package) -> Outcome<NamedTempFile> {
    let archive = NamedTempFile::new_in(root).map_err(storage_error)?;
    let mut writer = tokio::fs::File::from_std(archive.reopen().map_err(storage_error)?);
    let mut digest = Sha256::new();
    let client = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(900))
        .redirect(reqwest::redirect::Policy::limited(4))
        .build()
        .map_err(|_| "无法初始化 HTTPS 下载")?;
    let mut response = client
        .get(package.url)
        .send()
        .await
        .map_err(|_| "连接 GitHub 失败，请检查服务器网络后重试")?;
    if !response.status().is_success() {
        return Err(format!(
            "无法获取安装包（HTTP {}）",
            response.status().as_u16()
        ));
    }
    if response.content_length().is_some_and(|n| n != package.size) {
        return Err("安装包大小与预期不符".into());
    }
    let mut received = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "下载中断或超时，请重试")?
    {
        received += chunk.len() as u64;
        if received > package.size {
            return Err("安装包超过预期大小".into());
        }
        writer.write_all(&chunk).await.map_err(storage_error)?;
        digest.update(&chunk);
        if let Some(job) = JOB.lock().as_mut() {
            job.received = received;
        }
    }
    writer.flush().await.map_err(storage_error)?;
    verify(package, received, digest)?;
    log("安装包大小与 SHA-256 校验通过");
    Ok(archive)
}

// Never unpack archive paths, links, metadata or scripts. Write each required
// regular file only once, using our own fixed basename and size ceiling.
fn write_member(dir: &Path, name: &str, mut input: impl Read) -> io::Result<()> {
    let mut output = File::create_new(dir.join(name))?;
    const LIMIT: u64 = 320 * 1024 * 1024;
    let count = io::copy(&mut input.by_ref().take(LIMIT + 1), &mut output)?;
    if count == 0 || count > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    if !name.ends_with(".txt") {
        use std::os::unix::fs::PermissionsExt;
        output.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    output.sync_all()
}

pub(super) fn extract(tool: Tool, package: Package, archive: &Path, dir: &Path) -> io::Result<()> {
    let file = File::open(archive)?;
    let windows = package.url.ends_with(".zip");
    let names: &[&str] = match (tool, windows) {
        (Tool::BotApi, false) => &["telegram-bot-api", "LICENSE_1_0.txt"],
        (Tool::BotApi, true) => &[
            "telegram-bot-api.exe",
            "libcrypto-3-x64.dll",
            "libssl-3-x64.dll",
            "z.dll",
            "LICENSE_1_0.txt",
        ],
        (Tool::Ffmpeg, false) => &["ffmpeg", "ffprobe", "LICENSE.txt"],
        (Tool::Ffmpeg, true) => &["ffmpeg.exe", "ffprobe.exe", "LICENSE.txt"],
    };
    if windows {
        let mut zip = zip::ZipArchive::new(file)?;
        for idx in 0..zip.len() {
            let mut member = zip.by_index(idx)?;
            if !member.is_file() || member.is_symlink() {
                continue;
            }
            if let Some(name) = names
                .iter()
                .find(|name| member.name().rsplit('/').next() == Some(**name))
            {
                write_member(dir, name, &mut member)?;
            }
        }
    } else {
        let decoder: Box<dyn Read> = if package.url.ends_with(".tar.gz") {
            Box::new(flate2::read::GzDecoder::new(file))
        } else {
            Box::new(lzma_rust2::XzReader::new(io::BufReader::new(file), false))
        };
        let mut tar = tar::Archive::new(decoder);
        for member in tar.entries()? {
            let mut member = member?;
            if !member.header().entry_type().is_file() {
                continue;
            }
            let path = member.path()?.into_owned();
            if let Some(name) = names
                .iter()
                .find(|name| path.file_name().and_then(|s| s.to_str()) == Some(**name))
            {
                write_member(dir, name, &mut member)?;
            }
        }
    }
    if !names.iter().all(|name| dir.join(name).is_file()) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

pub(super) fn staging(root: &Path) -> io::Result<TempDir> {
    Builder::new()
        .prefix("rev-")
        .rand_bytes(16)
        .tempdir_in(root)
}

pub(super) async fn activate(
    tool: Tool,
    package: Package,
    root: &Path,
    stage: TempDir,
) -> Outcome<()> {
    let check = process::inspect(tool, Some(stage.path())).await;
    let expected = process::numeric_version(package.version);
    if check.version.as_deref().and_then(process::numeric_version) != expected
        || (tool == Tool::Ffmpeg
            && check
                .probe_version
                .as_deref()
                .and_then(process::numeric_version)
                != expected)
    {
        let hint = match (tool, std::env::consts::OS) {
            (Tool::BotApi, "linux") => {
                "此包需要 glibc 2.38+、OpenSSL 3、libstdc++ 和 zlib，可改用系统安装的版本"
            }
            (Tool::BotApi, "windows") if package.compat_x64 => "此包需要系统支持 x64 仿真",
            _ => "请检查系统兼容性和执行权限",
        };
        return Err(format!("组件运行或版本检查失败，{hint}"));
    }
    let name = stage
        .path()
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("无法获取版本目录")?;
    let mut marker = NamedTempFile::new_in(root).map_err(storage_error)?;
    marker.write_all(name.as_bytes()).map_err(storage_error)?;
    marker.as_file().sync_all().map_err(storage_error)?;
    marker
        .persist(root.join("current"))
        .map_err(|e| storage_error(e.error))?;
    let _ = stage.keep();
    Ok(())
}

pub(super) async fn run(tool: Tool, package: Package) -> Outcome<()> {
    if tool == Tool::BotApi && process::bot_state().await == process::BotState::Running {
        return Err("请先停止 TGdown 的 Bot API 再安装".into());
    }
    let root = tool.directory();
    let current = process::inspect(tool, active_dir(&root).as_deref()).await;
    if !current.can_install {
        return Err("现有组件可用，版本已满足要求".into());
    }
    private_dir(&root)?;
    log(format!(
        "正在下载 {} · {}",
        package.provider, package.version
    ));
    let archive = download(&root, package).await?;
    log("正在提取程序及所需运行库");
    let stage = staging(&root).map_err(storage_error)?;
    let stage = tokio::task::spawn_blocking(move || {
        extract(tool, package, archive.path(), stage.path())?;
        Ok::<_, io::Error>(stage)
    })
    .await
    .map_err(|_| "解压任务中断")?
    .map_err(|err| format!("提取组件失败，请检查安装包及可用空间（{}）", err.kind()))?;
    log("正在检查可执行文件版本");
    activate(tool, package, &root, stage).await?;
    log(format!("已启用本地版本 {}", package.version));
    Ok(())
}
