//! Settings from environment variables.

use std::path::PathBuf;
use std::str::FromStr;

use tracing::level_filters::LevelFilter;

#[derive(Clone, Debug)]
pub struct Settings {
    pub data_dir: PathBuf,
    pub host: String,
    pub port: u16,
    /// External URL, for reverse proxy setups.
    pub base_url: Option<String>,
    /// Host for the SIP headers, for NAT and proxy setups.
    pub sip_host: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    /// 0 keeps events forever.
    pub event_retention_days: u32,
    pub log_level: LevelFilter,
    /// Proxies that may set `X-Forwarded-*`: addresses, networks or `*`.
    pub forwarded_allow_ips: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            data_dir: "/data".into(),
            host: "0.0.0.0".into(),
            port: 8080,
            base_url: None,
            sip_host: None,
            username: None,
            password: None,
            event_retention_days: 90,
            log_level: LevelFilter::INFO,
            forwarded_allow_ips: "127.0.0.1".into(),
        }
    }
}

impl Settings {
    /// Read the settings. An empty variable counts as not set.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let get = |name: &str| get(name).filter(|value| !value.is_empty());
        let default = Self::default();
        Ok(Self {
            data_dir: get("SIPRING_DATA_DIR").map_or(default.data_dir, Into::into),
            host: get("SIPRING_HOST").unwrap_or(default.host),
            port: number("SIPRING_PORT", get("SIPRING_PORT"), default.port)?,
            base_url: get("SIPRING_BASE_URL"),
            sip_host: get("SIPRING_SIP_HOST"),
            username: get("SIPRING_USERNAME"),
            password: get("SIPRING_PASSWORD"),
            event_retention_days: number(
                "SIPRING_EVENT_RETENTION_DAYS",
                get("SIPRING_EVENT_RETENTION_DAYS"),
                default.event_retention_days,
            )?,
            log_level: match get("SIPRING_LOG_LEVEL") {
                Some(level) => log_level(&level)?,
                None => default.log_level,
            },
            forwarded_allow_ips: get("FORWARDED_ALLOW_IPS").unwrap_or(default.forwarded_allow_ips),
        })
    }
}

fn number<T: FromStr>(name: &str, value: Option<String>, default: T) -> Result<T, String> {
    value.map_or(Ok(default), |value| {
        value
            .trim()
            .parse()
            .map_err(|_| format!("{name} is not a valid number: {value}"))
    })
}

fn log_level(level: &str) -> Result<LevelFilter, String> {
    Ok(match level.to_uppercase().as_str() {
        "DEBUG" => LevelFilter::DEBUG,
        "INFO" => LevelFilter::INFO,
        "WARN" | "WARNING" => LevelFilter::WARN,
        "ERROR" | "CRITICAL" | "FATAL" => LevelFilter::ERROR,
        _ => return Err(format!("SIPRING_LOG_LEVEL is not a log level: {level}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_environment() {
        let settings = Settings::from_env(|name| {
            let value = match name {
                "SIPRING_PORT" => "9000",
                "SIPRING_PASSWORD" => "",
                "SIPRING_LOG_LEVEL" => "warning",
                "SIPRING_EVENT_RETENTION_DAYS" => "0",
                _ => return None,
            };
            Some(value.into())
        })
        .unwrap();
        assert_eq!(settings.port, 9000);
        assert_eq!(settings.password, None);
        assert_eq!(settings.log_level, LevelFilter::WARN);
        assert_eq!(settings.event_retention_days, 0);
        assert_eq!(settings.data_dir, PathBuf::from("/data"));
        assert!(Settings::from_env(|n| (n == "SIPRING_PORT").then(|| "x".into())).is_err());
    }
}
