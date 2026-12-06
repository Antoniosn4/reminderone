//! `reminder-server --host 0.0.0.0 --port 8000` — o sidecar do app desktop.
//!
//! Mesma linha de comando do `server/entrypoint.py` (argparse): `--host`
//! (padrão 127.0.0.1) e `--port` (padrão 8000), também como `--host=X`.
//! Porta ocupada → mensagem no stderr e código de saída 1, como o uvicorn.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::net::SocketAddr;
use std::process::ExitCode;

use reminder_server::{app, AppState, Config};

const USAGE: &str = "usage: reminder-server [-h] [--host HOST] [--port PORT]";

struct Args {
    host: String,
    port: u16,
}

fn parse_args() -> Result<Args, String> {
    let mut host = "127.0.0.1".to_string();
    let mut port = 8000u16;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "-h" || arg == "--help" {
            println!("{USAGE}\n\nReminder1 local server");
            std::process::exit(0);
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name.to_string(), Some(value.to_string())),
            None => (arg.clone(), None),
        };
        // O argparse aceita prefixos sem ambiguidade (--ho, --po...).
        let option = if name.len() >= 3 && "--host".starts_with(&name) {
            "host"
        } else if name.len() >= 3 && "--port".starts_with(&name) {
            "port"
        } else {
            return Err(format!("unrecognized arguments: {arg}"));
        };
        let value = match inline.or_else(|| args.next()) {
            Some(value) => value,
            None => return Err(format!("argument --{option}: expected one argument")),
        };
        if option == "host" {
            host = value;
        } else {
            port = value
                .trim()
                .replace('_', "")
                .parse()
                .map_err(|_| format!("argument --port: invalid int value: '{value}'"))?;
        }
    }
    if host.is_empty() {
        host = "127.0.0.1".into();
    }
    Ok(Args { host, port })
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{USAGE}\nreminder-server: error: {message}");
            return ExitCode::from(2);
        }
    };
    reminder_server::paths::load_env_files();
    let state = AppState::new(Config::from_env());

    let listener = match tokio::net::TcpListener::bind((args.host.as_str(), args.port)).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("ERROR: não foi possível escutar em {}:{}: {error}", args.host, args.port);
            return ExitCode::from(1);
        }
    };
    let service = app(state).into_make_service_with_connect_info::<SocketAddr>();
    if let Err(error) = axum::serve(listener, service).await {
        eprintln!("ERROR: {error}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
