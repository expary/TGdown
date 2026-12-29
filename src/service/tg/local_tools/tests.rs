use super::*;
use sha2::{Digest, Sha256};
use std::{fs, io::Read};

#[tokio::test]
async fn status_is_passive_and_component_actions_require_an_admin() {
    use axum::http::StatusCode;
    let other = UserInfo {
        rid: -1,
        ..Default::default()
    };
    assert_eq!(
        status(Extension(other.clone())).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        action(
            Extension(other),
            VJson(Action {
                action: Operation::InstallFfmpeg
            })
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert!(JOB.lock().is_none());
    let existed = Path::new(ROOT).exists();
    let response = status(Extension(UserInfo {
        rid: APPCOFIG.system.super_role[0],
        ..Default::default()
    }))
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let data = &value["data"];
    assert_eq!(data["os"], OS);
    assert_eq!(data["arch"], ARCH);
    assert!(data["ffmpeg"].is_object() && data["bot_api"].is_object());
    assert!(data["job"].is_null());
    assert!(JOB.lock().is_none());
    assert_eq!(Path::new(ROOT).exists(), existed);
}

#[test]
fn pinned_packages_match_runtime_architectures() {
    for os in ["linux", "windows"] {
        for arch in ["aarch64", "x86_64"] {
            for tool in [Tool::BotApi, Tool::Ffmpeg] {
                let p = packages::select(tool, os, arch).unwrap();
                assert!(p.url.starts_with("https://github.com/"));
                assert!(p.url.contains(p.provider));
                assert_eq!(hex::decode(p.sha256).unwrap().len(), 32);
                assert_eq!(p.url.ends_with(".zip"), os == "windows");
                assert_eq!(
                    p.compat_x64,
                    os == "windows" && arch == "aarch64" && tool == Tool::BotApi
                );
                assert_eq!(p.url.contains("arm64"), arch == "aarch64" && !p.compat_x64);
            }
        }
    }
    assert!(packages::select(Tool::Ffmpeg, "linux", "x86").is_none());
    assert!(packages::select(Tool::BotApi, "macos", "aarch64").is_none());
}

#[test]
fn ignores_untrusted_instructions_and_invalid_install_markers() {
    assert!(serde_json::from_str::<Action>(r#"{"action":"install_ffmpeg"}"#).is_ok());
    assert!(serde_json::from_str::<Action>(
        r#"{"action":"install_bot_api","url":"http://localhost"}"#
    )
    .is_err());
    assert!(serde_json::from_str::<Action>(r#"{"action":"run"}"#).is_err());
    let tmp = tempfile::tempdir().unwrap();
    for name in [
        "rev-/outside-the-dir",
        "rev-..\\not-a-revision",
        "badrev",
        "rev-",
    ] {
        fs::write(tmp.path().join("current"), name).unwrap();
        assert!(active_dir(tmp.path()).is_none());
    }
    let dir = install::staging(tmp.path()).unwrap();
    fs::write(
        tmp.path().join("current"),
        dir.path().file_name().unwrap().to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(active_dir(tmp.path()).unwrap(), dir.path());
}

#[test]
fn parses_real_version_banners_and_rejects_substituted_downloads() {
    assert_eq!(
        process::parse_version("telegram-bot-api", "Bot API 10.5\n").as_deref(),
        Some("10.5")
    );
    assert_eq!(
        process::parse_version(
            "ffmpeg",
            "ffmpeg version n8.1.3-1018-g945159fc5b Copyright\n"
        )
        .as_deref(),
        Some("n8.1.3-1018-g945159fc5b")
    );
    assert_eq!(
        process::parse_version("ffprobe", "ffmpeg version 6.1.1"),
        None
    );
    assert_eq!(process::numeric_version("6.1.1-3ubuntu5"), Some([6, 1, 1]));
    assert_eq!(
        process::numeric_version("n8.1.3-1018-g945159fc5b"),
        Some([8, 1, 3])
    );
    let package = packages::select(Tool::BotApi, "linux", "x86_64").unwrap();
    assert!(install::verify(package, package.size, Sha256::new()).is_err());
    assert!(install::verify(package, 0, Sha256::new()).is_err());
}

#[tokio::test]
async fn incomplete_install_does_not_replace_previous_tools() {
    if !matches!(OS, "windows" | "linux") {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let old = "rev-0123456789ABCDEF";
    fs::write(root.path().join("current"), old).unwrap();
    let package = packages::select(Tool::Ffmpeg, "linux", "x86_64").unwrap();
    let stage = install::staging(root.path()).unwrap();
    let path = stage.path().to_owned();
    assert!(install::activate(Tool::Ffmpeg, package, root.path(), stage)
        .await
        .is_err());
    assert_eq!(active_dir(root.path()).unwrap(), root.path().join(old));
    assert!(!path.exists());
}

#[tokio::test]
#[ignore = "requires the pinned archives in TGDOWN_TEST_PACKAGES; runs native version probes only"]
async fn extract_verified_release_archives() {
    let assets = PathBuf::from(std::env::var_os("TGDOWN_TEST_PACKAGES").unwrap());
    for tool in [Tool::BotApi, Tool::Ffmpeg] {
        for (os, arch) in [
            ("linux", "x86_64"),
            ("linux", "aarch64"),
            ("windows", "x86_64"),
            ("windows", "aarch64"),
        ] {
            let p = packages::select(tool, os, arch).unwrap();
            let file = assets.join(p.url.rsplit('/').next().unwrap());
            let mut input = fs::File::open(&file).unwrap();
            let mut digest = Sha256::new();
            let mut buffer = vec![0u8; 65536];
            loop {
                let n = input.read(&mut buffer).unwrap();
                if n == 0 {
                    break;
                }
                digest.update(&buffer[..n]);
            }
            install::verify(p, input.metadata().unwrap().len(), digest).unwrap();
            let tmp = tempfile::tempdir_in(&assets).unwrap();
            let stage = install::staging(tmp.path()).unwrap();
            install::extract(tool, p, &file, stage.path()).unwrap();
            if (os, arch) == (OS, ARCH) {
                install::activate(tool, p, tmp.path(), stage).await.unwrap();
                assert!(active_dir(tmp.path()).unwrap().is_dir());
            }
        }
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
#[ignore = "isolated lowmem SQLite and private network namespace with system Bot API and FFmpeg"]
async fn manages_only_its_own_local_server() {
    use axum::http::StatusCode;
    assert_eq!(std::env::var("TGDOWN_ISOLATED_TOOLS").as_deref(), Ok("1"));
    assert_eq!(APPCOFIG.databases.len(), 1);
    assert_eq!(APPCOFIG.databases[0].uri, "sqlite::memory:");
    assert!(!Path::new(ROOT).exists());
    crate::model::tg::schema::ensure_schema().await.unwrap();
    let admin = UserInfo {
        rid: APPCOFIG.system.super_role[0],
        ..Default::default()
    };
    let other = UserInfo {
        rid: -1,
        ..Default::default()
    };
    assert_eq!(
        status(Extension(other.clone())).await.status(),
        StatusCode::FORBIDDEN
    );
    let call = |user, op| action(Extension(user), VJson(Action { action: op }));
    assert_eq!(
        call(other, Operation::StartBotApi).await.status(),
        StatusCode::FORBIDDEN
    );
    assert!(JOB.lock().is_none());
    let v = status(Extension(admin.clone())).await;
    assert_eq!(v.status(), StatusCode::OK);
    let value: serde_json::Value =
        serde_json::from_slice(&axum::body::to_bytes(v.into_body(), 65536).await.unwrap()).unwrap();
    let s = &value["data"];
    assert!(s["ffmpeg"]["version"].is_string());
    assert!(s["ffmpeg"]["probe_version"].is_string());
    assert!(s["bot_api"]["version"].is_string());
    assert_eq!(s["bot_state"], "stopped");
    assert!(!Path::new(ROOT).exists());
    let external = tokio::net::TcpListener::bind("127.0.0.1:18081")
        .await
        .unwrap();
    assert_eq!(process::bot_state().await, process::BotState::Occupied);
    assert!(process::start().await.is_err());
    assert!(process::stop().await.is_err());
    assert!(external.local_addr().is_ok());
    drop(external);
    assert_eq!(
        call(admin.clone(), Operation::StartBotApi).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        call(admin.clone(), Operation::StartBotApi).await.status(),
        StatusCode::BAD_REQUEST
    );
    drop(OPERATION.lock().await);
    assert_eq!(JOB.lock().as_ref().unwrap().error, None);
    assert_eq!(process::bot_state().await, process::BotState::Running);
    assert_eq!(
        call(admin, Operation::StopBotApi).await.status(),
        StatusCode::OK
    );
    drop(OPERATION.lock().await);
    assert_eq!(JOB.lock().as_ref().unwrap().error, None);
    assert_eq!(process::bot_state().await, process::BotState::Stopped);
    fs::remove_dir_all(ROOT).unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "network integration, run by itself in a disposable Linux workspace with TGDOWN_TEST_INSTALL=1"]
async fn installs_pinned_components_in_an_empty_working_directory() {
    assert_eq!(std::env::var("TGDOWN_TEST_INSTALL").as_deref(), Ok("1"));
    // The installer is rooted in the server working directory. Never point this test at a real instance.
    let work = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            std::env::set_current_dir(&self.0).unwrap();
        }
    }
    let _restore = Restore(std::env::current_dir().unwrap());
    std::env::set_current_dir(work.path()).unwrap();
    assert!(!Path::new(ROOT).exists());
    assert!(std::env::var_os("TGDOWN_DATABASE_URL").is_none());
    for tool in [Tool::BotApi, Tool::Ffmpeg] {
        let Some(p) = packages::select(tool, OS, ARCH) else {
            continue;
        };
        // Force a fresh install in the sandbox even when the host has a newer version.
        assert!(
            process::inspect(tool, None).await.version.is_none(),
            "run this test binary with an empty PATH"
        );
        *JOB.lock() = Some(Progress {
            tool,
            busy: true,
            received: 0,
            total: p.size,
            log: vec![],
            error: None,
        });
        install::run(tool, p).await.unwrap();
        assert_eq!(JOB.lock().as_ref().unwrap().received, p.size);
        let status = process::inspect(tool, active_dir(&tool.directory()).as_deref()).await;
        assert!(!status.can_install);
        if tool == Tool::Ffmpeg {
            assert!(ffmpeg().is_file() && ffprobe().is_file());
            let encoder = std::process::Command::new(ffmpeg())
                .args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=blue:s=64x48:r=1:d=1",
                    "-c:v",
                    "libx264",
                    "-threads",
                    "1",
                    "sample.mp4",
                ])
                .status()
                .unwrap();
            assert!(encoder.success());
            let probe = std::process::Command::new(ffprobe())
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "stream=width,height",
                    "-of",
                    "csv=p=0",
                    "sample.mp4",
                ])
                .output()
                .unwrap();
            assert!(probe.status.success());
            assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "64,48");
        }
    }
    *JOB.lock() = None;
}
