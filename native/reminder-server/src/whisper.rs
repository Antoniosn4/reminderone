//! Ponte para a transcrição de voz (`POST /api/whisper`).
//!
//! A transcrição continua no faster-whisper (Python), para o texto sair igual
//! ao de antes. Ele roda num processo ajudante (`server/whisper_app.py`) que
//! só sobe na primeira transcrição e fica de pé até o servidor fechar:
//! quem não usa a voz não paga os ~5 s de partida nem a memória do Python.
//!
//! O ajudante escuta só em 127.0.0.1 e faz toda a validação e o limite de
//! 10/min por IP do `routers/whisper.py` — com o IP do cliente original, que
//! vai no header `X-Reminder-Client`. Assim os códigos (422, 429, 415, 413,
//! 400, 500) e a ordem entre eles são os mesmos de antes.
//!
//! Onde está o ajudante, na ordem:
//! 1. `REMINDER_WHISPER_CMD`: comando em JSON (`["python.exe", "whisper_entrypoint.py"]`);
//! 2. `reminder-whisper(.exe)` ao lado deste executável (app instalado / `tauri dev`);
//! 3. rodando do repositório: `server/.venv` + `server/whisper_entrypoint.py`.
//!
//! No Windows o ajudante entra num Job Object com "matar ao fechar": se este
//! servidor morrer (inclusive morto pelo Tauri), o Python morre junto.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::Response;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::http::{detail, read_body};
use crate::router::Ctx;
use crate::state::AppState;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(120);
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
pub const CLIENT_HEADER: &str = "x-reminder-client";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
}

struct Running {
    child: Child,
    port: u16,
}

pub struct WhisperBridge {
    command: Option<HelperCommand>,
    running: Mutex<Option<Running>>,
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// Resolve o comando do ajudante (ver o topo do arquivo).
pub fn resolve_command() -> Option<HelperCommand> {
    if let Ok(raw) = std::env::var("REMINDER_WHISPER_CMD") {
        if let Ok(parts) = serde_json::from_str::<Vec<String>>(&raw) {
            if let Some((program, args)) = parts.split_first() {
                return Some(HelperCommand { program: program.into(), args: args.to_vec() });
            }
        }
    }
    if let Some(dir) = crate::paths::exe_dir() {
        let sibling = dir.join(exe_name("reminder-whisper"));
        if sibling.is_file() {
            return Some(HelperCommand { program: sibling, args: vec![] });
        }
    }
    let server = crate::paths::dev_server_dir()?;
    let entry = server.join("whisper_entrypoint.py");
    let python = [server.join(".venv").join("Scripts").join("python.exe"), server.join(".venv").join("bin").join("python")]
        .into_iter()
        .find(|candidate| candidate.is_file())?;
    entry.is_file().then(|| HelperCommand { program: python, args: vec![entry.to_string_lossy().into_owned()] })
}

fn free_port() -> std::io::Result<u16> {
    Ok(TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

impl WhisperBridge {
    pub fn new(command: Option<HelperCommand>) -> Self {
        Self { command, running: Mutex::new(None) }
    }

    pub fn from_env() -> Self {
        Self::new(resolve_command())
    }

    async fn start(&self, client: &reqwest::Client) -> Result<Running, String> {
        let command = self.command.as_ref().ok_or("transcritor local não encontrado")?;
        let port = free_port().map_err(|error| error.to_string())?;
        let mut process = Command::new(&command.program);
        process
            .args(&command.args)
            .args(["--host", "127.0.0.1", "--port", &port.to_string()])
            .env("PYTHONUTF8", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(if cfg!(debug_assertions) { Stdio::inherit() } else { Stdio::null() })
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            process.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = process.spawn().map_err(|error| format!("não foi possível iniciar o transcritor: {error}"))?;
        #[cfg(windows)]
        if let Some(handle) = child.raw_handle() {
            job::adopt(handle);
        }

        let health = format!("http://127.0.0.1:{port}/");
        let deadline = tokio::time::Instant::now() + STARTUP_TIMEOUT;
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!("o transcritor encerrou ao iniciar ({status})"));
            }
            if let Ok(response) = client.get(&health).timeout(Duration::from_secs(2)).send().await {
                if response.status().is_success() {
                    return Ok(Running { child, port });
                }
            }
            if tokio::time::Instant::now() >= deadline {
                let _ = child.start_kill();
                return Err("o transcritor não respondeu a tempo".into());
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    /// A porta do ajudante, subindo-o se preciso (um de cada vez).
    async fn port(&self, client: &reqwest::Client) -> Result<u16, String> {
        let mut running = self.running.lock().await;
        if let Some(current) = running.as_mut() {
            if matches!(current.child.try_wait(), Ok(None)) {
                return Ok(current.port);
            }
        }
        let started = self.start(client).await?;
        let port = started.port;
        *running = Some(started);
        Ok(port)
    }

    async fn forget(&self) {
        if let Some(mut current) = self.running.lock().await.take() {
            let _ = current.child.start_kill();
        }
    }
}

fn failure(reason: &str) -> Response<Body> {
    detail(500, &format!("Falha na transcrição do áudio: {reason}"))
}

pub async fn proxy(state: &Arc<AppState>, ctx: &Ctx, request: Request) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let bytes = match read_body(body).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let content_type = parts.headers.get("content-type").cloned();
    // Uma segunda tentativa se o ajudante tiver morrido entre duas transcrições.
    for attempt in 0..2 {
        let port = match state.whisper.port(&state.http).await {
            Ok(port) => port,
            Err(reason) => return failure(&reason),
        };
        let mut forward = state
            .http
            .post(format!("http://127.0.0.1:{port}/api/whisper"))
            .timeout(TRANSCRIBE_TIMEOUT)
            .header(CLIENT_HEADER, ctx.client_host.as_str())
            .body(bytes.clone());
        if let Some(value) = &content_type {
            forward = forward.header("content-type", value.clone());
        }
        match forward.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                let mut builder = Response::builder().status(status);
                for name in ["content-type", "retry-after"] {
                    if let Some(value) = response.headers().get(name) {
                        builder = builder.header(name, value.clone());
                    }
                }
                return match response.bytes().await {
                    Ok(body) => builder.body(Body::from(body)).expect("resposta válida"),
                    Err(error) => failure(&error.to_string()),
                };
            }
            Err(error) if attempt == 0 && error.is_connect() => state.whisper.forget().await,
            Err(error) => return failure(&error.to_string()),
        }
    }
    failure("o transcritor não respondeu")
}

#[cfg(windows)]
mod job {
    //! Job Object com `KILL_ON_JOB_CLOSE`: o handle fica aberto até este
    //! processo acabar; quando ele acaba, o Windows mata o ajudante (e os
    //! filhos dele, como o processo extraído do PyInstaller).
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    struct Job(HANDLE);
    // SAFETY: o handle do Job Object pode ser usado de qualquer thread.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    fn job() -> Option<&'static Job> {
        static JOB: OnceLock<Option<Job>> = OnceLock::new();
        JOB.get_or_init(|| unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            (ok != 0).then_some(Job(handle))
        })
        .as_ref()
    }

    pub fn adopt(process: std::os::windows::io::RawHandle) {
        if let Some(job) = job() {
            // SAFETY: handles válidos; falhar só significa não ter a limpeza automática.
            unsafe {
                AssignProcessToJobObject(job.0, process as HANDLE);
            }
        }
    }
}
