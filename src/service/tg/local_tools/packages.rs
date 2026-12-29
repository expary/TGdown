//! Pinned release assets only. The browser never supplies a path, URL or command.
use super::Tool;
use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize)]
pub(super) struct Package {
    pub version: &'static str,
    pub provider: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: u64,
    pub compat_x64: bool,
}

pub(super) fn select(tool: Tool, os: &str, arch: &str) -> Option<Package> {
    // Telegram publishes the server source. This release builds tdlib/telegram-bot-api
    // at e3e9dd8e5b3d7ab8537cd5a10dc31d5ffa8f82d1 with the associated Windows DLLs.
    macro_rules! bot {
        ($suffix:literal, $size:literal, $hash:literal) => {
            Package {
                version: "10.3",
                provider: "SwissCore92/telegram-bot-api-bin",
                url: concat!("https://github.com/SwissCore92/telegram-bot-api-bin/releases/download/v10.3/telegram-bot-api-v10.3-", $suffix),
                size: $size, sha256: $hash, compat_x64: arch == "aarch64" && os == "windows",
            }
        };
    }
    // Retained monthly build, never a moving 'latest' URL. GPL includes libx264.
    macro_rules! video {
        ($suffix:literal, $size:literal, $hash:literal) => {
            Package {
                version: "8.1.3",
                provider: "FFmpeg-Builds/FFmpeg-Builds",
                url: concat!("https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45/ffmpeg-n8.1.3-1018-g945159fc5b-", $suffix),
                size: $size, sha256: $hash, compat_x64: false,
            }
        };
    }
    Some(match (tool, os, arch) {
        (Tool::BotApi, "linux", "x86_64") => bot!(
            "linux-amd64.tar.gz",
            15838036,
            "e4235392510fef9244225cf7d4da09dbf5ffa059ca497b9f711d20cac9a9bf35"
        ),
        (Tool::BotApi, "linux", "aarch64") => bot!(
            "linux-arm64.tar.gz",
            15766726,
            "984a36745fda466bd8e3c7cfd40207a7e34f44f80250a36de014bd8a84a865b7"
        ),
        (Tool::BotApi, "windows", "x86_64" | "aarch64") => bot!(
            "windows-amd64.zip",
            13592768,
            "fa04d68d1693f47e79c85ed62ce64b68e27ac0ca9b06e2a71540dca3746896cc"
        ),
        (Tool::Ffmpeg, "linux", "x86_64") => video!(
            "linux64-gpl-8.1.tar.xz",
            62407624,
            "3bd3f0fbc19de29dc1ab395ca8539cd4f202d6a95be6a7ff7a8e2ddb966f92da"
        ),
        (Tool::Ffmpeg, "linux", "aarch64") => video!(
            "linuxarm64-gpl-8.1.tar.xz",
            52312220,
            "ecc3b94e08441bbb1d1ed4e1d27c6000d8f8e7069a74661db639b8228fce6fdd"
        ),
        (Tool::Ffmpeg, "windows", "x86_64") => video!(
            "win64-gpl-8.1.zip",
            197534738,
            "69f58130894c67902d03a475cc3faec8ed621118f803b32a954d430035762264"
        ),
        (Tool::Ffmpeg, "windows", "aarch64") => video!(
            "winarm64-gpl-8.1.zip",
            137950684,
            "2c33782b84f6f6693a6a850a0905cfe570cc49016514c72c4c20b71ae52bfdd8"
        ),
        _ => return None,
    })
}
