use std::{net::SocketAddr, path::PathBuf, str::FromStr, time::Duration};

use secrecy::SecretString;
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

type Lookup<'a> = dyn Fn(&str) -> Option<String> + 'a;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeRole {
    Primary,
    Replica,
}

impl NodeRole {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Replica => "replica",
        }
    }
}

impl FromStr for NodeRole {
    type Err = AppError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "primary" => Ok(Self::Primary),
            "replica" => Ok(Self::Replica),
            _ => Err(AppError::Config(
                "NODE_ROLE must be primary or replica".to_owned(),
            )),
        }
    }
}

#[derive(Debug)]
pub struct Config {
    pub bind_addr: SocketAddr,
    pub database_url: SecretString,
    pub data_dir: PathBuf,
    pub web_dist: PathBuf,
    pub admin_username: String,
    pub admin_password: SecretString,
    pub replication_token: SecretString,
    pub promotion_token: SecretString,
    pub initial_role: NodeRole,
    pub primary_url: Option<reqwest::Url>,
    pub max_upload_bytes: u64,
    pub session_ttl_hours: i64,
    pub replication_batch_size: i64,
    pub replication_poll_interval: Duration,
}

impl Config {
    /// Loads and validates process environment configuration.
    ///
    /// # Errors
    /// Returns an error when required secrets or URLs are missing or invalid.
    pub fn from_env() -> AppResult<Self> {
        Self::from_lookup(&|name| std::env::var(name).ok())
    }

    fn from_lookup(get: &Lookup<'_>) -> AppResult<Self> {
        let initial_role = optional("NODE_ROLE", "primary", get).parse()?;
        let primary_url = get("PRIMARY_URL")
            .map(|value| parse_url(&value))
            .transpose()?;
        if initial_role == NodeRole::Replica && primary_url.is_none() {
            return Err(AppError::Config(
                "PRIMARY_URL is required for a new replica".to_owned(),
            ));
        }

        let max_upload_bytes = parse_number("MAX_UPLOAD_BYTES", 1_073_741_824_u64, get)?;
        let session_ttl_hours = parse_number("SESSION_TTL_HOURS", 24_i64, get)?;
        let replication_batch_size = parse_number("REPLICATION_BATCH_SIZE", 50_i64, get)?;
        let poll_ms = parse_number("REPLICATION_POLL_MS", 1_000_u64, get)?;
        if max_upload_bytes == 0 || session_ttl_hours <= 0 || replication_batch_size <= 0 {
            return Err(AppError::Config(
                "size, session and batch limits must be positive".to_owned(),
            ));
        }
        if replication_batch_size > 500 {
            return Err(AppError::Config(
                "REPLICATION_BATCH_SIZE cannot exceed 500".to_owned(),
            ));
        }

        let config = Self {
            bind_addr: optional("BIND_ADDR", "0.0.0.0:8080", get)
                .parse()
                .map_err(|_| AppError::Config("invalid BIND_ADDR".to_owned()))?,
            database_url: required_secret("DATABASE_URL", get)?,
            data_dir: PathBuf::from(optional("DATA_DIR", "./data/blobs", get)),
            web_dist: PathBuf::from(optional("WEB_DIST", "./web/dist", get)),
            admin_username: required("ADMIN_USERNAME", get)?,
            admin_password: required_secret("ADMIN_PASSWORD", get)?,
            replication_token: required_secret("REPLICATION_TOKEN", get)?,
            promotion_token: required_secret("PROMOTION_TOKEN", get)?,
            initial_role,
            primary_url,
            max_upload_bytes,
            session_ttl_hours,
            replication_batch_size,
            replication_poll_interval: Duration::from_millis(poll_ms),
        };
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> AppResult<()> {
        if self.admin_username.len() > 128 || self.admin_username.trim().is_empty() {
            return Err(AppError::Config("invalid ADMIN_USERNAME".to_owned()));
        }
        validate_secret(&self.admin_password, 12, "ADMIN_PASSWORD")?;
        validate_secret(&self.replication_token, 32, "REPLICATION_TOKEN")?;
        validate_secret(&self.promotion_token, 32, "PROMOTION_TOKEN")?;
        if self.replication_poll_interval.is_zero() {
            return Err(AppError::Config(
                "REPLICATION_POLL_MS must be positive".to_owned(),
            ));
        }
        Ok(())
    }
}

fn required(name: &str, get: &Lookup<'_>) -> AppResult<String> {
    get(name).ok_or_else(|| AppError::Config(format!("{name} is required")))
}

fn optional(name: &str, default: &str, get: &Lookup<'_>) -> String {
    get(name).unwrap_or_else(|| default.to_owned())
}

fn required_secret(name: &str, get: &Lookup<'_>) -> AppResult<SecretString> {
    required(name, get).map(SecretString::from)
}

fn validate_secret(secret: &SecretString, minimum: usize, name: &str) -> AppResult<()> {
    use secrecy::ExposeSecret;

    if secret.expose_secret().len() < minimum {
        return Err(AppError::Config(format!(
            "{name} must contain at least {minimum} bytes"
        )));
    }
    Ok(())
}

fn parse_url(value: &str) -> AppResult<reqwest::Url> {
    let url = reqwest::Url::parse(value)
        .map_err(|_| AppError::Config("invalid PRIMARY_URL".to_owned()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(AppError::Config(
            "PRIMARY_URL must use http or https".to_owned(),
        ));
    }
    Ok(url)
}

fn parse_number<T>(name: &str, default: T, get: &Lookup<'_>) -> AppResult<T>
where
    T: FromStr + Copy,
{
    get(name).map_or_else(
        || Ok(default),
        |value| {
            value
                .parse()
                .map_err(|_| AppError::Config(format!("invalid {name}")))
        },
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn valid_values() -> HashMap<&'static str, String> {
        HashMap::from([
            ("DATABASE_URL", "postgres://localhost/mycloud".to_owned()),
            ("ADMIN_USERNAME", "admin".to_owned()),
            ("ADMIN_PASSWORD", "valid-admin-password".to_owned()),
            ("REPLICATION_TOKEN", "a".repeat(32)),
            ("PROMOTION_TOKEN", "b".repeat(32)),
        ])
    }

    fn parse(values: &HashMap<&'static str, String>) -> AppResult<Config> {
        Config::from_lookup(&|name| values.get(name).cloned())
    }

    #[test]
    fn role_round_trip() {
        assert!(matches!(
            "primary".parse::<NodeRole>(),
            Ok(NodeRole::Primary)
        ));
        assert!(matches!(
            "replica".parse::<NodeRole>(),
            Ok(NodeRole::Replica)
        ));
        assert!("secondary".parse::<NodeRole>().is_err());
        assert_eq!(NodeRole::Primary.as_str(), "primary");
        assert_eq!(NodeRole::Replica.as_str(), "replica");
    }

    #[test]
    fn rejects_non_http_primary_urls() {
        assert!(parse_url("file:///tmp/data").is_err());
        assert!(parse_url("not a url").is_err());
        assert!(parse_url("https://primary.example").is_ok());
    }

    #[test]
    fn loads_primary_defaults_and_replica_overrides() -> Result<(), Box<dyn std::error::Error>> {
        let primary = parse(&valid_values())?;
        assert_eq!(primary.initial_role, NodeRole::Primary);
        assert_eq!(primary.max_upload_bytes, 1_073_741_824);
        assert_eq!(primary.replication_batch_size, 50);

        let mut values = valid_values();
        values.insert("NODE_ROLE", "replica".to_owned());
        values.insert("PRIMARY_URL", "https://primary.example".to_owned());
        values.insert("MAX_UPLOAD_BYTES", "1024".to_owned());
        values.insert("SESSION_TTL_HOURS", "2".to_owned());
        values.insert("REPLICATION_BATCH_SIZE", "100".to_owned());
        values.insert("REPLICATION_POLL_MS", "25".to_owned());
        values.insert("DATA_DIR", "/tmp/replica".to_owned());
        values.insert("WEB_DIST", "/tmp/web".to_owned());
        values.insert("BIND_ADDR", "127.0.0.1:9000".to_owned());
        let replica = parse(&values)?;
        assert_eq!(replica.initial_role, NodeRole::Replica);
        assert_eq!(replica.max_upload_bytes, 1024);
        assert_eq!(replica.session_ttl_hours, 2);
        assert_eq!(replica.replication_batch_size, 100);
        assert_eq!(replica.replication_poll_interval, Duration::from_millis(25));
        Ok(())
    }

    #[test]
    fn rejects_invalid_roles_limits_and_urls() {
        for (key, value) in [
            ("NODE_ROLE", "secondary"),
            ("PRIMARY_URL", "not a url"),
            ("BIND_ADDR", "not an address"),
            ("MAX_UPLOAD_BYTES", "zero"),
            ("MAX_UPLOAD_BYTES", "0"),
            ("SESSION_TTL_HOURS", "0"),
            ("SESSION_TTL_HOURS", "-1"),
            ("REPLICATION_BATCH_SIZE", "-1"),
            ("REPLICATION_BATCH_SIZE", "501"),
            ("REPLICATION_POLL_MS", "0"),
        ] {
            let mut values = valid_values();
            values.insert(key, value.to_owned());
            assert!(parse(&values).is_err(), "accepted {key}={value}");
        }
    }

    #[test]
    fn rejects_missing_or_weak_required_settings() {
        let mut replica = valid_values();
        replica.insert("NODE_ROLE", "replica".to_owned());
        assert!(parse(&replica).is_err());

        let mut missing = valid_values();
        missing.remove("DATABASE_URL");
        assert!(parse(&missing).is_err());

        for (key, value) in [
            ("ADMIN_USERNAME", " "),
            ("ADMIN_PASSWORD", "short"),
            ("REPLICATION_TOKEN", "short"),
            ("PROMOTION_TOKEN", "short"),
        ] {
            let mut values = valid_values();
            values.insert(key, value.to_owned());
            assert!(parse(&values).is_err());
        }
        let mut long_username = valid_values();
        long_username.insert("ADMIN_USERNAME", "a".repeat(129));
        assert!(parse(&long_username).is_err());
    }
}
