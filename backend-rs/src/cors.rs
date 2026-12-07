//! CORS とセキュリティヘッダ。Java 版 `config/SecurityConfig.java`（Spring Security の
//! CorsFilter + DefaultCorsProcessor + HeaderWriterFilter）と同じ判定・応答にする。

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use regex::Regex;

const ALLOWED_METHODS: [&str; 6] = ["GET", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"];

/// `CorsConfiguration.setAllowedOriginPatterns`。
#[derive(Clone)]
pub struct CorsPolicy {
    patterns: Vec<(String, Regex)>,
}

impl CorsPolicy {
    pub fn new(patterns: &[String]) -> Self {
        let patterns = patterns
            .iter()
            .map(|p| (p.clone(), compile_origin_pattern(p)))
            .collect();
        CorsPolicy { patterns }
    }

    /// `CorsConfiguration.checkOrigin`（末尾の / は除いて比較。大文字小文字は区別）。
    pub fn allows(&self, origin: &str) -> bool {
        let o = origin.strip_suffix('/').unwrap_or(origin);
        self.patterns.iter().any(|(decl, re)| decl == "*" || re.is_match(o))
    }
}

/// Spring の OriginPattern: `*` は任意文字列、末尾の `:[8080,8081]` / `:[*]` はポート指定。
fn compile_origin_pattern(p: &str) -> Regex {
    let mut base = p.to_string();
    let mut ports: Option<String> = None;
    if let Some(open) = p.rfind(":[") {
        if p.ends_with(']') {
            let list = &p[open + 2..p.len() - 1];
            let valid = list == "*" || list.split(',').all(|x| !x.is_empty() && x.chars().all(|c| c.is_ascii_digit()));
            if valid {
                base = p[..open].to_string();
                ports = Some(list.to_string());
            }
        }
    }
    let mut re = String::from("^");
    for (i, part) in base.split('*').enumerate() {
        if i > 0 {
            re.push_str(".*");
        }
        re.push_str(&regex::escape(part));
    }
    if let Some(ports) = ports {
        if ports == "*" {
            re.push_str(r"(:\d+)?");
        } else {
            re.push_str(&format!(":({})", ports.replace(',', "|")));
        }
    }
    re.push('$');
    Regex::new(&re).unwrap_or_else(|_| Regex::new("^$").unwrap())
}

/// リクエスト自身のオリジン（scheme はプロキシ無しの http 固定、Host ヘッダから）と一致するか。
fn is_same_origin(origin: &str, headers: &HeaderMap) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let Some(rest) = origin.strip_prefix("http://") else {
        return false;
    };
    let norm = |hp: &str| -> String {
        let hp = hp.to_ascii_lowercase();
        if hp.contains(':') && !hp.ends_with(']') {
            hp
        } else {
            format!("{hp}:80")
        }
    };
    norm(rest) == norm(host)
}

fn add_security_headers(h: &mut HeaderMap) {
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("x-xss-protection", HeaderValue::from_static("0"));
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, no-store, max-age=0, must-revalidate"),
        );
        h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
        h.insert(header::EXPIRES, HeaderValue::from_static("0"));
    }
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
}

fn add_vary(h: &mut HeaderMap) {
    for v in ["Origin", "Access-Control-Request-Method", "Access-Control-Request-Headers"] {
        h.append(header::VARY, HeaderValue::from_static(v));
    }
}

fn rejected() -> Response {
    let mut res = Response::new(Body::from("Invalid CORS request"));
    *res.status_mut() = StatusCode::FORBIDDEN;
    add_vary(res.headers_mut());
    add_security_headers(res.headers_mut());
    res
}

pub async fn cors_layer(State(policy): State<Arc<CorsPolicy>>, req: Request, next: Next) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let Some(origin) = origin.filter(|o| !is_same_origin(o, req.headers())) else {
        let mut res = next.run(req).await;
        add_security_headers(res.headers_mut());
        return res;
    };

    let preflight = req.method() == Method::OPTIONS && req.headers().contains_key(header::ACCESS_CONTROL_REQUEST_METHOD);

    if !policy.allows(&origin) {
        return rejected();
    }

    if preflight {
        let req_method = req
            .headers()
            .get(header::ACCESS_CONTROL_REQUEST_METHOD)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if !ALLOWED_METHODS.contains(&req_method.as_str()) {
            return rejected();
        }
        let req_headers: Vec<String> = req
            .headers()
            .get_all(header::ACCESS_CONTROL_REQUEST_HEADERS)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>())
            .collect();
        let mut res = Response::new(Body::empty());
        let h = res.headers_mut();
        add_vary(h);
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_str(&origin).unwrap_or(HeaderValue::from_static("null")));
        h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET,POST,PUT,DELETE,PATCH,OPTIONS"));
        if !req_headers.is_empty() {
            if let Ok(v) = HeaderValue::from_str(&req_headers.join(", ")) {
                h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, v);
            }
        }
        h.insert(header::ACCESS_CONTROL_ALLOW_CREDENTIALS, HeaderValue::from_static("true"));
        h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("1800"));
        add_security_headers(h);
        return res;
    }

    let mut res = next.run(req).await;
    let h = res.headers_mut();
    if !h.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN) {
        add_vary(h);
        if let Ok(v) = HeaderValue::from_str(&origin) {
            h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, v);
        }
        h.insert(header::ACCESS_CONTROL_ALLOW_CREDENTIALS, HeaderValue::from_static("true"));
    }
    add_security_headers(h);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> CorsPolicy {
        CorsPolicy::new(&crate::config::split_patterns(crate::config::DEFAULT_CORS))
    }

    #[test]
    fn default_patterns() {
        let p = policy();
        assert!(p.allows("http://localhost:3000"));
        assert!(p.allows("http://192.168.1.50:3000"));
        assert!(p.allows("http://10.0.0.1:80/"));
        assert!(!p.allows("http://kakeibo.home"));
        assert!(!p.allows("https://localhost:3000"));
        // Spring の ":*" は「":" の後に任意文字列」なので、ポート無しは通らない
        assert!(!p.allows("http://localhost"));
    }

    #[test]
    fn port_list_patterns() {
        let p = CorsPolicy::new(&["http://kakeibo.home:[80,3000]".into(), "https://*.example.com".into()]);
        assert!(p.allows("http://kakeibo.home:3000"));
        assert!(!p.allows("http://kakeibo.home:8080"));
        assert!(p.allows("https://a.b.example.com"));
    }
}
