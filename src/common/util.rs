use argon2::{Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version};

use super::error::{Error, Result};

/// URL user-info 组件编码，避免代理凭据中的保留字符被解释为 URL 分隔符。
pub fn percent_encode_url_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Validate and normalize a proxy host before embedding it in a URL.
pub fn normalize_proxy_host(host: &str) -> Result<String> {
    let host = host
        .trim()
        .trim_start_matches("socks5://")
        .trim_start_matches("socks://");
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return Err(Error::Message(
            "代理地址无效，请检查主机名或 IP 地址".into(),
        ));
    }

    if host.starts_with('[') {
        let Some(ipv6) = host
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
        else {
            return Err(Error::Message(
                "IPv6 代理地址格式无效，请使用 [::1] 格式".into(),
            ));
        };
        let address = ipv6
            .parse::<std::net::Ipv6Addr>()
            .map_err(|_| Error::Message("IPv6 代理地址格式无效，请使用 [::1] 格式".into()))?;
        return Ok(format!("[{address}]"));
    }

    if host.parse::<std::net::Ipv6Addr>().is_ok() || host.contains(':') {
        return Err(Error::Message("代理地址是 IPv6 时请使用 [::1] 格式".into()));
    }

    if host
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return host
            .parse::<std::net::Ipv4Addr>()
            .map(|address| address.to_string())
            .map_err(|_| Error::Message("IPv4 代理地址无效，请检查地址中的数字和点号".into()));
    }

    if host.len() > 253
        || host.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return Err(Error::Message("代理主机名格式无效，请检查地址拼写".into()));
    }

    Ok(host.to_string())
}

// Argon2 uses a large working buffer. Keep one active job per admin server and
// release its permit in the blocking task even if the client disconnects.
pub(crate) async fn password_job<T: Send + 'static>(
    job: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let permit = SLOT
        .acquire()
        .await
        .map_err(|_| "Password service unavailable")?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        job()
    })
    .await
    .map_err(|_| Error::internal_error("Password service unavailable"))?
}

pub fn hash_password(pass: &str) -> Result<String> {
    let arg2 = Argon2::new(
        argon2::Algorithm::Argon2id,
        argon2::Version::V0x13,
        Params::default(),
    );
    // Argon2 0.6 generates the random salt through its default getrandom feature.
    Ok(arg2
        .hash_password(pass.as_bytes())
        .map_err(|err| Error::Message(err.to_string()))?
        .to_string())
}

pub fn verify_password(pass: &str, hashed_password: &str) -> bool {
    let arg2 = Argon2::new(
        argon2::Algorithm::Argon2id,
        Version::V0x13,
        Params::default(),
    );
    let Ok(hash) = PasswordHash::new(hashed_password) else {
        return false;
    };

    arg2.verify_password(pass.as_bytes(), &hash).is_ok()
}

#[cfg(test)]
mod tests {
    use super::{hash_password, verify_password};

    #[test]
    fn password_hashes_round_trip_with_independent_salts() {
        let input = "tgdown-local-format-fixture";
        let first = hash_password(input).unwrap();
        let second = hash_password(input).unwrap();
        assert!(first.starts_with("$argon2id$v=19$"));
        assert_ne!(first, second);
        assert!(verify_password(input, &first));
        assert!(verify_password(input, &second));
        assert!(!verify_password("different fixture", &first));
    }
}
