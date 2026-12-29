use fs_err as fs;

use crate::common::{error::Result, tera};
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_variant::to_variant_name;
use std::collections::HashMap;
use std::env;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AppConfig {
    pub logger: Logger,
    pub server: Server,
    pub databases: Vec<DbCfg>,
    #[serde(default)]
    pub db_routing: Option<DbRoutingCfg>,
    pub cache: CacheConfig,
    #[serde(default)]
    pub workers: Workers,
    pub auth: Auth,
    pub snowgenera: SnowGenerator,
    pub system: System,
}

impl AppConfig {
    pub fn init() -> Self {
        let env = env::var("environment").unwrap_or_else(|_| "development".to_string());
        AppConfig::load(env).unwrap()
    }

    pub fn load(env: String) -> Result<Self> {
        let path = env::current_dir().unwrap();

        let path = path.join("config");
        let files = path.join(format!("{env}.yaml"));

        let content = fs::read_to_string(files).expect("msg");
        let rendered = tera::render_string(&content, &json!({}))?;
        let s = serde_yaml::from_str(&rendered);
        let appconfi: AppConfig = s.unwrap();
        Ok(appconfi)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct System {
    /// 超级管理员账号
    pub super_role: Vec<i64>,
    /// 是否开启登录验证码，false 时登录跳过验证码校验
    #[serde(default = "default_true")]
    pub captcha_enable: bool,
}

fn default_true() -> bool {
    true
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Ssl {
    pub enable: bool,
    pub key: String,
    pub cert: String,
}

//
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SnowGenerator {
    pub machine_id: i32,
    pub node_id: i32,
}
/// Logger configuration
///
/// The Loco logging stack is built on `tracing`, using a carefuly
/// crafted stack of filters and subscribers. We filter out noise,
/// apply a log level across your app, and sort out back traces for
/// a great developer experience.
///
/// Example (development):
/// ```yaml
/// # config/development.yaml
/// logger:
///   enable: true
///   pretty_backtrace: true
///   level: debug
///   format: compact
/// ```
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Logger {
    pub enable: bool,

    /// Enable nice display of backtraces, in development this should be on.
    /// Turn it off in performance sensitive production deployments.
    #[serde(default)]
    pub pretty_backtrace: bool,

    /// Set the logger level.
    ///
    /// * options: `trace` | `debug` | `info` | `warn` | `error`
    pub level: LogLevel,

    /// Set the logger format.
    ///
    /// * options: `compact` | `pretty` | `json`
    pub format: Format,

    /// Override our custom tracing filter.
    ///
    /// Set this to your own filter if you want to see traces from internal
    /// libraries. See more [here](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html#directives)
    pub override_filter: Option<String>,

    pub log_file_cache: bool,
    pub log_dir: String,
    pub file_name: String,
}
#[derive(Debug, Default, Clone, Deserialize, Serialize)]
pub enum LogLevel {
    /// The "off" level.
    #[serde(rename = "off")]
    Off,
    /// The "trace" level.
    #[serde(rename = "trace")]
    Trace,
    /// The "debug" level.
    #[serde(rename = "debug")]
    Debug,
    /// The "info" level.
    #[serde(rename = "info")]
    #[default]
    Info,
    /// The "warn" level.
    #[serde(rename = "warn")]
    Warn,
    /// The "error" level.
    #[serde(rename = "error")]
    Error,
}
impl std::fmt::Display for LogLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        to_variant_name(self).expect("only enum supported").fmt(f)
    }
}
#[derive(Debug, Default, Clone, Deserialize, Serialize, PartialEq)]
pub enum Format {
    #[serde(rename = "compact")]
    #[default]
    Compact,
    #[serde(rename = "pretty")]
    Pretty,
    #[serde(rename = "json")]
    Json,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct DbCfg {
    pub name: String,
    pub uri: String,
    /// Seed an empty local SQLite database on first start only.
    #[serde(default)]
    pub bootstrap: bool,
    #[serde(default = "default_max_connections")]
    pub max_connections: u32,
    #[serde(default = "default_min_connections")]
    pub min_connections: u32,
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout: u64,
    #[serde(default = "default_idle_timeout_ms")]
    pub idle_timeout: u64,
    #[serde(default)]
    pub enable_logging: bool,
}
fn default_max_connections() -> u32 {
    16
}
fn default_min_connections() -> u32 {
    1
}
fn default_connect_timeout_ms() -> u64 {
    3000
}
fn default_idle_timeout_ms() -> u64 {
    300_000
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReadStrategy {
    #[default]
    RoundRobin,
    Random,
    Weighted,
}

fn default_retry_attempts() -> usize {
    2
}
fn default_circuit_break_ms() -> u64 {
    30_000
}
fn default_fallback_to_write() -> bool {
    true
}
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct DbRoutingCfg {
    pub default: Option<String>,
    pub write: Option<String>,
    pub reads: Option<Vec<String>>,

    pub read_strategy: ReadStrategy,

    #[serde(default)]
    pub read_weights: Option<HashMap<String, u32>>,

    #[serde(default = "default_retry_attempts")]
    pub retry_attempts: usize,

    #[serde(default = "default_circuit_break_ms")]
    pub circuit_break_ms: u64,

    #[serde(default = "default_fallback_to_write")]
    pub fallback_to_write: bool,
}

/// User authentication configuration.
///
/// Example (development):
/// ```yaml
/// # config/development.yaml
/// auth:
///   jwt:
///     secret: <your secret>
///     expiration: 604800 # 7 days
/// ```
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Auth {
    /// JWT authentication config
    pub jwt: JWT,
}

/// JWT configuration structure.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct JWT {
    /// The location where JWT tokens are expected to be found during
    /// authentication.
    pub location: Option<JWTLocation>,
    /// The secret key For JWT token
    pub secret: String,
    /// The expiration time for authentication tokens
    pub expiration: i64,
}

/// Defines the authentication mechanism for middleware.
///
/// This enum represents various ways to authenticate using JSON Web Tokens
/// (JWT) within middleware.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "from")]
pub enum JWTLocation {
    /// Authenticate using a Bearer token.
    Bearer,
    /// Authenticate using a token passed as a query parameter.
    Query { name: String },
    /// Authenticate using a token stored in a cookie.
    Cookie { name: String },
}

/// Server configuration structure.
///
/// Example (development):
/// ```yaml
/// # config/development.yaml
/// server:
///   port: {{ get_env(name="NODE_PORT", default=3000) }}
///   host: http://localhost
///   middlewares:
///     limit_payload:
///       enable: true
///       body_limit: 5mb
///     logger:
///       enable: true
///     catch_panic:
///       enable: true
///     timeout_request:
///       enable: true
///       timeout: 5000
///     compression:
///       enable: true
///     cors:
///       enable: true
/// ```
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Server {
    /// The server domain name.
    pub domainname: String,
    /// The address on which the server should listen on for incoming
    /// connections.
    #[serde(default = "default_binding")]
    pub binding: String,
    /// The port on which the server should listen for incoming connections.
    pub port: i32,
    /// The webserver host
    pub host: String,
    /// Identify via the `Server` header
    pub ident: Option<String>,
    /// The directory where the static files will be served from.
    pub static_dir: String,
    /// The directory where the web server should serve static files from.
    pub web_dir: String,
    /// The directory where the web server should serve uploaded files from.
    pub upload_dir: String,
    /// Middleware configurations for the server, including payload limits,
    /// logging, and error handling.
    pub middlewares: Middlewares,
    /// SSL configuration for the server.
    pub ssl: Ssl,
}
const DEFAULT_SERVER_BINDING: &str = "0.0.0.0";
fn default_binding() -> String {
    DEFAULT_SERVER_BINDING.to_string()
}

impl Server {
    #[must_use]
    pub fn full_url(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// Telegram worker configuration
/// Example (development):
/// ```yaml
/// # config/development.yaml
/// workers:
///   tg_max_concurrent_tasks: 1
///   tg_monitor_batch_size: 20
///   tg_max_backfill_items: 500
///   tg_image_memory_mib: 128
///   tg_ffmpeg_threads: 1
///   # tg_x264_lookahead: 8
///   tg_ffmpeg_low_priority: true
///   tg_sequential_downloads: true
/// ```
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Workers {
    /// Concurrent TG download/publish cycles in this process. Omit for no cap.
    #[serde(default)]
    pub tg_max_concurrent_tasks: Option<std::num::NonZeroU16>,
    /// Give queued tasks a turn after this many files or completed delivery groups.
    #[serde(default)]
    pub tg_files_per_turn: Option<std::num::NonZeroU16>,
    /// Also yield after this many MiB, at a file or complete album boundary.
    #[serde(default)]
    pub tg_mib_per_turn: Option<std::num::NonZeroU32>,
    /// Process-wide limit shared by file transfers and account/Bot uploads.
    #[serde(default)]
    pub tg_max_concurrent_transfers: Option<std::num::NonZeroU8>,
    /// Per-task file and per-file chunk ceilings, including resumable downloads.
    #[serde(default)]
    pub tg_max_files_per_task: Option<std::num::NonZeroU8>,
    #[serde(default)]
    pub tg_max_chunks_per_file: Option<std::num::NonZeroU8>,
    /// Download-only ceiling for task-selected threads. Fall back to the shared
    /// chunk ceiling when omitted, leaving upload resource limits independent.
    #[serde(default)]
    pub tg_max_download_chunks_per_file: Option<std::num::NonZeroU8>,
    /// Shared by image work, copies, FFmpeg and ffprobe, never by network waits.
    #[serde(default)]
    pub tg_max_concurrent_media: Option<std::num::NonZeroU8>,
    /// Limit the longer display edge on actual video encodes, including previews.
    #[serde(default, deserialize_with = "video_encode_edge")]
    pub tg_max_encode_edge: Option<u16>,
    /// Target items in one incremental scan, capped at the previous 200-item limit.
    #[serde(default)]
    pub tg_monitor_batch_size: Option<std::num::NonZeroU16>,
    /// Reject oversized download-only initial scans before files or cursor commits.
    /// Daily-budgeted publishers use paged history and their own admission quota.
    #[serde(default)]
    pub tg_max_backfill_items: Option<std::num::NonZeroU16>,
    /// Per-image decode and resize buffer budget. This does not cap process RSS.
    #[serde(default)]
    pub tg_image_memory_mib: Option<std::num::NonZeroU16>,
    /// FFmpeg worker threads per codec/filter pool. Omit to use FFmpeg defaults.
    #[serde(default)]
    pub tg_ffmpeg_threads: Option<std::num::NonZeroU8>,
    /// Rate-control lookahead of the main libx264 video. Omit to keep its preset.
    #[serde(default, deserialize_with = "x264_lookahead")]
    pub tg_x264_lookahead: Option<u8>,
    /// On Linux, give HTTP requests priority over FFmpeg when the CPU is busy.
    #[serde(default)]
    pub tg_ffmpeg_low_priority: bool,
    /// Wait for each media chunk to be written before requesting the next one.
    #[serde(default)]
    pub tg_sequential_downloads: bool,
}

fn video_encode_edge<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<u16>, D::Error> {
    let edge = Option::<u16>::deserialize(input)?;
    if edge.is_some_and(|value| !(2..=7680).contains(&value)) {
        return Err(serde::de::Error::custom(
            "tg_max_encode_edge must be between 2 and 7680 pixels",
        ));
    }
    Ok(edge)
}

fn x264_lookahead<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<u8>, D::Error> {
    let value = Option::<u8>::deserialize(input)?;
    if value.is_some_and(|frames| frames > 250) {
        return Err(serde::de::Error::custom(
            "tg_x264_lookahead must be between 0 and 250 frames",
        ));
    }
    Ok(value)
}

/// Server middleware configuration structure.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Middlewares {
    /// Middleware that enable compression for the response.
    pub compression: Option<EnableMiddleware>,
    /// Middleware that enable etag cache headers.
    pub etag: Option<EnableMiddleware>,
    /// Middleware that limit the payload request.
    pub limit_payload: Option<LimitPayloadMiddleware>,
    /// Middleware that improve the tracing logger and adding trace id for each
    /// request.
    pub logger: Option<EnableMiddleware>,
    /// catch any code panic and log the error.
    pub catch_panic: Option<EnableMiddleware>,
    /// Setting a global timeout for the requests
    pub timeout_request: Option<TimeoutRequestMiddleware>,
    /// Setting cors configuration
    pub cors: Option<CorsMiddleware>,
    /// Serving static assets
    #[serde(rename = "static")]
    pub static_assets: Option<StaticAssetsMiddleware>,
}

/// Static asset middleware configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StaticAssetsMiddleware {
    pub enable: bool,
    /// Check that assets must exist on disk
    pub must_exist: bool,
    /// Assets location
    pub folder: FolderAssetsMiddleware,
    /// Fallback page for a case when no asset exists (404). Useful for SPA
    /// (single page app) where routes are virtual.
    pub fallback: String,
    /// Enable `precompressed_gzip`
    #[serde(default = "bool::default")]
    pub precompressed: bool,
}

/// Asset folder config.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FolderAssetsMiddleware {
    /// Uri for the assets
    pub uri: String,
    /// Path for the assets
    pub path: String,
}

/// CORS middleware configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CorsMiddleware {
    pub enable: bool,
    /// Allow origins
    pub allow_origins: Option<Vec<String>>,
    /// Allow headers
    pub allow_headers: Option<Vec<String>>,
    /// Allow methods
    pub allow_methods: Option<Vec<String>>,
    /// Max age
    pub max_age: Option<u64>,
}

/// Timeout middleware configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TimeoutRequestMiddleware {
    pub enable: bool,
    // Timeout request in milliseconds
    pub timeout: u64,
}

/// Limit payload size middleware configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LimitPayloadMiddleware {
    pub enable: bool,
    /// Body limit. for example: 5mb
    pub body_limit: String,
}

/// A generic middleware configuration that can be enabled or
/// disabled.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EnableMiddleware {
    pub enable: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CacheConfig {
    pub cache_type: String,
    pub namespace: Option<String>,
    pub url: Option<String>,
    pub pool_size: Option<u32>,
}

#[cfg(test)]
mod lowmem_tests {
    use super::*;

    #[test]
    fn multi_limits_are_opt_in_and_zero_is_invalid() {
        let parse = |text: &str| serde_yaml::from_str::<Workers>(text);
        let old = parse("{}").unwrap();
        assert!(old.tg_files_per_turn.is_none() && old.tg_max_concurrent_media.is_none());
        assert!(old.tg_max_concurrent_transfers.is_none() && old.tg_max_files_per_task.is_none());
        assert!(old.tg_max_chunks_per_file.is_none() && old.tg_max_encode_edge.is_none());
        assert!(old.tg_max_download_chunks_per_file.is_none());
        for setting in [
            "tg_files_per_turn",
            "tg_mib_per_turn",
            "tg_max_concurrent_transfers",
            "tg_max_files_per_task",
            "tg_max_chunks_per_file",
            "tg_max_download_chunks_per_file",
            "tg_max_concurrent_media",
            "tg_max_encode_edge",
        ] {
            assert!(parse(&format!("{setting}: 0")).is_err());
        }
        assert!(parse("tg_max_encode_edge: 1").is_err());
        assert!(parse("tg_max_encode_edge: 7681").is_err());
    }

    #[test]
    #[ignore = "requires isolated TGDOWN_DATABASE_URL and TGDOWN_JWT_SECRET values"]
    fn lowmem_multi_profile_limits_resources_independently() {
        let config = AppConfig::load("lowmem-multi".into()).unwrap();
        let w = config.workers;
        assert_eq!(w.tg_max_concurrent_tasks.unwrap().get(), 3);
        assert_eq!(w.tg_files_per_turn.unwrap().get(), 4);
        assert_eq!(w.tg_mib_per_turn.unwrap().get(), 128);
        assert_eq!(w.tg_image_memory_mib.unwrap().get(), 128);
        assert_eq!(w.tg_max_concurrent_transfers.unwrap().get(), 2);
        assert_eq!(w.tg_max_files_per_task.unwrap().get(), 1);
        assert_eq!(w.tg_max_chunks_per_file.unwrap().get(), 2);
        assert_eq!(w.tg_max_download_chunks_per_file.unwrap().get(), 16);
        assert_eq!(w.tg_max_concurrent_media.unwrap().get(), 1);
        assert_eq!(w.tg_max_encode_edge, Some(1920));
        assert_eq!(w.tg_x264_lookahead, Some(8));
        assert!(w.tg_ffmpeg_low_priority && !w.tg_sequential_downloads);
        assert_eq!(w.tg_ffmpeg_threads.unwrap().get(), 1);
        assert_eq!(config.databases.len(), 1);
        assert_eq!(config.databases[0].max_connections, 4);
        assert!(config.databases[0].uri == std::env::var("TGDOWN_DATABASE_URL").unwrap());
        assert!(config.auth.jwt.secret == std::env::var("TGDOWN_JWT_SECRET").unwrap());
    }

    #[test]
    fn x264_lookahead_is_opt_in_and_zero_is_explicit() {
        let parse = |text: &str| serde_yaml::from_str::<Workers>(text);
        assert_eq!(parse("{}").unwrap().tg_x264_lookahead, None);
        for frames in [0, 8, 250] {
            assert_eq!(
                parse(&format!("tg_x264_lookahead: {frames}"))
                    .unwrap()
                    .tg_x264_lookahead,
                Some(frames)
            );
        }
        for value in ["-1", "251", "256", "8.5", "true"] {
            assert!(parse(&format!("tg_x264_lookahead: {value}")).is_err());
        }
    }

    #[test]
    #[ignore = "requires isolated TGDOWN_DATABASE_URL and TGDOWN_JWT_SECRET values; no I/O beyond config"]
    fn lowmem_profile_loads_one_pool_and_bounded_workers() {
        let config = AppConfig::load("lowmem".into()).unwrap();
        assert_eq!(config.databases.len(), 1);
        let db = &config.databases[0];
        assert_eq!((db.min_connections, db.max_connections), (1, 4));
        assert!(db.uri == std::env::var("TGDOWN_DATABASE_URL").unwrap());
        assert!(config.auth.jwt.secret == std::env::var("TGDOWN_JWT_SECRET").unwrap());
        let routing = config.db_routing.unwrap();
        assert_eq!(routing.default.as_ref(), Some(&db.name));
        assert_eq!(routing.write.as_ref(), Some(&db.name));
        assert!(routing.reads.unwrap_or_default().is_empty());
        assert_eq!(config.workers.tg_max_concurrent_tasks.unwrap().get(), 1);
        assert_eq!(config.workers.tg_monitor_batch_size.unwrap().get(), 20);
        assert_eq!(config.workers.tg_max_backfill_items.unwrap().get(), 500);
        assert_eq!(config.workers.tg_image_memory_mib.unwrap().get(), 128);
        assert_eq!(config.workers.tg_ffmpeg_threads.unwrap().get(), 1);
        assert_eq!(config.workers.tg_x264_lookahead, None);
        assert!(config.workers.tg_ffmpeg_low_priority);
        assert!(config.workers.tg_sequential_downloads);
        assert_eq!(config.cache.cache_type, "memory");
        assert!(config.cache.pool_size.is_some());
    }
}
