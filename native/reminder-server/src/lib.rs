//! Servidor local do Reminder1, em Rust.
//!
//! Substitui o sidecar FastAPI (`server/main.py`) mantendo o mesmo contrato
//! HTTP: mesmas rotas, códigos de status, corpos de erro (`{"detail": ...}`,
//! inclusive os 422 no formato do Pydantic), CORS, guarda da rede local e o
//! mesmo banco `sync.db`. A referência de comportamento continua sendo o
//! servidor Python: `tests/serverContract.e2e.test.js` manda as mesmas
//! requisições aos dois e compara as respostas.
//!
//! A transcrição de voz continua no faster-whisper (Python), num processo
//! ajudante que só sobe na primeira transcrição (`whisper.rs`).

pub mod clock;
pub mod cors;
pub mod docs;
pub mod dotenv;
pub mod gemini;
pub mod http;
pub mod join;
pub mod lan;
pub mod paths;
pub mod rate_limit;
pub mod router;
pub mod security;
pub mod state;
pub mod store;
pub mod sync_routes;
pub mod validate;
pub mod whisper;

pub use router::app;
pub use state::{AppState, Config};
