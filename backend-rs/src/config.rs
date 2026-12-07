//! 設定。Java 版 `application.properties` の既定値と環境変数名をそのまま引き継ぐ。

use std::path::PathBuf;
use std::str::FromStr;

use sqlx::postgres::PgConnectOptions;

pub const DEFAULT_DATASOURCE_URL: &str = "jdbc:postgresql://kakeibo-database:5432/kakeibo";
pub const DEFAULT_CORS: &str =
    "http://localhost:*,http://127.0.0.1:*,http://192.168.*.*:*,http://10.*.*.*:*,http://172.*.*.*:*";
pub const DEFAULT_ENC_PASSWORD: &str = "dev-change-me-please";
pub const DEFAULT_ENC_SALT: &str = "5c0744940b5c369b";

#[derive(Clone, Debug)]
pub struct Config {
    pub datasource_url: String,
    pub datasource_username: Option<String>,
    pub datasource_password: Option<String>,
    pub cors_allowed_origin_patterns: Vec<String>,
    pub encryption_password: String,
    pub encryption_salt: String,
    pub port: u16,
    pub upload_dir: PathBuf,
    pub prompts_dir: Option<PathBuf>,
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

impl Config {
    pub fn from_env() -> Self {
        let cors = env_nonempty("APP_CORS_ALLOWED_ORIGIN_PATTERNS").unwrap_or_else(|| DEFAULT_CORS.to_string());
        Config {
            datasource_url: env_nonempty("SPRING_DATASOURCE_URL").unwrap_or_else(|| DEFAULT_DATASOURCE_URL.to_string()),
            datasource_username: Some(env_nonempty("SPRING_DATASOURCE_USERNAME").unwrap_or_else(|| "postgres".into())),
            datasource_password: Some(env_nonempty("SPRING_DATASOURCE_PASSWORD").unwrap_or_else(|| "password".into())),
            cors_allowed_origin_patterns: split_patterns(&cors),
            encryption_password: env_nonempty("APP_ENCRYPTION_PASSWORD").unwrap_or_else(|| DEFAULT_ENC_PASSWORD.into()),
            encryption_salt: env_nonempty("APP_ENCRYPTION_SALT").unwrap_or_else(|| DEFAULT_ENC_SALT.into()),
            port: env_nonempty("SERVER_PORT")
                .and_then(|p| p.parse().ok())
                .unwrap_or(8080),
            upload_dir: PathBuf::from(env_nonempty("KAKEIBO_UPLOAD_DIR").unwrap_or_else(|| "./chat-uploads/".into())),
            prompts_dir: env_nonempty("KAKEIBO_PROMPTS_DIR").map(PathBuf::from),
        }
    }

    /// `jdbc:postgresql://host:port/db?params` を sqlx の接続設定に変換する。
    /// ユーザー名・パスワードは環境変数（Spring の `spring.datasource.username/password`）を優先する。
    pub fn pg_connect_options(&self) -> Result<PgConnectOptions, String> {
        let mut opts = parse_jdbc_url(&self.datasource_url)?;
        if let Some(u) = &self.datasource_username {
            opts = opts.username(u);
        }
        if let Some(p) = &self.datasource_password {
            opts = opts.password(p);
        }
        Ok(opts)
    }
}

/// Spring の `List<String>` 変換と同じく、カンマで分割して前後の空白を除く。
pub fn split_patterns(s: &str) -> Vec<String> {
    s.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect()
}

/// `jdbc:postgresql://...` / `postgresql://...` / `postgres://...` を解釈する。
/// pgjdbc 固有のクエリパラメータ（`currentSchema` など）は sqlx が知らないので捨て、
/// `user` / `password` / `sslmode` / `application_name` / `options` だけを引き継ぐ。
pub fn parse_jdbc_url(url: &str) -> Result<PgConnectOptions, String> {
    let u = url.trim();
    let u = u.strip_prefix("jdbc:").unwrap_or(u);
    let rest = u
        .strip_prefix("postgresql://")
        .or_else(|| u.strip_prefix("postgres://"))
        .ok_or_else(|| format!("unsupported datasource url: {url}"))?;
    let (base, query) = match rest.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (rest, None),
    };
    let mut kept = Vec::new();
    if let Some(q) = query {
        for (k, v) in form_urlencoded::parse(q.as_bytes()) {
            let key = match k.as_ref() {
                "user" => "user",
                "password" => "password",
                "sslmode" => "sslmode",
                "ApplicationName" | "application_name" => "application_name",
                "options" => "options",
                _ => continue,
            };
            kept.push(format!(
                "{}={}",
                key,
                percent_encoding::utf8_percent_encode(&v, percent_encoding::NON_ALPHANUMERIC)
            ));
        }
    }
    let rebuilt = if kept.is_empty() {
        format!("postgresql://{base}")
    } else {
        format!("postgresql://{base}?{}", kept.join("&"))
    };
    PgConnectOptions::from_str(&rebuilt).map_err(|e| format!("invalid datasource url {url}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_jdbc_url() {
        let o = parse_jdbc_url("jdbc:postgresql://kakeibo-database:5432/kakeibo").unwrap();
        assert_eq!(o.get_host(), "kakeibo-database");
        assert_eq!(o.get_port(), 5432);
        assert_eq!(o.get_database(), Some("kakeibo"));
    }

    #[test]
    fn drops_unknown_jdbc_params() {
        let o = parse_jdbc_url("jdbc:postgresql://db:5433/k?currentSchema=public&user=alice&sslmode=disable").unwrap();
        assert_eq!(o.get_port(), 5433);
        assert_eq!(o.get_username(), "alice");
    }

    #[test]
    fn splits_cors_patterns() {
        assert_eq!(split_patterns(" http://a:* , http://b "), vec!["http://a:*", "http://b"]);
    }
}
