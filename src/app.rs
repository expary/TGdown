use crate::api::WebApi;
use crate::config::appconfig::LogLevel;
use crate::config::APPCOFIG;

use axum::http::{header::CACHE_CONTROL, HeaderValue};
use axum::middleware;
use axum::response::IntoResponse;
use axum::{http::StatusCode, Router};
use axum_server::tls_rustls::RustlsConfig;

use std::env;
use std::time::Duration;
use tokio::signal;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::compression::predicate::NotForContentType;
use tower_http::compression::{CompressionLayer, DefaultPredicate, Predicate};
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeader;
use tower_http::timeout::TimeoutLayer;
use tracing::info;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::{
    fmt::{self, time},
    EnvFilter, Registry,
};

use crate::cache::CacheManager;
use crate::db::DB;
use crate::midle_ware::ApiMid;

use crate::model::sys::model::msys_menu::SysMenuModel;
use crate::service::tg::stg_download;

#[derive(Default)]
pub struct App;

impl App {
    pub fn app_version() -> String {
        format!("{} {}", Self::app_name(), env!("CARGO_PKG_VERSION"))
    }
    pub fn app_name() -> &'static str {
        "TGdown"
    }
    async fn db_init(&self) -> Result<(), Box<dyn std::error::Error>> {
        let _db = DB().await;
        #[cfg(feature = "sqlite")]
        if let Err(error) = crate::db::sqlite::ensure_auth_indexes(_db).await {
            tracing::warn!(%error, "无法创建登录或角色查询索引");
        }
        crate::model::tg::schema::ensure_schema()
            .await
            .map_err(|e| format!("Failed to initialize Telegram database schema: {e}"))?;
        CacheManager::init()
            .await
            .map_err(|e| format!("Failed to initialize cache manager: {e}"))?;
        if let Err(error) = stg_download::restore_tasks().await {
            tracing::warn!("无法恢复 TG 下载任务: {}", error);
        }
        if let Err(error) = SysMenuModel::normalize_tg_download_menu().await {
            tracing::warn!("无法归一化 TG 下载菜单: {}", error);
        }
        Ok(())
    }

    pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
        let lconfig = APPCOFIG.logger.clone();

        // The default tracing-appender buffer reserves 128,000 slots per writer.
        let writer = || {
            tracing_appender::non_blocking::NonBlockingBuilder::default().buffered_lines_limit(1024)
        };
        let (std_non_blocking, _guard) = writer().finish(std::io::stdout());
        let file = (lconfig.enable && lconfig.log_file_cache).then(|| {
            writer().finish(tracing_appender::rolling::hourly(
                lconfig.log_dir,
                lconfig.file_name,
            ))
        });

        let get_level = match lconfig.level {
            LogLevel::Trace => tracing::Level::TRACE,
            LogLevel::Debug => tracing::Level::DEBUG,
            LogLevel::Info => tracing::Level::INFO,
            LogLevel::Warn => tracing::Level::WARN,
            LogLevel::Error => tracing::Level::ERROR,
            _ => tracing::Level::INFO,
        };

        let format = fmt::format()
            .with_level(true)
            .with_target(true)
            .with_thread_ids(true)
            .with_timer(time::LocalTime::rfc_3339())
            .compact();

        let logger = Registry::default()
            .with(EnvFilter::from_default_env().add_directive(get_level.into()))
            .with(
                fmt::Layer::default()
                    .with_writer(std_non_blocking)
                    .event_format(format.clone())
                    .pretty(),
            )
            .with(file.as_ref().map(|(output, _)| {
                fmt::Layer::default()
                    .with_writer(output.clone())
                    .event_format(format)
            }));

        tracing::subscriber::set_global_default(logger)?;
        App.start()
            .await
            .inspect_err(|error| tracing::error!(%error, "Server stopped with an error"))
    }

    fn routes(&self) -> Router {
        let serverconfig = APPCOFIG.server.clone();
        let staticdir = ServeDir::new(serverconfig.static_dir);
        let webdir = ServeDir::new(serverconfig.web_dir);
        // The HTML entry names the current hashed JS/CSS bundles. Revalidate it
        // on navigation without disabling caching for the assets themselves.
        let entry = SetResponseHeader::overriding(
            webdir.clone(),
            CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        );
        Router::new()
            .route_service("/", entry.clone())
            .route_service("/index.html", entry)
            .nest_service("/static", staticdir)
            .nest("/api", WebApi::routers().layer(middleware::from_fn(ApiMid)))
            .nest("/api", WebApi::white_routers())
            .fallback_service(webdir)
    }

    pub async fn start(self) -> Result<(), Box<dyn std::error::Error>> {
        let serverconfig = APPCOFIG.server.clone();
        let addr = format!("{}:{}", serverconfig.binding, serverconfig.port);

        // Hold the actual listener throughout initialization so a second instance
        // cannot start workers on the same address, even during a slow restore.
        let listener = tokio::net::TcpListener::bind(&addr)
            .await
            .map_err(|e| format!("Failed to bind to address {addr}: {e}"))?;
        let tls = if serverconfig.ssl.enable {
            // The client and server dependencies enable both ring and aws-lc-rs.
            // Rustls cannot infer a default in this build. Honor an existing one.
            let _ = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().install_default();
            let config = RustlsConfig::from_pem_file(serverconfig.ssl.cert, serverconfig.ssl.key)
                .await
                .map_err(|e| format!("Failed to load TLS config for {addr}: {e}"))?;
            Some(config)
        } else {
            None
        };
        let serve = async {
            if let Some(config) = tls {
                let server = axum_server::from_tcp_rustls(listener.into_std()?, config)?;
                self.db_init().await?;
                let app = self.configure_middlewares(self.routes());
                let handle = axum_server::Handle::new();
                tokio::spawn({
                    let handle = handle.clone();
                    async move {
                        App::shutdown_signal().await;
                        handle.graceful_shutdown(Some(Duration::from_secs(30)));
                    }
                });
                info!("Starting HTTPS server on {addr}");
                server
                    .handle(handle)
                    .serve(app.into_make_service())
                    .await
                    .map_err(|e| format!("HTTPS server error on {addr}: {e}"))?;
            } else {
                self.db_init().await?;
                let app = self.configure_middlewares(self.routes());
                info!("Starting HTTP server on {addr}");
                axum::serve(listener, app.into_make_service())
                    .with_graceful_shutdown(App::shutdown_signal())
                    .await
                    .map_err(|e| format!("HTTP server error on {addr}: {e}"))?;
            }

            Ok(())
        };
        let trends = crate::service::sys::s_sys_server_info::start_trends();
        let result = serve.await;
        crate::service::sys::s_sys_server_info::stop_trends();
        let _ = trends.await;
        result
    }

    fn configure_cors(&self, serverconfig: &crate::config::appconfig::Server) -> CorsLayer {
        let mut cors = CorsLayer::new();

        if let Some(corsconfig) = serverconfig.middlewares.cors.clone() {
            if corsconfig.enable {
                if let Some(allow_origins) = corsconfig.allow_origins {
                    let origins: Result<Vec<_>, _> = allow_origins
                        .into_iter()
                        .map(|origin| origin.parse())
                        .collect();
                    if let Ok(origins) = origins {
                        cors = cors.allow_origin(origins);
                    }
                }

                if let Some(allow_headers) = corsconfig.allow_headers {
                    let headers: Result<Vec<_>, _> = allow_headers
                        .into_iter()
                        .map(|header| header.parse())
                        .collect();
                    if let Ok(headers) = headers {
                        cors = cors.allow_headers(headers);
                    }
                }

                if let Some(allow_methods) = corsconfig.allow_methods {
                    let methods: Result<Vec<_>, _> = allow_methods
                        .into_iter()
                        .map(|method| method.parse())
                        .collect();
                    if let Ok(methods) = methods {
                        cors = cors.allow_methods(methods);
                    }
                }

                if let Some(max_age) = corsconfig.max_age {
                    cors = cors.max_age(Duration::from_secs(max_age));
                }
            }
        }

        cors.allow_credentials(true)
    }

    fn configure_middlewares(&self, mut app: Router) -> Router {
        let serverconfig = APPCOFIG.server.clone();

        // CORS配置
        app = app.layer(self.configure_cors(&serverconfig));

        // Payload限制
        if let Some(limit) = serverconfig.middlewares.limit_payload.clone() {
            if limit.enable {
                if let Ok(size) = byte_unit::Byte::parse_str(&limit.body_limit, true) {
                    app = app.layer(axum::extract::DefaultBodyLimit::max(size.as_u64() as usize));
                    tracing::info!(
                        data = &limit.body_limit,
                        "[Middleware] Adding limit payload"
                    );
                }
            }
        }

        // Panic处理
        if let Some(catch_panic) = serverconfig.middlewares.catch_panic {
            if catch_panic.enable {
                app = app.layer(CatchPanicLayer::custom(Self::handle_panic));
            }
        }

        // 压缩
        if let Some(compression) = serverconfig.middlewares.compression.clone() {
            if compression.enable {
                let predicate =
                    DefaultPredicate::new().and(NotForContentType::new("text/event-stream"));
                app = app.layer(CompressionLayer::new().compress_when(predicate));
                tracing::info!("[Middleware] Adding compression layer");
            }
        }

        // 超时
        if let Some(timeout_request) = serverconfig.middlewares.timeout_request {
            if timeout_request.enable {
                app = app.layer(TimeoutLayer::with_status_code(
                    StatusCode::REQUEST_TIMEOUT,
                    Duration::from_millis(timeout_request.timeout),
                ));
                tracing::info!("[Middleware] Adding timeout layer");
            }
        }

        app
    }
    #[allow(clippy::needless_pass_by_value)]
    fn handle_panic(err: Box<dyn std::any::Any + Send + 'static>) -> axum::response::Response {
        let err = err.downcast_ref::<String>().map_or_else(
            || err.downcast_ref::<&str>().map_or("no error details", |s| s),
            |s| s.as_str(),
        );

        tracing::error!(err.msg = err, "server_panic");

        (StatusCode::INTERNAL_SERVER_ERROR, "message".to_string()).into_response()
    }

    async fn shutdown_signal() {
        let ctrl_c = async {
            signal::ctrl_c()
                .await
                .expect("failed to install Ctrl+C handler");
        };

        #[cfg(unix)]
        let terminate = async {
            signal::unix::signal(signal::unix::SignalKind::terminate())
                .expect("failed to install signal handler")
                .recv()
                .await;
        };

        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();

        tokio::select! {
            _ = ctrl_c => {},
            _ = terminate => {},
        }

        crate::service::sys::s_sys_server_info::stop_trends();
        info!("signal received, starting graceful shutdown");
    }
}
