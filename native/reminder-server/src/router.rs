//! Roteamento com a mesma ordem de camadas do app FastAPI:
//!
//! 1. erro interno → 500 em texto (fora de tudo);
//! 2. `lan_guard`: fora desta máquina, só `GET /`-qualquer-método em `/`,
//!    `/api/sync/*` (que se protegem sozinhas) ou quem tem o token;
//! 3. CORS;
//! 4. rotas — 404 `Not Found`, 405 `Method Not Allowed` com `Allow`, e o
//!    redirecionamento 307 da barra final do Starlette.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, Response};
use axum::Router;
use percent_encoding::percent_decode_str;
use serde_json::json;

use crate::cors::CorsDecision;
use crate::http::{detail, header_text, internal_error, json_response};
use crate::security::{is_loopback, token_matches};
use crate::state::AppState;
use crate::{docs, gemini, sync_routes, whisper};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteId {
    OpenApi,
    Docs,
    OAuth2Redirect,
    Redoc,
    Whisper,
    Status,
    Push,
    Pull,
    Pair,
    Unpair,
    Join,
    JoinStatus,
    JoinRequests,
    Approve,
    Deny,
    Hosts,
    Changes,
    Health,
    Gemini,
}

struct RouteDef {
    id: RouteId,
    path: &'static str,
    /// As rotas de documentação são `Route` do Starlette (GET + HEAD); as da
    /// API são `APIRoute` do FastAPI (só o método declarado).
    methods: &'static [&'static str],
}

/// Na ordem em que o FastAPI as registra.
const ROUTES: &[RouteDef] = &[
    RouteDef { id: RouteId::OpenApi, path: "/openapi.json", methods: &["GET", "HEAD"] },
    RouteDef { id: RouteId::Docs, path: "/docs", methods: &["GET", "HEAD"] },
    RouteDef { id: RouteId::OAuth2Redirect, path: "/docs/oauth2-redirect", methods: &["GET", "HEAD"] },
    RouteDef { id: RouteId::Redoc, path: "/redoc", methods: &["GET", "HEAD"] },
    RouteDef { id: RouteId::Whisper, path: "/api/whisper", methods: &["POST"] },
    RouteDef { id: RouteId::Status, path: "/api/sync/status", methods: &["GET"] },
    RouteDef { id: RouteId::Push, path: "/api/sync/push", methods: &["POST"] },
    RouteDef { id: RouteId::Pull, path: "/api/sync/pull", methods: &["GET"] },
    RouteDef { id: RouteId::Pair, path: "/api/sync/pair", methods: &["POST"] },
    RouteDef { id: RouteId::Unpair, path: "/api/sync/unpair", methods: &["POST"] },
    RouteDef { id: RouteId::Join, path: "/api/sync/join", methods: &["POST"] },
    RouteDef { id: RouteId::JoinStatus, path: "/api/sync/join/{request_id}", methods: &["GET"] },
    RouteDef { id: RouteId::JoinRequests, path: "/api/sync/join-requests", methods: &["GET"] },
    RouteDef { id: RouteId::Approve, path: "/api/sync/join-requests/{request_id}/approve", methods: &["POST"] },
    RouteDef { id: RouteId::Deny, path: "/api/sync/join-requests/{request_id}/deny", methods: &["POST"] },
    RouteDef { id: RouteId::Hosts, path: "/api/sync/hosts", methods: &["GET"] },
    RouteDef { id: RouteId::Changes, path: "/api/sync/changes", methods: &["GET"] },
    RouteDef { id: RouteId::Health, path: "/", methods: &["GET"] },
    RouteDef { id: RouteId::Gemini, path: "/api/gemini", methods: &["POST"] },
];

/// Casa o caminho com o padrão; `{param}` = um segmento não vazio (`[^/]+`).
fn match_path(pattern: &str, path: &str) -> Option<Vec<String>> {
    let pattern_parts: Vec<&str> = pattern.split('/').collect();
    let path_parts: Vec<&str> = path.split('/').collect();
    if pattern_parts.len() != path_parts.len() {
        return None;
    }
    let mut params = Vec::new();
    for (expected, actual) in pattern_parts.iter().zip(&path_parts) {
        if expected.starts_with('{') {
            if actual.is_empty() {
                return None;
            }
            params.push(actual.to_string());
        } else if expected != actual {
            return None;
        }
    }
    Some(params)
}

/// O que a rota recebe.
pub struct Ctx {
    pub client_host: String,
    pub params: Vec<String>,
}

pub fn app(state: Arc<AppState>) -> Router {
    Router::new().fallback(handle).with_state(state)
}

/// Aborta a tarefa da rota quando o cliente desiste (o hyper derruba este
/// futuro), como o `request.is_disconnected()` do long poll.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn handle(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response<Body> {
    let task = tokio::spawn(serve(state, peer, request));
    let _guard = AbortOnDrop(task.abort_handle());
    match task.await {
        Ok(response) => response,
        Err(_) => internal_error(),
    }
}

fn client_host(peer: &SocketAddr) -> String {
    match peer {
        SocketAddr::V4(v4) => v4.ip().to_string(),
        SocketAddr::V6(v6) => v6.ip().to_string(),
    }
}

async fn serve(state: Arc<AppState>, peer: SocketAddr, request: Request) -> Response<Body> {
    let host = client_host(&peer);
    let path = percent_decode_str(request.uri().path()).decode_utf8_lossy().into_owned();

    // lan_guard
    if !(path == "/" || is_loopback(&host) || path.starts_with("/api/sync/")) {
        let auth_hash = {
            let state = state.clone();
            match tokio::task::spawn_blocking(move || state.store().and_then(|store| store.auth_hash())).await {
                Ok(Ok(hash)) => hash,
                _ => return internal_error(),
            }
        };
        let authorization = header_text(request.headers(), "authorization");
        if !token_matches(authorization.as_deref(), auth_hash.as_deref()) {
            return detail(401, "invalid_token");
        }
    }

    // CORS
    let method = request.method().as_str().to_string();
    let decision = state.cors.decide(&method, request.headers());
    let origin = match decision {
        CorsDecision::Preflight(response) => return response,
        CorsDecision::Simple(origin) => Some(origin),
        CorsDecision::None => None,
    };
    let has_cookie = request.headers().contains_key(header::COOKIE);

    let mut response = route(&state, &host, &path, &method, request).await;
    if let Some(origin) = origin {
        state.cors.finish(&origin, has_cookie, &mut response);
    }
    response
}

async fn route(state: &Arc<AppState>, host: &str, path: &str, method: &str, request: Request) -> Response<Body> {
    let mut partial: Option<&RouteDef> = None;
    for definition in ROUTES {
        let Some(params) = match_path(definition.path, path) else { continue };
        if definition.methods.contains(&method) {
            let ctx = Ctx { client_host: host.to_string(), params };
            return dispatch(state, definition.id, ctx, request).await;
        }
        partial.get_or_insert(definition);
    }
    if let Some(definition) = partial {
        let mut response = detail(405, "Method Not Allowed");
        if let Ok(value) = definition.methods.join(", ").parse() {
            response.headers_mut().insert(header::ALLOW, value);
        }
        return response;
    }
    if path != "/" {
        let toggled = match path.strip_suffix('/') {
            Some(stripped) => stripped.to_string(),
            None => format!("{path}/"),
        };
        if ROUTES.iter().any(|definition| match_path(definition.path, &toggled).is_some()) {
            return redirect(&request, &toggled);
        }
    }
    detail(404, "Not Found")
}

fn redirect(request: &Request, path: &str) -> Response<Body> {
    let host = header_text(request.headers(), "host").unwrap_or_else(|| "localhost".into());
    let mut location = format!("http://{host}{path}");
    if let Some(query) = request.uri().query() {
        location.push('?');
        location.push_str(query);
    }
    Response::builder()
        .status(307)
        .header(header::LOCATION, location)
        .body(Body::empty())
        .expect("resposta válida")
}

async fn dispatch(state: &Arc<AppState>, id: RouteId, ctx: Ctx, request: Request) -> Response<Body> {
    match id {
        RouteId::OpenApi => docs::openapi(),
        RouteId::Docs => docs::swagger(),
        RouteId::OAuth2Redirect => docs::oauth2_redirect(),
        RouteId::Redoc => docs::redoc(),
        RouteId::Health => json_response(
            200,
            &json!({
                "status": "ok",
                "service": "Reminder Local Server",
                "api_key_loaded": state.config.gemini_api_key.is_some(),
                // Versão do protocolo de sincronização (o celular usa para achar o desktop na rede).
                "syncProtocol": 1,
            }),
        ),
        RouteId::Gemini => gemini::proxy(state, &ctx, request).await,
        RouteId::Whisper => whisper::proxy(state, &ctx, request).await,
        RouteId::Status => sync_routes::status(state, request).await,
        RouteId::Push => sync_routes::push(state, request).await,
        RouteId::Pull => sync_routes::pull(state, request).await,
        RouteId::Pair => sync_routes::pair(state, &ctx, request).await,
        RouteId::Unpair => sync_routes::unpair(state, &ctx).await,
        RouteId::Join => sync_routes::join(state, &ctx, request).await,
        RouteId::JoinStatus => sync_routes::join_status(state, &ctx),
        RouteId::JoinRequests => sync_routes::join_requests(state, &ctx),
        RouteId::Approve => sync_routes::approve(state, &ctx, request).await,
        RouteId::Deny => sync_routes::deny(state, &ctx),
        RouteId::Hosts => sync_routes::hosts(&ctx, &request),
        RouteId::Changes => sync_routes::changes(state, request).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caminho_com_parametro() {
        assert_eq!(match_path("/api/sync/join/{id}", "/api/sync/join/abc"), Some(vec!["abc".to_string()]));
        assert_eq!(match_path("/api/sync/join/{id}", "/api/sync/join/"), None);
        assert_eq!(match_path("/api/sync/join/{id}", "/api/sync/join/a/b"), None);
        assert_eq!(match_path("/", "/"), Some(vec![]));
        assert_eq!(match_path("/", "//"), None);
    }
}
