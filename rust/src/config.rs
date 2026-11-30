//! Runtime configuration from the environment. Names follow the Java deployment
//! (k8s/deployment.yaml, application.yml) so the same Secrets and ConfigMap apply.
use lapin::uri::{AMQPAuthority, AMQPQueryString, AMQPScheme, AMQPUri, AMQPUserInfo};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use std::{str::FromStr, time::Duration};

#[derive(Clone, Debug)]
pub struct Config {
    pub database: PgConnectOptions,
    pub amqp: AMQPUri,
    pub business_events: bool,
    pub telegram_bot_token: Option<String>,
    pub telegram_chat_id: Option<String>,
    pub http_port: u16,
    /// Upper bound for one database call before it counts as a dependency failure.
    pub db_timeout: Duration,
    /// Time allowed after SIGTERM for in-flight work before unacked messages are requeued.
    pub shutdown_grace: Duration,
}

#[derive(Debug, PartialEq)]
pub struct ConfigError(pub String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let get = |key: &str| get(key).filter(|value| !value.trim().is_empty());
        let require = |key: &str| get(key).ok_or_else(|| ConfigError(format!("{key} is required")));
        let number = |key: &str, default: u64| -> Result<u64, ConfigError> {
            get(key).map_or(Ok(default), |value| {
                value.trim().parse().map_err(|_| ConfigError(format!("{key} must be a number")))
            })
        };

        let database = match get("CONSUMER_DATABASE_URL") {
            Some(url) => PgConnectOptions::from_str(&url)
                .map_err(|_| ConfigError("CONSUMER_DATABASE_URL is not a valid Postgres URL".into()))?,
            None => {
                // Same default as application.yml: sslMode=${SPRING_DATASOURCE_SSLMODE:require}.
                let ssl = get("SPRING_DATASOURCE_SSLMODE").unwrap_or_else(|| "require".into());
                PgConnectOptions::new_without_pgpass()
                    .host(&require("SPRING_DATASOURCE_HOST")?)
                    .port(number("SPRING_DATASOURCE_PORT", 5432)? as u16)
                    .database(&require("SPRING_DATASOURCE_DBNAME")?)
                    .username(&require("SPRING_DATASOURCE_USERNAME")?)
                    .password(&require("SPRING_DATASOURCE_PASSWORD")?)
                    .ssl_mode(PgSslMode::from_str(&ssl).map_err(|_| {
                        ConfigError("SPRING_DATASOURCE_SSLMODE must be disable, prefer, require, verify-ca or verify-full".into())
                    })?)
            }
        };

        let amqp = match get("CONSUMER_AMQP_URL") {
            Some(url) => AMQPUri::from_str(&url).map_err(|_| ConfigError("CONSUMER_AMQP_URL is not a valid AMQP URL".into()))?,
            // application.yml defaults: localhost:5672, vhost "/". No default credentials in Rust.
            None => AMQPUri {
                scheme: AMQPScheme::AMQP,
                authority: AMQPAuthority {
                    userinfo: AMQPUserInfo {
                        username: require("RABBITMQ_USERNAME")?,
                        password: require("RABBITMQ_PASSWORD")?,
                    },
                    host: get("RABBITMQ_HOST").unwrap_or_else(|| "localhost".into()),
                    port: number("RABBITMQ_PORT", 5672)? as u16,
                },
                vhost: get("RABBITMQ_VIRTUAL_HOST").unwrap_or_else(|| "/".into()),
                query: AMQPQueryString::default(),
            },
        };

        let business_events = match get("CONSUMER_BUSINESS_EVENTS_ENABLED").as_deref().map(str::trim) {
            None => false,
            Some(value) if value.eq_ignore_ascii_case("true") => true,
            Some(value) if value.eq_ignore_ascii_case("false") => false,
            Some(_) => return Err(ConfigError("CONSUMER_BUSINESS_EVENTS_ENABLED must be true or false".into())),
        };

        Ok(Self {
            database,
            amqp,
            business_events,
            telegram_bot_token: get("TELEGRAM_BOT_TOKEN"),
            telegram_chat_id: get("TELEGRAM_CHAT_ID"),
            http_port: number("SERVER_PORT", 8081)? as u16,
            db_timeout: Duration::from_secs(number("CONSUMER_DB_TIMEOUT_SECONDS", 10)?),
            shutdown_grace: Duration::from_secs(number("CONSUMER_SHUTDOWN_GRACE_SECONDS", 25)?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn config(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Config::from_lookup(|key| map.get(key).cloned())
    }

    const JAVA_ENV: &[(&str, &str)] = &[
        ("SPRING_DATASOURCE_HOST", "postgres.default.svc"),
        ("SPRING_DATASOURCE_PORT", "5433"),
        ("SPRING_DATASOURCE_DBNAME", "peoplesystem"),
        ("SPRING_DATASOURCE_USERNAME", "app"),
        ("SPRING_DATASOURCE_PASSWORD", "p@ss/word"),
        ("SPRING_DATASOURCE_SSLMODE", "disable"),
        ("RABBITMQ_HOST", "rabbitmq-service"),
        ("RABBITMQ_PORT", "5672"),
        ("RABBITMQ_USERNAME", "mq"),
        ("RABBITMQ_PASSWORD", "s3:cr@t"),
        ("RABBITMQ_VIRTUAL_HOST", "/"),
        ("SERVER_PORT", "8081"),
    ];

    #[test]
    fn reads_the_java_deployment_variables() {
        let config = config(JAVA_ENV).unwrap();
        assert_eq!(config.database.get_host(), "postgres.default.svc");
        assert_eq!(config.database.get_port(), 5433);
        assert_eq!(config.database.get_database(), Some("peoplesystem"));
        assert_eq!(config.database.get_username(), "app");
        assert!(matches!(config.database.get_ssl_mode(), PgSslMode::Disable));
        assert_eq!(config.amqp.authority.host, "rabbitmq-service");
        assert_eq!(config.amqp.authority.userinfo.password, "s3:cr@t");
        assert_eq!(config.amqp.vhost, "/");
        assert_eq!(config.http_port, 8081);
        assert!(!config.business_events, "business events default off");
        assert_eq!(config.telegram_bot_token, None);
        assert_eq!(config.shutdown_grace, Duration::from_secs(25));
    }

    #[test]
    fn ssl_defaults_to_require_like_application_yml() {
        let env: Vec<_> = JAVA_ENV.iter().copied().filter(|(k, _)| *k != "SPRING_DATASOURCE_SSLMODE").collect();
        assert!(matches!(config(&env).unwrap().database.get_ssl_mode(), PgSslMode::Require));
    }

    #[test]
    fn business_events_only_with_explicit_true() {
        let with = |value| {
            let mut env = JAVA_ENV.to_vec();
            env.push(("CONSUMER_BUSINESS_EVENTS_ENABLED", value));
            config(&env)
        };
        assert!(with("true").unwrap().business_events);
        assert!(with("TRUE").unwrap().business_events);
        assert!(!with("false").unwrap().business_events);
        assert!(with("yes").is_err());
    }

    #[test]
    fn missing_credentials_fail_fast() {
        let env: Vec<_> = JAVA_ENV.iter().copied().filter(|(k, _)| *k != "RABBITMQ_PASSWORD").collect();
        assert_eq!(config(&env).unwrap_err(), ConfigError("RABBITMQ_PASSWORD is required".into()));
    }

    #[test]
    fn url_overrides_for_local_runs() {
        let config = config(&[
            ("CONSUMER_DATABASE_URL", "postgres://u:p@localhost:55432/postgres"),
            ("CONSUMER_AMQP_URL", "amqp://u:p@127.0.0.1:5673/test"),
            ("TELEGRAM_BOT_TOKEN", "t"),
            ("TELEGRAM_CHAT_ID", "c"),
        ])
        .unwrap();
        assert_eq!(config.database.get_port(), 55432);
        assert_eq!(config.amqp.authority.port, 5673);
        assert_eq!(config.amqp.vhost, "test");
        assert_eq!(config.telegram_chat_id.as_deref(), Some("c"));
    }
}
