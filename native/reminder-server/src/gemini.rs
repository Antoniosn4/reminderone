//! Proxy do Gemini (`POST /api/gemini` do `server/main.py`).
//!
//! - A chave vem do header `X-Gemini-Key` (prioridade) ou do `GEMINI_API_KEY`
//!   e vai ao Google no header `x-goog-api-key`, nunca na URL.
//! - Limite de 20 chamadas por minuto por IP.
//! - Repassa só `contents` e `generationConfig.{responseMimeType,
//!   responseSchema}` (o `model_dump()` do Pydantic descarta o resto).
//! - Erro do Google: o mesmo status, com `"Erro da API Gemini: <texto>"`.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, Response};
use serde_json::{json, Value};

use crate::http::{detail, internal_error, json_response, parse_json_body, read_body, validation, with_header, ParsedBody};
use crate::router::Ctx;
use crate::state::AppState;
use crate::validate::{check_str, child, loc, missing, model_attributes_type, Errors, StrRule};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

fn validate_request(body: &ParsedBody) -> Result<Value, Vec<Value>> {
    let mut errors = Errors::default();
    let at = loc(&["body"]);
    let object = match body {
        ParsedBody::Empty => {
            missing(&mut errors, &at, Value::Null);
            return Err(errors.0);
        }
        ParsedBody::Raw(text) => {
            model_attributes_type(&mut errors, &at, json!(text));
            return Err(errors.0);
        }
        ParsedBody::Json(Value::Object(object)) => object,
        ParsedBody::Json(other) => {
            model_attributes_type(&mut errors, &at, other.clone());
            return Err(errors.0);
        }
    };
    let contents = match object.get("contents") {
        None => {
            missing(&mut errors, &child(&at, "contents"), Value::Object(object.clone()));
            None
        }
        Some(Value::Array(items)) => Some(Value::Array(items.clone())),
        Some(other) => {
            errors.push("list_type", &child(&at, "contents"), "Input should be a valid list", other.clone(), None);
            None
        }
    };
    let config_at = child(&at, "generationConfig");
    let config = match object.get("generationConfig") {
        None => {
            missing(&mut errors, &config_at, Value::Object(object.clone()));
            None
        }
        Some(Value::Object(config)) => {
            let mime = match config.get("responseMimeType") {
                None => {
                    missing(&mut errors, &child(&config_at, "responseMimeType"), Value::Object(config.clone()));
                    None
                }
                Some(value) => check_str(&mut errors, value, &child(&config_at, "responseMimeType"), StrRule::default()),
            };
            let schema = match config.get("responseSchema") {
                None => {
                    missing(&mut errors, &child(&config_at, "responseSchema"), Value::Object(config.clone()));
                    None
                }
                Some(value) => Some(value.clone()),
            };
            match (mime, schema) {
                (Some(mime), Some(schema)) => Some(json!({"responseMimeType": mime, "responseSchema": schema})),
                _ => None,
            }
        }
        Some(other) => {
            model_attributes_type(&mut errors, &config_at, other.clone());
            None
        }
    };
    match (contents, config) {
        (Some(contents), Some(config)) if errors.is_empty() => {
            Ok(json!({"contents": contents, "generationConfig": config}))
        }
        _ => Err(errors.0),
    }
}

pub async fn proxy(state: &Arc<AppState>, ctx: &Ctx, request: Request) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let bytes = match read_body(body).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let parsed = match parse_json_body(&parts.headers, &bytes) {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let payload = match validate_request(&parsed) {
        Ok(payload) => payload,
        Err(errors) => return validation(errors),
    };

    // Prioridade: header do frontend > variável de ambiente (header vazio não conta).
    let header_key = parts.headers.get("x-gemini-key").filter(|value| !value.as_bytes().is_empty()).cloned();
    let api_key = match header_key {
        Some(value) => value,
        None => match state.config.gemini_api_key.as_deref().and_then(|key| HeaderValue::from_str(key).ok()) {
            Some(value) => value,
            None => {
                return detail(
                    500,
                    "GEMINI_API_KEY não configurada. Configure em Configurações > Chave da API Gemini.",
                )
            }
        },
    };

    if let Err(limited) = state.gemini_limiter.check(&ctx.client_host) {
        return with_header(detail(429, &limited.message()), "retry-after", &limited.retry_in.to_string());
    }

    let body = serde_json::to_vec(&payload).expect("JSON serializável");
    let response = state
        .http
        .post(&state.config.gemini_url)
        .timeout(REQUEST_TIMEOUT)
        .header("Content-Type", "application/json")
        .header("x-goog-api-key", api_key)
        .body(body)
        .send()
        .await;
    // Falha de rede/tempo esgotado: exceção não tratada no Python → 500 em texto.
    let Ok(response) = response else { return internal_error() };
    let status = response.status().as_u16();
    let Ok(text) = response.text().await else { return internal_error() };
    if status != 200 {
        return detail(status, &format!("Erro da API Gemini: {text}"));
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => json_response(200, &value),
        Err(_) => internal_error(),
    }
}
