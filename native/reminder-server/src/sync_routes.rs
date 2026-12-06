//! Rotas da sincronização desktop ↔ mobile (`server/routers/sync.py`).
//!
//! Ordem de avaliação do FastAPI 0.111, que as respostas de erro seguem:
//! 1. JSON do corpo inválido → 422 `json_invalid` (antes de tudo);
//! 2. dependências: `require_local` (403) e `require_token` (412/401);
//! 3. caminho, query e corpo → 422 com todos os erros juntos;
//! 4. a rota.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, Response};
use regex::Regex;
use serde_json::{json, Map, Value};

use crate::http::{detail, header_text, internal_error, json_response, parse_json_body, read_body, validation, with_header, ParsedBody};
use crate::lan::lan_addresses;
use crate::router::Ctx;
use crate::security::{is_loopback, token_matches};
use crate::state::AppState;
use crate::store::{Envelope, StoreError, SyncStore, ENTITIES};
use crate::validate::{
    bool_field, child, literal, loc, missing, model_attributes_type, path_param, query_float, query_int, str_field,
    Errors, IntRule, StrRule,
};

pub const MAX_BATCH: usize = 500;
pub const MAX_PULL_PAGE: i128 = 1000;
pub const DEFAULT_PULL_PAGE: i128 = 500;
pub const MAX_PAYLOAD_CHARS: usize = 1_000_000;

const ISO_UTC_MS: &str = r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$";
const BASE64_32_BYTES: &str = r"^[A-Za-z0-9+/]{43}=$";
const REQUEST_ID: &str = r"^[0-9a-f]{32}$";
const AUTH_HASH: &str = r"^[0-9a-f]{64}$";

static ISO_UTC_MS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(ISO_UTC_MS).unwrap());
static BASE64_32_BYTES_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(BASE64_32_BYTES).unwrap());
static REQUEST_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(REQUEST_ID).unwrap());
static AUTH_HASH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(AUTH_HASH).unwrap());

/// `Literal[tuple(sorted(ENTITIES))]`.
fn sorted_entities() -> Vec<&'static str> {
    let mut entities = ENTITIES.to_vec();
    entities.sort_unstable();
    entities
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, StoreError> + Send + 'static,
) -> Result<T, Response<Body>> {
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(StoreError::AlreadyPaired)) => Err(detail(409, "paired_with_another_key")),
        _ => Err(internal_error()),
    }
}

fn require_local(ctx: &Ctx) -> Result<(), Response<Body>> {
    if is_loopback(&ctx.client_host) {
        Ok(())
    } else {
        Err(detail(403, "Disponível só no próprio computador."))
    }
}

fn get_store(state: &AppState) -> Result<Arc<SyncStore>, Response<Body>> {
    state.store().map_err(|_| internal_error())
}

async fn require_token(state: &Arc<AppState>, headers: &HeaderMap) -> Result<Arc<SyncStore>, Response<Body>> {
    let store = get_store(state)?;
    let auth_hash = {
        let store = store.clone();
        blocking(move || store.auth_hash()).await?
    };
    let Some(auth_hash) = auth_hash else {
        return Err(detail(412, "not_paired"));
    };
    let authorization = header_text(headers, "authorization");
    if !token_matches(authorization.as_deref(), Some(&auth_hash)) {
        return Err(detail(401, "invalid_token"));
    }
    Ok(store)
}

/// O corpo como objeto (modelo do Pydantic), ou o erro do corpo inteiro.
fn body_object<'a>(errors: &mut Errors, body: &'a ParsedBody) -> Option<&'a Map<String, Value>> {
    let at = loc(&["body"]);
    match body {
        ParsedBody::Empty => {
            missing(errors, &at, Value::Null);
            None
        }
        ParsedBody::Raw(text) => {
            model_attributes_type(errors, &at, json!(text));
            None
        }
        ParsedBody::Json(Value::Object(object)) => Some(object),
        ParsedBody::Json(other) => {
            model_attributes_type(errors, &at, other.clone());
            None
        }
    }
}

/// Lê e interpreta o corpo; devolve também os headers para as dependências.
async fn json_body(request: Request) -> Result<(HeaderMap, ParsedBody), Response<Body>> {
    let (parts, body) = request.into_parts();
    let bytes = read_body(body).await?;
    let parsed = parse_json_body(&parts.headers, &bytes)?;
    Ok((parts.headers, parsed))
}

fn query_map(request: &Request) -> std::collections::HashMap<String, String> {
    // parse_qsl(keep_blank_values=True); o último valor de cada nome vence.
    form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes()).into_owned().collect()
}

// ── Rotas ───────────────────────────────────────────────────

pub async fn status(state: &Arc<AppState>, request: Request) -> Response<Body> {
    let store = match require_token(state, request.headers()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    match blocking(move || store.status()).await {
        Ok((store_id, cursor)) => json_response(200, &json!({"paired": true, "storeId": store_id, "cursor": cursor})),
        Err(response) => response,
    }
}

fn validate_envelope(errors: &mut Errors, item: &Value, at: &[Value]) -> Option<Envelope> {
    let Some(object) = item.as_object() else {
        model_attributes_type(errors, at, item.clone());
        return None;
    };
    let entities = sorted_entities();
    let entity = match object.get("entity") {
        None => {
            missing(errors, &child(at, "entity"), item.clone());
            None
        }
        Some(value) => literal(errors, value, &child(at, "entity"), &entities),
    };
    let id = str_field(errors, object, "id", at, StrRule { min: Some(1), max: Some(200), pattern: None }, None);
    let updated_at = str_field(
        errors,
        object,
        "updatedAt",
        at,
        StrRule { pattern: Some((&ISO_UTC_MS_RE, ISO_UTC_MS)), ..Default::default() },
        None,
    );
    let deleted = bool_field(errors, object, "deleted", at, None);
    let payload =
        str_field(errors, object, "payload", at, StrRule { min: Some(1), max: Some(MAX_PAYLOAD_CHARS), pattern: None }, None);
    Some(Envelope { entity: entity?, id: id?, updated_at: updated_at?, deleted: deleted?, payload: payload?, seq: None })
}

pub async fn push(state: &Arc<AppState>, request: Request) -> Response<Body> {
    let (headers, body) = match json_body(request).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let store = match require_token(state, &headers).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let mut errors = Errors::default();
    let mut device_id = String::new();
    let mut changes = Vec::new();
    if let Some(object) = body_object(&mut errors, &body) {
        let at = loc(&["body"]);
        device_id = str_field(&mut errors, object, "deviceId", &at, StrRule { max: Some(100), ..Default::default() }, Some(""))
            .unwrap_or_default();
        let changes_at = child(&at, "changes");
        match object.get("changes") {
            None => missing(&mut errors, &changes_at, Value::Object(object.clone())),
            Some(Value::Array(items)) if items.len() > MAX_BATCH => errors.push(
                "too_long",
                &changes_at,
                format!("List should have at most {MAX_BATCH} items after validation, not {}", items.len()),
                Value::Array(items.clone()),
                Some(json!({"field_type": "List", "max_length": MAX_BATCH, "actual_length": items.len()})),
            ),
            Some(Value::Array(items)) => {
                for (index, item) in items.iter().enumerate() {
                    if let Some(envelope) = validate_envelope(&mut errors, item, &child(&changes_at, index)) {
                        changes.push(envelope);
                    }
                }
            }
            Some(other) => errors.push("list_type", &changes_at, "Input should be a valid list", other.clone(), None),
        }
    }
    if !errors.is_empty() {
        return validation(errors.0);
    }
    let result = match blocking(move || store.push(&changes, &device_id)).await {
        Ok(result) => result,
        Err(response) => return response,
    };
    state.changes.notify_waiters();
    let accepted: Vec<Value> = result.accepted.iter().map(|(entity, id)| json!({"entity": entity, "id": id})).collect();
    let rejected: Vec<Value> = result.rejected.iter().map(Envelope::to_wire).collect();
    json_response(200, &json!({"accepted": accepted, "rejected": rejected, "cursor": result.cursor}))
}

pub async fn pull(state: &Arc<AppState>, request: Request) -> Response<Body> {
    let store = match require_token(state, request.headers()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let query = query_map(&request);
    let mut errors = Errors::default();
    let since = query_int(&mut errors, query.get("since").map(String::as_str), "since", 0, IntRule { ge: Some(0), le: None });
    let limit = query_int(
        &mut errors,
        query.get("limit").map(String::as_str),
        "limit",
        DEFAULT_PULL_PAGE,
        IntRule { ge: Some(1), le: Some(MAX_PULL_PAGE) },
    );
    let (Some(since), Some(limit)) = (since, limit) else { return validation(errors.0) };
    // Inteiro maior que o do SQLite: OverflowError no Python → 500.
    let Ok(since) = i64::try_from(since) else { return internal_error() };
    let limit = limit as i64;
    match blocking(move || store.pull(since, limit)).await {
        Ok(page) => json_response(
            200,
            &json!({
                "storeId": page.store_id,
                "changes": page.changes.iter().map(Envelope::to_wire).collect::<Vec<_>>(),
                "cursor": page.cursor,
                "hasMore": page.has_more,
            }),
        ),
        Err(response) => response,
    }
}

pub async fn pair(state: &Arc<AppState>, ctx: &Ctx, request: Request) -> Response<Body> {
    let (_headers, body) = match json_body(request).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    if let Err(response) = require_local(ctx) {
        return response;
    }
    let store = match get_store(state) {
        Ok(store) => store,
        Err(response) => return response,
    };
    let mut errors = Errors::default();
    let mut fields = None;
    if let Some(object) = body_object(&mut errors, &body) {
        let at = loc(&["body"]);
        let auth_hash = str_field(
            &mut errors,
            object,
            "authHash",
            &at,
            StrRule { pattern: Some((&AUTH_HASH_RE, AUTH_HASH)), ..Default::default() },
            None,
        );
        let reset = bool_field(&mut errors, object, "reset", &at, Some(false));
        if let (Some(auth_hash), Some(reset)) = (auth_hash, reset) {
            fields = Some((auth_hash, reset));
        }
    }
    let Some((auth_hash, reset)) = fields.filter(|_| errors.is_empty()) else { return validation(errors.0) };
    match blocking(move || store.pair(&auth_hash, reset)).await {
        Ok(store_id) => {
            state.changes.notify_waiters();
            json_response(200, &json!({"storeId": store_id}))
        }
        Err(response) => response,
    }
}

pub async fn unpair(state: &Arc<AppState>, ctx: &Ctx) -> Response<Body> {
    if let Err(response) = require_local(ctx) {
        return response;
    }
    let store = match get_store(state) {
        Ok(store) => store,
        Err(response) => return response,
    };
    if let Err(response) = blocking(move || store.unpair()).await {
        return response;
    }
    state.join_requests.clear();
    state.changes.notify_waiters();
    json_response(200, &json!({"paired": false}))
}

pub async fn join(state: &Arc<AppState>, ctx: &Ctx, request: Request) -> Response<Body> {
    let (_headers, body) = match json_body(request).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let mut errors = Errors::default();
    let mut fields = None;
    if let Some(object) = body_object(&mut errors, &body) {
        let at = loc(&["body"]);
        let device_id =
            str_field(&mut errors, object, "deviceId", &at, StrRule { min: Some(1), max: Some(100), pattern: None }, None);
        let device_name =
            str_field(&mut errors, object, "deviceName", &at, StrRule { max: Some(100), ..Default::default() }, Some(""));
        let public_key = str_field(
            &mut errors,
            object,
            "publicKey",
            &at,
            StrRule { pattern: Some((&BASE64_32_BYTES_RE, BASE64_32_BYTES)), ..Default::default() },
            None,
        );
        if let (Some(a), Some(b), Some(c)) = (device_id, device_name, public_key) {
            fields = Some((a, b, c));
        }
    }
    let Some((device_id, device_name, public_key)) = fields.filter(|_| errors.is_empty()) else {
        return validation(errors.0);
    };
    if let Err(limited) = state.join_limiter.check(&ctx.client_host) {
        return with_header(detail(429, &limited.message()), "retry-after", &limited.retry_in.to_string());
    }
    let name = device_name.trim();
    let name = if name.is_empty() { "Aparelho" } else { name };
    match state.join_requests.create(&device_id, name, &public_key) {
        Ok(item) => json_response(200, &json!({"requestId": item.id})),
        Err(_) => detail(429, "too_many_join_requests"),
    }
}

fn request_id_param(errors: &mut Errors, ctx: &Ctx) -> Option<String> {
    let raw = ctx.params.first().map(String::as_str).unwrap_or("");
    path_param(errors, raw, "request_id", &REQUEST_ID_RE, REQUEST_ID)
}

pub fn join_status(state: &Arc<AppState>, ctx: &Ctx) -> Response<Body> {
    let mut errors = Errors::default();
    let Some(request_id) = request_id_param(&mut errors, ctx) else { return validation(errors.0) };
    match state.join_requests.poll(&request_id) {
        Some(value) => json_response(200, &value),
        None => detail(404, "unknown_join_request"),
    }
}

pub fn join_requests(state: &Arc<AppState>, ctx: &Ctx) -> Response<Body> {
    if let Err(response) = require_local(ctx) {
        return response;
    }
    json_response(200, &json!({"requests": state.join_requests.pending()}))
}

pub async fn approve(state: &Arc<AppState>, ctx: &Ctx, request: Request) -> Response<Body> {
    let (_headers, body) = match json_body(request).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    if let Err(response) = require_local(ctx) {
        return response;
    }
    let mut errors = Errors::default();
    let request_id = request_id_param(&mut errors, ctx);
    let mut fields = None;
    if let Some(object) = body_object(&mut errors, &body) {
        let at = loc(&["body"]);
        let desktop_public_key = str_field(
            &mut errors,
            object,
            "desktopPublicKey",
            &at,
            StrRule { pattern: Some((&BASE64_32_BYTES_RE, BASE64_32_BYTES)), ..Default::default() },
            None,
        );
        let sealed =
            str_field(&mut errors, object, "sealed", &at, StrRule { min: Some(1), max: Some(2_000), pattern: None }, None);
        if let (Some(a), Some(b)) = (desktop_public_key, sealed) {
            fields = Some((a, b));
        }
    }
    let (Some(request_id), Some((desktop_public_key, sealed))) = (request_id, fields) else {
        return validation(errors.0);
    };
    if !errors.is_empty() {
        return validation(errors.0);
    }
    if !state.join_requests.approve(&request_id, &desktop_public_key, &sealed) {
        return detail(404, "unknown_join_request");
    }
    json_response(200, &json!({"approved": true}))
}

pub fn deny(state: &Arc<AppState>, ctx: &Ctx) -> Response<Body> {
    if let Err(response) = require_local(ctx) {
        return response;
    }
    let mut errors = Errors::default();
    let Some(request_id) = request_id_param(&mut errors, ctx) else { return validation(errors.0) };
    if !state.join_requests.deny(&request_id) {
        return detail(404, "unknown_join_request");
    }
    json_response(200, &json!({"denied": true}))
}

/// Porta do `Host` da requisição (`request.url.port or 8000`).
fn request_port(request: &Request) -> Option<u16> {
    let host = header_text(request.headers(), "host")?;
    let port_text = if host.starts_with('[') {
        host.rsplit_once("]:").map(|(_, port)| port)?
    } else {
        host.rsplit_once(':').map(|(_, port)| port)?
    };
    port_text.parse::<u16>().ok()
}

pub fn hosts(ctx: &Ctx, request: &Request) -> Response<Body> {
    if let Err(response) = require_local(ctx) {
        return response;
    }
    let port = request_port(request).filter(|&port| port != 0).unwrap_or(8000);
    json_response(200, &json!({"port": port, "addresses": lan_addresses()}))
}

const CHANGES_RECHECK: Duration = Duration::from_millis(250);

/// Long poll autenticado: responde quando o cursor ou o `storeId` mudam, ou
/// no fim da espera. Os envelopes continuam saindo só pelo `/pull`.
pub async fn changes(state: &Arc<AppState>, request: Request) -> Response<Body> {
    let store = match require_token(state, request.headers()).await {
        Ok(store) => store,
        Err(response) => return response,
    };
    let query = query_map(&request);
    let mut errors = Errors::default();
    let since = query_int(&mut errors, query.get("since").map(String::as_str), "since", 0, IntRule { ge: Some(0), le: None });
    let store_id = query.get("store_id").cloned().unwrap_or_default();
    let timeout = query_float(&mut errors, query.get("timeout").map(String::as_str), "timeout", 25.0, 0.0, 25.0);
    let (Some(since), Some(timeout)) = (since, timeout) else { return validation(errors.0) };
    let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(timeout.max(0.0));
    loop {
        // Cadastrar a espera antes de ler evita perder uma push no meio.
        let notified = state.changes.notified();
        let current = {
            let store = store.clone();
            match blocking(move || store.status()).await {
                Ok(current) => current,
                Err(response) => return response,
            }
        };
        let (current_id, cursor) = current;
        if current_id.as_deref() != Some(store_id.as_str())
            || i128::from(cursor) != since
            || tokio::time::Instant::now() >= deadline
        {
            return json_response(200, &json!({"storeId": current_id.unwrap_or_default(), "cursor": cursor}));
        }
        // Rechecagem a cada 250 ms também enxerga outro processo no mesmo sync.db.
        let wake = tokio::time::Instant::now() + CHANGES_RECHECK;
        tokio::select! {
            _ = notified => {}
            _ = tokio::time::sleep_until(wake.min(deadline)) => {}
        }
    }
}
