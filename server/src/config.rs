//! Configuration comes from the environment only, is validated at startup and
//! fails fast with an actionable message. Secrets are never defaulted.

use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use crate::audit::Level;

pub const ENV_LISTEN: &str = "LICENSE_LISTEN";
pub const ENV_DATA_DIR: &str = "LICENSE_DATA_DIR";
pub const ENV_ADMIN_TOKEN: &str = "LICENSE_ADMIN_TOKEN";
pub const ENV_EMAIL_PEPPER: &str = "LICENSE_EMAIL_PEPPER";
pub const ENV_KEY_DIR: &str = "LICENSE_KEY_DIR";
pub const ENV_LOG_LEVEL: &str = "LICENSE_LOG_LEVEL";
pub const ENV_TRUST_PROXY: &str = "LICENSE_TRUST_PROXY";
pub const ENV_ADMIN_ALLOWLIST: &str = "LICENSE_ADMIN_IP_ALLOWLIST";
pub const ENV_RATE_IP_PER_MIN: &str = "LICENSE_RATE_IP_PER_MIN";
pub const ENV_RATE_EMAIL_PER_HOUR: &str = "LICENSE_RATE_EMAIL_PER_HOUR";
pub const ENV_TLS_CERT: &str = "LICENSE_TLS_CERT";
pub const ENV_TLS_KEY: &str = "LICENSE_TLS_KEY";

pub const DEFAULT_LISTEN: &str = "127.0.0.1:8080";
pub const DEFAULT_DATA_DIR: &str = "data";
pub const DEFAULT_KEY_DIR: &str = "keys";
pub const DEFAULT_BODY_LIMIT: usize = 1024 * 1024;
pub const MIN_SECRET_LEN: usize = 16;

#[derive(Clone)]
pub struct Config {
    pub listen: String,
    pub data_dir: PathBuf,
    pub key_dir: PathBuf,
    pub admin_token: String,
    pub email_pepper: String,
    pub log_level: Level,
    /// Trust the first `X-Forwarded-For` hop for client identity and rate
    /// limiting. Only enable when a reverse proxy you control is the only way
    /// in; otherwise a client can forge its own IP.
    pub trust_proxy: bool,
    /// If non-empty, admin routes are refused (403) for other peer addresses.
    pub admin_ip_allowlist: Vec<IpAddr>,
    pub rate_ip_per_min: u32,
    pub rate_email_per_hour: u32,
    pub body_limit: usize,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    /// Optional PEM certificate chain path for native rustls HTTPS termination.
    pub tls_cert_path: Option<PathBuf>,
    /// Optional PEM private key path for native rustls HTTPS termination.
    pub tls_key_path: Option<PathBuf>,
}

impl fmt::Debug for Config {
    /// Never print the admin token or the email pepper.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("listen", &self.listen)
            .field("data_dir", &self.data_dir)
            .field("key_dir", &self.key_dir)
            .field("admin_token", &"<redacted>")
            .field("email_pepper", &"<redacted>")
            .field("log_level", &self.log_level)
            .field("trust_proxy", &self.trust_proxy)
            .field(
                "admin_ip_allowlist",
                &self
                    .admin_ip_allowlist
                    .iter()
                    .map(|ip| ip.to_string())
                    .collect::<Vec<_>>(),
            )
            .field("rate_ip_per_min", &self.rate_ip_per_min)
            .field("rate_email_per_hour", &self.rate_email_per_hour)
            .field("body_limit", &self.body_limit)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    Missing(&'static str),
    Invalid(&'static str, String),
    TooShort(&'static str, usize),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Missing(name) => write!(
                f,
                "{} is required but is not set (see server/README.md for the full list)",
                name
            ),
            ConfigError::Invalid(name, why) => write!(f, "{} is invalid: {}", name, why),
            ConfigError::TooShort(name, min) => write!(
                f,
                "{} must be at least {} characters; generate one with \
                 `openssl rand -base64 32` or equivalent",
                name, min
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    pub fn from_env() -> Result<Config, ConfigError> {
        Config::from_lookup(|name| std::env::var(name).ok())
    }

    /// Testable variant: any `Fn(&str) -> Option<String>` works as an env source.
    pub fn from_lookup<F>(lookup: F) -> Result<Config, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let get = |name: &str| {
            lookup(name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };

        let admin_token = get(ENV_ADMIN_TOKEN).ok_or(ConfigError::Missing(ENV_ADMIN_TOKEN))?;
        if admin_token.len() < MIN_SECRET_LEN {
            return Err(ConfigError::TooShort(ENV_ADMIN_TOKEN, MIN_SECRET_LEN));
        }
        let email_pepper = get(ENV_EMAIL_PEPPER).ok_or(ConfigError::Missing(ENV_EMAIL_PEPPER))?;
        if email_pepper.len() < MIN_SECRET_LEN {
            return Err(ConfigError::TooShort(ENV_EMAIL_PEPPER, MIN_SECRET_LEN));
        }

        let listen = get(ENV_LISTEN).unwrap_or_else(|| DEFAULT_LISTEN.to_string());
        if !listen.contains(':') {
            return Err(ConfigError::Invalid(
                ENV_LISTEN,
                format!("'{}' is not a host:port pair (e.g. 127.0.0.1:8080)", listen),
            ));
        }

        let data_dir = PathBuf::from(get(ENV_DATA_DIR).unwrap_or_else(|| DEFAULT_DATA_DIR.into()));
        let key_dir = PathBuf::from(get(ENV_KEY_DIR).unwrap_or_else(|| DEFAULT_KEY_DIR.into()));

        let log_level = match get(ENV_LOG_LEVEL) {
            None => Level::Info,
            Some(text) => Level::parse(&text).ok_or_else(|| {
                ConfigError::Invalid(
                    ENV_LOG_LEVEL,
                    format!("'{}' is not error|warn|info|debug", text),
                )
            })?,
        };

        let trust_proxy = match get(ENV_TRUST_PROXY) {
            None => false,
            Some(value) => parse_bool(&value).ok_or_else(|| {
                ConfigError::Invalid(ENV_TRUST_PROXY, "expected 1/0/true/false".into())
            })?,
        };

        let mut admin_ip_allowlist = Vec::new();
        if let Some(list) = get(ENV_ADMIN_ALLOWLIST) {
            for item in list.split(',') {
                let item = item.trim();
                if item.is_empty() {
                    continue;
                }
                let ip: IpAddr = item.parse().map_err(|_| {
                    ConfigError::Invalid(
                        ENV_ADMIN_ALLOWLIST,
                        format!("'{}' is not an IP address", item),
                    )
                })?;
                admin_ip_allowlist.push(ip);
            }
        }

        let rate_ip_per_min = match get(ENV_RATE_IP_PER_MIN) {
            None => 10,
            Some(value) => parse_u32(ENV_RATE_IP_PER_MIN, &value)?,
        };
        let rate_email_per_hour = match get(ENV_RATE_EMAIL_PER_HOUR) {
            None => 5,
            Some(value) => parse_u32(ENV_RATE_EMAIL_PER_HOUR, &value)?,
        };
        if rate_ip_per_min == 0 || rate_email_per_hour == 0 {
            return Err(ConfigError::Invalid(
                ENV_RATE_IP_PER_MIN,
                "rate limits must be greater than zero".into(),
            ));
        }

        let tls_cert_path = get(ENV_TLS_CERT).map(PathBuf::from);
        let tls_key_path = get(ENV_TLS_KEY).map(PathBuf::from);
        if tls_cert_path.is_some() != tls_key_path.is_some() {
            return Err(ConfigError::Invalid(
                ENV_TLS_CERT,
                "both LICENSE_TLS_CERT and LICENSE_TLS_KEY must be set together".into(),
            ));
        }

        Ok(Config {
            listen,
            data_dir,
            key_dir,
            admin_token,
            email_pepper,
            log_level,
            trust_proxy,
            admin_ip_allowlist,
            rate_ip_per_min,
            rate_email_per_hour,
            body_limit: DEFAULT_BODY_LIMIT,
            read_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(30),
            tls_cert_path,
            tls_key_path,
        })
    }

    /// Deterministic configuration used by tests; secrets are test-only values.
    pub fn for_tests(data_dir: PathBuf, key_dir: PathBuf) -> Config {
        Config {
            listen: "127.0.0.1:0".to_string(),
            data_dir,
            key_dir,
            admin_token: "test-admin-token-0123456789abcdef".to_string(),
            email_pepper: "test-email-pepper-0123456789abcdef".to_string(),
            log_level: Level::Warn,
            trust_proxy: false,
            admin_ip_allowlist: Vec::new(),
            rate_ip_per_min: 1000,
            rate_email_per_hour: 1000,
            body_limit: DEFAULT_BODY_LIMIT,
            read_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(5),
            tls_cert_path: None,
            tls_key_path: None,
        }
    }

    pub fn rate_limits(&self) -> crate::ratelimit::Limits {
        crate::ratelimit::Limits {
            ip_per_min: self.rate_ip_per_min,
            email_per_hour: self.rate_email_per_hour,
        }
    }
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_u32(name: &'static str, value: &str) -> Result<u32, ConfigError> {
    value.trim().parse::<u32>().map_err(|_| {
        ConfigError::Invalid(name, format!("'{}' is not a non-negative integer", value))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const PEPPER: &str = "fedcba9876543210fedcba9876543210";

    #[test]
    fn minimal_valid_config_applies_defaults() {
        let cfg = Config::from_lookup(env(&[(ENV_ADMIN_TOKEN, TOKEN), (ENV_EMAIL_PEPPER, PEPPER)]))
            .unwrap();
        assert_eq!(cfg.listen, DEFAULT_LISTEN);
        assert_eq!(cfg.data_dir, PathBuf::from(DEFAULT_DATA_DIR));
        assert_eq!(cfg.key_dir, PathBuf::from(DEFAULT_KEY_DIR));
        assert_eq!(cfg.log_level, Level::Info);
        assert!(!cfg.trust_proxy);
        assert_eq!(cfg.rate_ip_per_min, 10);
        assert_eq!(cfg.rate_email_per_hour, 5);
        assert_eq!(cfg.body_limit, 1024 * 1024);
    }

    #[test]
    fn missing_secret_is_a_clear_error() {
        let err = Config::from_lookup(env(&[(ENV_ADMIN_TOKEN, TOKEN)])).unwrap_err();
        assert_eq!(err, ConfigError::Missing(ENV_EMAIL_PEPPER));
        assert!(err.to_string().contains("LICENSE_EMAIL_PEPPER"));
        let err = Config::from_lookup(env(&[(ENV_EMAIL_PEPPER, PEPPER)])).unwrap_err();
        assert_eq!(err, ConfigError::Missing(ENV_ADMIN_TOKEN));
    }

    #[test]
    fn short_secret_is_rejected() {
        let err = Config::from_lookup(env(&[
            (ENV_ADMIN_TOKEN, "short"),
            (ENV_EMAIL_PEPPER, PEPPER),
        ]))
        .unwrap_err();
        assert_eq!(err, ConfigError::TooShort(ENV_ADMIN_TOKEN, MIN_SECRET_LEN));
    }

    #[test]
    fn invalid_values_are_rejected_with_the_variable_name() {
        let cases = [
            (ENV_LISTEN, "not-a-host-port"),
            (ENV_LOG_LEVEL, "verbose"),
            (ENV_TRUST_PROXY, "maybe"),
            (ENV_RATE_IP_PER_MIN, "-1"),
            (ENV_RATE_EMAIL_PER_HOUR, "zero"),
            (ENV_ADMIN_ALLOWLIST, "10.0.0.1,nope"),
        ];
        for (name, value) in cases {
            let err = Config::from_lookup(env(&[
                (ENV_ADMIN_TOKEN, TOKEN),
                (ENV_EMAIL_PEPPER, PEPPER),
                (name, value),
            ]))
            .unwrap_err();
            let text = err.to_string();
            assert!(text.contains(name), "{} missing from {}", name, text);
        }
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let cfg = Config::for_tests(PathBuf::from("data"), PathBuf::from("keys"));
        let text = format!("{:?}", cfg);
        assert!(!text.contains(&cfg.admin_token));
        assert!(!text.contains(&cfg.email_pepper));
        assert!(text.contains("<redacted>"));
    }

    #[test]
    fn allowlist_parses_ips() {
        let cfg = Config::from_lookup(env(&[
            (ENV_ADMIN_TOKEN, TOKEN),
            (ENV_EMAIL_PEPPER, PEPPER),
            (ENV_ADMIN_ALLOWLIST, "127.0.0.1, 10.1.2.3"),
        ]))
        .unwrap();
        assert_eq!(cfg.admin_ip_allowlist.len(), 2);
        assert!(cfg
            .admin_ip_allowlist
            .contains(&"127.0.0.1".parse().unwrap()));
    }
}
