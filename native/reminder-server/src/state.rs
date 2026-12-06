//! Estado compartilhado do servidor e configuração lida do ambiente.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::cors::{Cors, DEFAULT_ALLOWED_ORIGINS};
use crate::join::JoinRequests;
use crate::rate_limit::SlidingWindowRateLimiter;
use crate::store::{StoreError, SyncStore};
use crate::whisper::WhisperBridge;

pub const GEMINI_URL: &str =
    "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent";
pub const GEMINI_RATE_LIMIT_PER_MINUTE: usize = 20;
pub const JOIN_RATE_LIMIT_PER_MINUTE: usize = 12;
pub const RATE_LIMIT_WINDOW_SEC: u64 = 60;

#[derive(Clone, Debug)]
pub struct Config {
    /// `GEMINI_API_KEY` do ambiente/.env (o header `X-Gemini-Key` tem prioridade).
    pub gemini_api_key: Option<String>,
    /// Endpoint do Gemini; `REMINDER_GEMINI_URL` troca por um falso nos testes.
    pub gemini_url: String,
    pub allowed_origins: String,
    /// `sync.db`; `None` = `<diretório de dados>/sync.db`, resolvido no 1º uso.
    pub sync_db: Option<PathBuf>,
}

impl Config {
    /// Lê o ambiente (depois de carregar os `.env`).
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).ok();
        Self {
            gemini_api_key: var("GEMINI_API_KEY").filter(|key| !key.is_empty()),
            gemini_url: var("REMINDER_GEMINI_URL").filter(|url| !url.is_empty()).unwrap_or_else(|| GEMINI_URL.into()),
            allowed_origins: var("REMINDER_ALLOWED_ORIGINS").unwrap_or_else(|| DEFAULT_ALLOWED_ORIGINS.into()),
            sync_db: None,
        }
    }
}

pub struct AppState {
    pub config: Config,
    pub cors: Cors,
    store: Mutex<Option<Arc<SyncStore>>>,
    pub join_requests: JoinRequests,
    pub join_limiter: SlidingWindowRateLimiter,
    pub gemini_limiter: SlidingWindowRateLimiter,
    pub http: reqwest::Client,
    pub whisper: WhisperBridge,
    /// Acorda as esperas de `/changes` assim que uma push deste processo grava.
    pub changes: tokio::sync::Notify,
}

impl AppState {
    pub fn new(config: Config) -> Arc<Self> {
        Self::with_whisper(config, WhisperBridge::from_env())
    }

    pub fn with_whisper(config: Config, whisper: WhisperBridge) -> Arc<Self> {
        Arc::new(Self {
            cors: Cors::from_list(&config.allowed_origins),
            config,
            store: Mutex::new(None),
            join_requests: JoinRequests::default(),
            join_limiter: SlidingWindowRateLimiter::new(JOIN_RATE_LIMIT_PER_MINUTE, RATE_LIMIT_WINDOW_SEC),
            gemini_limiter: SlidingWindowRateLimiter::new(GEMINI_RATE_LIMIT_PER_MINUTE, RATE_LIMIT_WINDOW_SEC),
            http: reqwest::Client::builder().build().expect("cliente HTTP"),
            whisper,
            changes: tokio::sync::Notify::new(),
        })
    }

    /// O banco da sincronização, criado na primeira chamada (`get_store`).
    pub fn store(&self) -> Result<Arc<SyncStore>, StoreError> {
        let mut slot = self.store.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(store) = slot.as_ref() {
            return Ok(store.clone());
        }
        let path = self.config.sync_db.clone().unwrap_or_else(|| crate::paths::app_data_file("sync.db"));
        let store = Arc::new(SyncStore::open(path)?);
        *slot = Some(store.clone());
        Ok(store)
    }
}
