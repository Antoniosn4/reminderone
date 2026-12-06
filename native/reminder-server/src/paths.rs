//! Onde o servidor guarda o estado (`server/app_paths.py`).
//!
//! - Dados: `REMINDER_DATA_DIR` ou `%LOCALAPPDATA%\Reminder1` (Windows),
//!   `~/Library/Application Support/Reminder1` (macOS) e
//!   `$XDG_DATA_HOME/Reminder1` ou `~/.local/share/Reminder1` (Linux).
//! - `.env`: `REMINDER_ENV_FILE`, depois o do diretório de dados, o ao lado do
//!   executável e, rodando do código-fonte, o `server/.env` do repositório.

use std::env;
use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "Reminder1";

fn non_empty_var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

/// `Path.home()` do Python.
pub fn home_dir() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    non_empty_var(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

/// `Path(...).expanduser()`: só o `~` no começo.
pub fn expand_user(raw: &str) -> PathBuf {
    if raw == "~" {
        return home_dir();
    }
    for prefix in ["~/", "~\\"] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            return home_dir().join(rest);
        }
    }
    PathBuf::from(raw)
}

pub fn app_data_dir() -> PathBuf {
    if let Some(custom) = non_empty_var("REMINDER_DATA_DIR") {
        return expand_user(&custom);
    }
    if cfg!(windows) {
        return match non_empty_var("LOCALAPPDATA").or_else(|| non_empty_var("APPDATA")) {
            Some(base) => expand_user(&base).join(APP_NAME),
            None => home_dir().join("AppData").join("Local").join(APP_NAME),
        };
    }
    if cfg!(target_os = "macos") {
        return home_dir().join("Library").join("Application Support").join(APP_NAME);
    }
    match non_empty_var("XDG_DATA_HOME") {
        Some(base) => expand_user(&base).join(APP_NAME),
        None => home_dir().join(".local").join("share").join(APP_NAME),
    }
}

pub fn app_data_file(name: &str) -> PathBuf {
    app_data_dir().join(name)
}

pub fn exe_dir() -> Option<PathBuf> {
    env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// A pasta `server/` do repositório, quando o binário roda de dentro dele
/// (`cargo run`, `tauri dev`). No app instalado não existe.
pub fn dev_server_dir() -> Option<PathBuf> {
    let start = exe_dir()?;
    start
        .ancestors()
        .map(|dir| dir.join("server"))
        .find(|server| server.join("main.py").is_file() && server.join("routers").join("whisper.py").is_file())
}

pub fn env_file_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(explicit) = non_empty_var("REMINDER_ENV_FILE") {
        candidates.push(expand_user(&explicit));
    }
    candidates.push(app_data_file(".env"));
    if let Some(dir) = exe_dir() {
        candidates.push(dir.join(".env"));
    }
    if let Some(server) = dev_server_dir() {
        candidates.push(server.join(".env"));
    }
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|path| seen.insert(path.to_string_lossy().into_owned()));
    candidates
}

/// `load_dotenv(override=False)` em cada candidato, na ordem: o primeiro que
/// define uma variável ganha, e o ambiente do processo ganha de todos.
pub fn load_env_files() {
    for file in env_file_candidates() {
        if let Ok(bytes) = std::fs::read(&file) {
            crate::dotenv::load(&String::from_utf8_lossy(&bytes));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // Variáveis de ambiente são globais do processo.
    static ENV: Mutex<()> = Mutex::new(());

    #[test]
    fn data_dir_respeita_o_override() {
        let _guard = ENV.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        env::set_var("REMINDER_DATA_DIR", dir.path());
        assert_eq!(app_data_dir(), dir.path());
        assert_eq!(app_data_file(".env"), dir.path().join(".env"));
        env::remove_var("REMINDER_DATA_DIR");
    }

    #[test]
    fn env_explicito_vem_primeiro_e_depois_o_do_diretorio_de_dados() {
        let _guard = ENV.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        env::set_var("REMINDER_DATA_DIR", dir.path());
        env::set_var("REMINDER_ENV_FILE", dir.path().join("custom.env"));
        let candidates = env_file_candidates();
        assert_eq!(candidates[0], dir.path().join("custom.env"));
        assert_eq!(candidates[1], dir.path().join(".env"));
        env::remove_var("REMINDER_ENV_FILE");
        assert_eq!(env_file_candidates()[0], dir.path().join(".env"));
        env::remove_var("REMINDER_DATA_DIR");
    }

    #[test]
    fn override_vazio_e_ignorado() {
        let _guard = ENV.lock().unwrap();
        env::set_var("REMINDER_DATA_DIR", "");
        assert!(app_data_dir().ends_with(APP_NAME));
        env::remove_var("REMINDER_DATA_DIR");
    }
}
