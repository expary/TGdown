//! A bounded, one-use store for five-minute login challenges. Expiration is lazy so
//! an idle server needs neither a timer nor a background queue consumer.
use crate::common::error::Result;
use crate::config::APPCOFIG;
use crate::model::sys::args::acaptch::CaptchaCacheInfo;
use bb8_redis::{bb8::Pool, redis::AsyncCommands, RedisConnectionManager};
use once_cell::sync::OnceCell;
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};

const CAPACITY: usize = 256;
const TTL: Duration = Duration::from_secs(300);

type Challenges = VecDeque<(i64, Instant, CaptchaCacheInfo)>;

enum Store {
    Memory(Mutex<Challenges>),
    Redis {
        pool: Pool<RedisConnectionManager>,
        prefix: String,
    },
}

pub struct CacheManager(Store);
static STORE: OnceCell<CacheManager> = OnceCell::new();

impl CacheManager {
    pub async fn init() -> Result<()> {
        let config = &APPCOFIG.cache;
        let store = match config.cache_type.as_str() {
            "memory" => Store::Memory(Mutex::default()),
            "redis" => {
                let url = config.url.as_deref().ok_or("Redis URL cannot be empty")?;
                let manager = RedisConnectionManager::new(url)?;
                let pool = Pool::builder()
                    .max_size(config.pool_size.unwrap_or(2).max(1))
                    .build(manager)
                    .await?;
                let prefix = match config.namespace.as_deref().unwrap_or("qiluo") {
                    "" => "capcha:".to_owned(),
                    ns => format!("{ns}:capcha:"),
                };
                Store::Redis { pool, prefix }
            }
            _ => return Err("Unsupported cache type".into()),
        };
        STORE
            .set(Self(store))
            .map_err(|_| "Captcha cache already initialized".into())
    }

    pub fn instance() -> &'static Self {
        STORE
            .get()
            .expect("captcha cache must be initialized at startup")
    }

    pub async fn insert(&self, id: i64, challenge: CaptchaCacheInfo) -> Result<()> {
        match &self.0 {
            Store::Memory(cache) => {
                let mut rows = cache.lock()?;
                let now = Instant::now();
                while rows.front().is_some_and(|row| row.1 <= now) || rows.len() >= CAPACITY {
                    rows.pop_front();
                }
                rows.push_back((id, now + TTL, challenge));
            }
            Store::Redis { pool, prefix } => {
                let value = serde_json::to_string(&challenge)?;
                pool.get()
                    .await?
                    .set_ex::<_, _, ()>(format!("{prefix}{id}"), value, TTL.as_secs())
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn take(&self, id: i64) -> Result<CaptchaCacheInfo> {
        match &self.0 {
            Store::Memory(cache) => {
                let mut rows = cache.lock()?;
                let index = rows
                    .iter()
                    .position(|row| row.0 == id)
                    .ok_or("Missing captcha")?;
                rows.remove(index)
                    .filter(|row| row.1 > Instant::now())
                    .map(|row| row.2)
                    .ok_or_else(|| "Expired captcha".into())
            }
            Store::Redis { pool, prefix } => {
                let value: Option<String> =
                    pool.get().await?.get_del(format!("{prefix}{id}")).await?;
                Ok(serde_json::from_str(&value.ok_or("Missing captcha")?)?)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn captcha_is_single_use_bounded_and_expires_without_a_worker() {
        let cache = CacheManager(Store::Memory(Mutex::default()));
        let challenge = CaptchaCacheInfo {
            client_id: "browser".into(),
            cache_text: "abc".into(),
        };
        for id in 0..=CAPACITY {
            cache.insert(id as i64, challenge.clone()).await.unwrap();
        }
        assert!(cache.take(0).await.is_err());
        assert_eq!(cache.take(1).await.unwrap().client_id, "browser");
        assert!(cache.take(1).await.is_err());
        let Store::Memory(rows) = &cache.0 else {
            unreachable!()
        };
        rows.lock().unwrap().front_mut().unwrap().1 = Instant::now();
        assert!(cache.take(2).await.is_err());
        assert!(cache.take(3).await.is_ok());
    }
}
