use jiff::Timestamp;
use std::time::Duration;
use std::{env, fmt};
use url::Url;

pub const DEFAULT_LISTEN_ADDR: &str = "0.0.0.0:8080";
pub const DEFAULT_UPLOAD_DIR: &str = "./uploads";
pub const DEFAULT_MAX_FILE_SIZE: u64 = 256 * 1024 * 1024; // 256 MiB
const DEFAULT_FILE_EXPIRATION: Duration = Duration::from_hours(36);
pub const DEFAULT_MAX_DOWNLOAD_COUNT: i32 = 0; // 0 means unlimited

pub const MEMORY_SHARD_COUNT: usize = 64;
pub const CLEANUP_BATCH_SIZE: usize = 128;
pub const STORAGE_SUBDIR_DEPTH: usize = 2;
pub const STARTUP_CLEANUP_CONCURRENCY: usize = 32;
pub const FILE_WRITE_BUFFER_SIZE: usize = 128 * 1024;
pub const FILE_READ_BUFFER_SIZE: usize = 128 * 1024;
pub const MULTIPART_OVERHEAD_BYTES: usize = 64 * 1024;
pub const MAX_FILENAME_BYTES: usize = 255;
pub const MAX_FILE_EXTENSION_LENGTH: usize = 16;

pub const TOKEN_CHARSET: &str = "0123456789abcdefghijklmnopqrstuvwxyz";
// 25 base-36 characters provide just over 129 bits of random token space.
pub const TOKEN_LENGTH: usize = 25;

#[derive(Debug)]
pub struct ConfigError(String);

impl ConfigError {
    fn invalid(key: &str, value: &str, expected: &str) -> Self {
        Self(format!(
            "invalid {key} value {value:?}: expected {expected}"
        ))
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

pub struct ServerConfig {
    pub listen_addr: String,
    pub upload_dir: String,
    pub max_file_size: u64,
    pub file_expiration: Duration,
    pub cleanup_interval: Duration,
    pub max_download_count: i32,
    pub image_max_download_count: i32,
    pub public_base_url: Option<String>,
    pub api_key: Option<String>,
    pub redis: Option<redis::Client>,
}

impl ServerConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        let max_file_size = parse_env_u64("MAX_FILE_SIZE", DEFAULT_MAX_FILE_SIZE)?;
        let file_expiration = parse_env_duration("FILE_EXPIRATION", DEFAULT_FILE_EXPIRATION)?;
        validate_file_expiration(file_expiration)?;
        let cleanup_interval = cleanup_interval(
            file_expiration,
            parse_env_duration("CLEANUP_INTERVAL", file_expiration / 2)?,
        );
        let redis_db = parse_env_nonnegative_i64("REDIS_DB", 0)?;
        let redis = optional_env("REDIS_ADDR")?
            .filter(|addr| !addr.is_empty())
            .map(|addr| redis_client(&addr, redis_db, optional_env("REDIS_PASS")?.as_deref()))
            .transpose()?;

        Ok(Self {
            listen_addr: optional_env("LISTEN_ADDR")?
                .unwrap_or_else(|| DEFAULT_LISTEN_ADDR.to_string()),
            upload_dir: optional_env("UPLOAD_DIR")?
                .unwrap_or_else(|| DEFAULT_UPLOAD_DIR.to_string()),
            max_file_size,
            file_expiration,
            cleanup_interval,
            max_download_count: parse_env_nonnegative_i32(
                "MAX_DOWNLOAD_COUNT",
                DEFAULT_MAX_DOWNLOAD_COUNT,
            )?,
            image_max_download_count: parse_env_nonnegative_i32("IMAGE_MAX_DOWNLOAD_COUNT", 0)?,
            public_base_url: parse_public_base_url(optional_env("PUBLIC_BASE_URL")?.as_deref())?,
            api_key: optional_env("API_KEY")?.filter(|value| !value.is_empty()),
            redis,
        })
    }
}

pub(crate) fn redis_client(
    addr: &str,
    db: i64,
    password: Option<&str>,
) -> Result<redis::Client, ConfigError> {
    use redis::IntoConnectionInfo;

    let invalid = |_| ConfigError("invalid REDIS_ADDR".into());
    let mut info = format!("redis://{addr}/{db}")
        .into_connection_info()
        .map_err(invalid)?;
    if let Some(password) = password.filter(|s| !s.is_empty()) {
        let settings = info.redis_settings().clone().set_password(password);
        info = info.set_redis_settings(settings);
    }
    redis::Client::open(info).map_err(invalid)
}

fn parse_public_base_url(value: Option<&str>) -> Result<Option<String>, ConfigError> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };

    let url = parse_http_url("PUBLIC_BASE_URL", value)?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err(ConfigError::invalid(
            "PUBLIC_BASE_URL",
            value,
            "an http(s) base URL without a query or fragment",
        ));
    }

    Ok(Some(url.as_str().trim_end_matches('/').to_string()))
}

fn parse_http_url(key: &str, value: &str) -> Result<Url, ConfigError> {
    let url =
        Url::parse(value).map_err(|_| ConfigError::invalid(key, value, "a valid http(s) URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ConfigError::invalid(
            key,
            value,
            "an http(s) URL with a host and without embedded credentials",
        ));
    }
    Ok(url)
}

fn validate_file_expiration(file_expiration: Duration) -> Result<(), ConfigError> {
    Timestamp::now()
        .checked_add(file_expiration)
        .map(|_| ())
        .map_err(|_| {
            ConfigError(
                "FILE_EXPIRATION exceeds the supported calendar range from the current time"
                    .to_string(),
            )
        })
}

fn optional_env(key: &str) -> Result<Option<String>, ConfigError> {
    match env::var(key) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => {
            Err(ConfigError(format!("{key} contains non-Unicode data")))
        }
    }
}

fn parse_duration_value(value: &str) -> Option<Duration> {
    let (number, scale) = [('d', 86_400), ('h', 3_600), ('m', 60), ('s', 1)]
        .into_iter()
        .find_map(|(unit, scale)| value.strip_suffix(unit).map(|n| (n, scale)))
        .unwrap_or((value, 1));
    let seconds = number.parse::<u64>().ok()?.checked_mul(scale)?;
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

fn parse_env_duration(key: &str, default: Duration) -> Result<Duration, ConfigError> {
    let Some(value) = optional_env(key)? else {
        return Ok(default);
    };
    parse_duration_value(&value).ok_or_else(|| {
        ConfigError::invalid(key, &value, "a positive duration such as 30m, 2h, or 1d")
    })
}

fn cleanup_interval(expiration: Duration, desired: Duration) -> Duration {
    let min = if expiration < Duration::from_mins(1) {
        Duration::from_secs(1)
    } else {
        Duration::from_mins(1)
    };
    desired.clamp(min, expiration.min(Duration::from_hours(24)))
}

fn parse_env_nonnegative_i32(key: &str, default: i32) -> Result<i32, ConfigError> {
    let Some(value) = optional_env(key)? else {
        return Ok(default);
    };

    value
        .parse::<i32>()
        .ok()
        .filter(|parsed| *parsed >= 0)
        .ok_or_else(|| ConfigError::invalid(key, &value, "a non-negative 32-bit integer"))
}

fn parse_env_nonnegative_i64(key: &str, default: i64) -> Result<i64, ConfigError> {
    let Some(value) = optional_env(key)? else {
        return Ok(default);
    };

    value
        .parse::<i64>()
        .ok()
        .filter(|parsed| *parsed >= 0)
        .ok_or_else(|| ConfigError::invalid(key, &value, "a non-negative 64-bit integer"))
}

fn parse_env_u64(key: &str, default: u64) -> Result<u64, ConfigError> {
    let Some(value) = optional_env(key)? else {
        return Ok(default);
    };

    value
        .parse::<u64>()
        .ok()
        .filter(|parsed| *parsed > 0)
        .ok_or_else(|| ConfigError::invalid(key, &value, "a positive integer"))
}

pub fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds.is_multiple_of(86_400) {
        format!("{}d", seconds / 86_400)
    } else if seconds.is_multiple_of(3_600) {
        format!("{}h", seconds / 3_600)
    } else if seconds.is_multiple_of(60) {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redis_password_is_literal_and_empty_preserves_address_credentials() {
        let addr = "user:embedded@localhost:6379";
        for pass in [None, Some(""), Some(" @:/?#%2F ")] {
            let client = redis_client(addr, 3, pass).unwrap();
            let settings = client.get_connection_info().redis_settings();
            assert_eq!(settings.db(), 3);
            assert_eq!(settings.username(), Some("user"));
            assert_eq!(
                settings.password(),
                pass.filter(|s| !s.is_empty()).or(Some("embedded"))
            );
        }
    }

    #[test]
    fn duration_parser_supports_units_without_panicking_on_extremes() {
        assert_eq!(parse_duration_value("90m"), Some(Duration::from_mins(90)));
        assert_eq!(parse_duration_value("2h"), Some(Duration::from_hours(2)));
        assert_eq!(parse_duration_value("3d"), Some(Duration::from_hours(72)));
        assert_eq!(parse_duration_value("45"), Some(Duration::from_secs(45)));
        assert_eq!(parse_duration_value("9223372036854775807d"), None);
        for value in [
            "",
            "invalid",
            "0",
            "0s",
            "-2h",
            "1天",
            "18446744073709551616",
        ] {
            assert_eq!(parse_duration_value(value), None);
        }
        for value in ["100000000d", "18446744073709551615"] {
            assert!(validate_file_expiration(parse_duration_value(value).unwrap()).is_err());
        }
    }

    #[test]
    fn duration_formatter_does_not_lose_precision() {
        assert_eq!(format_duration(Duration::from_hours(36)), "36h");
        assert_eq!(format_duration(Duration::from_mins(90)), "90m");
        assert_eq!(format_duration(Duration::from_secs(45)), "45s");
    }

    #[test]
    fn cleanup_interval_is_clamped_to_safe_bounds() {
        let second = Duration::from_secs(1);
        let hour = Duration::from_hours(1);
        assert_eq!(cleanup_interval(second, second / 2), second);
        assert_eq!(cleanup_interval(second * 30, hour), second * 30);
        assert_eq!(cleanup_interval(hour, second), Duration::from_mins(1));
        assert_eq!(cleanup_interval(hour, 2 * hour), hour);
        assert_eq!(cleanup_interval(36 * hour, 30 * hour), 24 * hour);
    }

    #[test]
    fn public_base_url_is_validated_and_normalized() {
        assert_eq!(parse_public_base_url(None).unwrap(), None);
        assert_eq!(parse_public_base_url(Some("  ")).unwrap(), None);
        assert_eq!(
            parse_public_base_url(Some(" https://files.example.test/base/ ")).unwrap(),
            Some("https://files.example.test/base".to_string())
        );
        assert!(parse_public_base_url(Some("javascript:alert(1)")).is_err());
        assert!(parse_public_base_url(Some("https://user@example.test")).is_err());
        assert!(parse_public_base_url(Some("https://user:secret@example.test")).is_err());
        assert!(parse_public_base_url(Some("https://example.test/?key=value")).is_err());
        assert!(parse_public_base_url(Some("https://example.test/#fragment")).is_err());
        assert!(parse_public_base_url(Some("https://")).is_err());
    }
}
