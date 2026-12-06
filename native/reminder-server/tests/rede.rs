//! Quem pode o quê pela rede local (os testes de rede de
//! `server/tests/test_sync.py` e `test_join.py`). Por HTTP numa máquina só a
//! conexão sempre vem do loopback; aqui o IP do cliente é injetado.

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response};
use http_body_util::BodyExt;
use reminder_server::whisper::WhisperBridge;
use reminder_server::{app, AppState, Config};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const LAN: &str = "192.168.1.50:50000";
const LOCAL: &str = "127.0.0.1:50000";

fn sha256(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

struct Fixture {
    _dir: tempfile::TempDir,
    state: std::sync::Arc<AppState>,
    token: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        gemini_api_key: None,
        gemini_url: "http://127.0.0.1:9/nao-usado".into(),
        allowed_origins: reminder_server::cors::DEFAULT_ALLOWED_ORIGINS.into(),
        sync_db: Some(dir.path().join("sync.db")),
    };
    let state = AppState::with_whisper(config, WhisperBridge::new(None));
    let token = sha256(&format!("reminder-sync-auth|{}", "11".repeat(32)));
    Fixture { _dir: dir, state, token }
}

impl Fixture {
    fn pair(&self) {
        self.state.store().unwrap().pair(&sha256(&self.token), false).unwrap();
    }

    async fn call(&self, from: &str, method: &str, path: &str, token: bool, body: Option<Value>) -> Response<Body> {
        let mut builder = Request::builder().method(method).uri(path);
        if token {
            builder = builder.header("authorization", format!("Bearer {}", self.token));
        }
        let body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                Body::from(serde_json::to_vec(&value).unwrap())
            }
            None => Body::empty(),
        };
        let mut request = builder.body(body).unwrap();
        request.extensions_mut().insert(ConnectInfo(from.parse::<SocketAddr>().unwrap()));
        app(self.state.clone()).oneshot(request).await.unwrap()
    }

    async fn status(&self, from: &str, method: &str, path: &str, token: bool, body: Option<Value>) -> u16 {
        self.call(from, method, path, token, body).await.status().as_u16()
    }
}

async fn body_json(response: Response<Body>) -> Value {
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

#[tokio::test]
async fn health_check_aberto_para_a_rede() {
    let f = fixture();
    let response = f.call(LAN, "GET", "/", false, None).await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    assert_eq!(body["service"], "Reminder Local Server");
    assert_eq!(body["syncProtocol"], 1);
}

#[tokio::test]
async fn outras_rotas_exigem_o_token_vindo_da_rede() {
    let f = fixture();
    f.pair();
    assert_eq!(f.status(LAN, "POST", "/api/gemini", false, Some(json!({}))).await, 401);
    assert_eq!(f.status(LAN, "GET", "/docs", false, None).await, 401);
    assert_eq!(f.status(LAN, "GET", "/openapi.json", false, None).await, 401);
    assert_eq!(f.status(LAN, "GET", "/nao-existe", false, None).await, 401);
    // Com o token, chega à rota (que recusa o corpo vazio).
    assert_eq!(f.status(LAN, "POST", "/api/gemini", true, Some(json!({}))).await, 422);
    let response = f.call(LAN, "POST", "/api/gemini", false, Some(json!({}))).await;
    assert_eq!(body_json(response).await, json!({"detail": "invalid_token"}));
}

#[tokio::test]
async fn rede_fechada_antes_do_pareamento() {
    let f = fixture();
    assert_eq!(f.status(LAN, "POST", "/api/gemini", true, Some(json!({}))).await, 401);
}

#[tokio::test]
async fn esta_maquina_nao_precisa_do_token() {
    let f = fixture();
    assert_eq!(f.status(LOCAL, "POST", "/api/gemini", false, Some(json!({}))).await, 422);
    assert_eq!(f.status(LOCAL, "GET", "/openapi.json", false, None).await, 200);
    assert_eq!(f.status("[::ffff:127.0.0.1]:1", "GET", "/openapi.json", false, None).await, 200);
}

#[tokio::test]
async fn preflight_da_rede_sem_token_para_no_lan_guard_sem_cors() {
    let f = fixture();
    f.pair();
    let mut request = Request::builder()
        .method("OPTIONS")
        .uri("/api/gemini")
        .header("origin", "http://localhost:5173")
        .header("access-control-request-method", "POST")
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(LAN.parse::<SocketAddr>().unwrap()));
    let response = app(f.state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), 401);
    assert!(response.headers().get("access-control-allow-origin").is_none());
}

#[tokio::test]
async fn pareamento_hosts_e_aprovacao_so_desta_maquina() {
    let f = fixture();
    assert_eq!(f.status(LAN, "POST", "/api/sync/pair", false, Some(json!({"authHash": "a".repeat(64)}))).await, 403);
    assert_eq!(f.status(LAN, "POST", "/api/sync/unpair", false, None).await, 403);
    assert_eq!(f.status(LAN, "GET", "/api/sync/hosts", false, None).await, 403);
    assert_eq!(f.status(LAN, "GET", "/api/sync/join-requests", false, None).await, 403);
    let id = "a".repeat(32);
    let approve = json!({"desktopPublicKey": format!("{}=", "A".repeat(43)), "sealed": "s"});
    assert_eq!(f.status(LAN, "POST", &format!("/api/sync/join-requests/{id}/approve"), false, Some(approve)).await, 403);
    assert_eq!(f.status(LAN, "POST", &format!("/api/sync/join-requests/{id}/deny"), false, None).await, 403);
    assert_eq!(f.status(LOCAL, "GET", "/api/sync/hosts", false, None).await, 200);
}

#[tokio::test]
async fn aparelho_da_rede_pede_entrada_e_o_desktop_aprova() {
    let f = fixture();
    let public_key = format!("{}=", "A".repeat(43));
    let response = f
        .call(LAN, "POST", "/api/sync/join", false, Some(json!({"deviceId": "phone", "deviceName": "Pixel", "publicKey": public_key})))
        .await;
    assert_eq!(response.status(), 200);
    let request_id = body_json(response).await["requestId"].as_str().unwrap().to_string();
    let pending = body_json(f.call(LOCAL, "GET", "/api/sync/join-requests", false, None).await).await;
    assert_eq!(pending["requests"][0]["deviceName"], "Pixel");
    let approve = json!({"desktopPublicKey": public_key, "sealed": "v1.AAAA.c2Vs"});
    assert_eq!(f.status(LOCAL, "POST", &format!("/api/sync/join-requests/{request_id}/approve"), false, Some(approve)).await, 200);
    let first = body_json(f.call(LAN, "GET", &format!("/api/sync/join/{request_id}"), false, None).await).await;
    assert_eq!(first["status"], "approved");
    assert_eq!(f.status(LAN, "GET", &format!("/api/sync/join/{request_id}"), false, None).await, 404);
}

#[tokio::test]
async fn sincronia_pela_rede_com_token() {
    let f = fixture();
    assert_eq!(f.status(LAN, "GET", "/api/sync/status", true, None).await, 412);
    f.pair();
    assert_eq!(f.status(LAN, "GET", "/api/sync/status", false, None).await, 401);
    assert_eq!(f.status(LAN, "GET", "/api/sync/changes?timeout=0", false, None).await, 401);
    assert_eq!(f.status(LAN, "GET", "/api/sync/status", true, None).await, 200);
    let push = json!({"changes": [{"entity": "task", "id": "a", "updatedAt": "2026-10-11T12:00:00.000Z", "deleted": false, "payload": "v1.a.b"}]});
    assert_eq!(f.status(LAN, "POST", "/api/sync/push", true, Some(push)).await, 200);
    let page = body_json(f.call(LAN, "GET", "/api/sync/pull", true, None).await).await;
    assert_eq!(page["cursor"], 1);
}

#[tokio::test]
async fn transcritor_ausente_vira_500_com_detalhe() {
    let f = fixture();
    let response = f.call(LOCAL, "POST", "/api/whisper", false, None).await;
    assert_eq!(response.status(), 500);
    let body = body_json(response).await;
    assert!(body["detail"].as_str().unwrap().starts_with("Falha na transcrição do áudio:"));
}
