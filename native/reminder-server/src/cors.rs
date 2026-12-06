//! CORS com as mesmas regras do `CORSMiddleware` do Starlette 0.37, na
//! configuração do `server/main.py`: origens explícitas (`REMINDER_ALLOWED_ORIGINS`),
//! métodos GET/POST/DELETE e os headers Content-Type, Authorization e
//! X-Gemini-Key.

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Response};

use crate::http::{header_text, OutsideCors};

pub const DEFAULT_ALLOWED_ORIGINS: &str =
    "http://localhost:5173,http://127.0.0.1:5173,tauri://localhost,http://tauri.localhost,https://tauri.localhost";

const ALLOW_METHODS: [&str; 3] = ["GET", "POST", "DELETE"];
/// `sorted(SAFELISTED_HEADERS | set(allow_headers))`.
const ALLOW_HEADERS: [&str; 6] =
    ["Accept", "Accept-Language", "Authorization", "Content-Language", "Content-Type", "X-Gemini-Key"];
const MAX_AGE: &str = "600";

pub struct Cors {
    origins: Vec<String>,
    allow_all: bool,
}

pub enum CorsDecision {
    /// Preflight respondido pelo próprio middleware.
    Preflight(Response<Body>),
    /// Requisição comum: segue para a rota; a origem entra na resposta.
    Simple(String),
    /// Sem header `Origin`: nada a fazer.
    None,
}

impl Cors {
    pub fn from_list(raw: &str) -> Self {
        let origins: Vec<String> =
            raw.split(',').map(str::trim).filter(|origin| !origin.is_empty()).map(String::from).collect();
        let allow_all = origins.iter().any(|origin| origin == "*");
        Self { origins, allow_all }
    }

    fn is_allowed(&self, origin: &str) -> bool {
        self.allow_all || self.origins.iter().any(|allowed| allowed == origin)
    }

    pub fn decide(&self, method: &str, headers: &HeaderMap) -> CorsDecision {
        let Some(origin) = header_text(headers, "origin") else { return CorsDecision::None };
        if method == "OPTIONS" && headers.contains_key("access-control-request-method") {
            return CorsDecision::Preflight(self.preflight(&origin, headers));
        }
        CorsDecision::Simple(origin)
    }

    fn preflight(&self, origin: &str, headers: &HeaderMap) -> Response<Body> {
        let requested_method = header_text(headers, "access-control-request-method").unwrap_or_default();
        let requested_headers = header_text(headers, "access-control-request-headers");
        let mut failures = Vec::new();
        let mut builder = Response::builder();
        if self.allow_all {
            builder = builder.header("access-control-allow-origin", "*");
        } else {
            builder = builder.header("vary", "Origin");
        }
        builder = builder
            .header("access-control-allow-methods", ALLOW_METHODS.join(", "))
            .header("access-control-max-age", MAX_AGE)
            .header("access-control-allow-headers", ALLOW_HEADERS.join(", "));
        if self.is_allowed(origin) {
            if !self.allow_all {
                builder = builder.header("access-control-allow-origin", latin1(origin));
            }
        } else {
            failures.push("origin");
        }
        if !ALLOW_METHODS.contains(&requested_method.as_str()) {
            failures.push("method");
        }
        if let Some(requested) = requested_headers {
            let allowed: Vec<String> = ALLOW_HEADERS.iter().map(|h| h.to_lowercase()).collect();
            if requested.to_lowercase().split(',').any(|header| !allowed.iter().any(|a| a == header.trim())) {
                failures.push("headers");
            }
        }
        let (status, text) = if failures.is_empty() {
            (200, "OK".to_string())
        } else {
            (400, format!("Disallowed CORS {}", failures.join(", ")))
        };
        builder
            .status(status)
            .header("content-type", "text/plain; charset=utf-8")
            .body(Body::from(text))
            .expect("resposta válida")
    }

    pub fn finish(&self, origin: &str, has_cookie: bool, response: &mut Response<Body>) {
        if response.extensions().get::<OutsideCors>().is_some() {
            return;
        }
        let headers = response.headers_mut();
        if self.allow_all {
            headers.insert("access-control-allow-origin", HeaderValue::from_static("*"));
            if has_cookie {
                explicit_origin(headers, origin);
            }
        } else if self.is_allowed(origin) {
            explicit_origin(headers, origin);
        }
    }
}

fn latin1(text: &str) -> HeaderValue {
    let bytes: Vec<u8> = text.chars().map(|c| c as u32 as u8).collect();
    HeaderValue::from_bytes(&bytes).unwrap_or_else(|_| HeaderValue::from_static(""))
}

fn explicit_origin(headers: &mut HeaderMap, origin: &str) {
    headers.insert("access-control-allow-origin", latin1(origin));
    let vary = match headers.get("vary").and_then(|value| value.to_str().ok()) {
        Some(existing) if !existing.is_empty() => format!("{existing}, Origin"),
        _ => "Origin".into(),
    };
    if let Ok(value) = HeaderValue::from_str(&vary) {
        headers.insert("vary", value);
    }
}
