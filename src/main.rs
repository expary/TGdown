use qiluo::app::App;
use qiluo::banner::BANNER;
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("{BANNER}");
    // Initialize libsql's SQLite threading mode before SeaORM/SQLx opens the
    // application's SQLite database. libsql configures this once at process
    // startup; doing it later can panic and poison its initializer, which
    // makes every Telegram login-session open fail with HTTP 500.
    grammers_session::storages::SqliteSession::open(":memory:")
        .await
        .map_err(|error| format!("Failed to initialize Telegram session storage: {error}"))?;
    App::run().await
}
