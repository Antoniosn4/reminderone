//! Microfone do ditado por voz no WebView2 (Windows).
//!
//! O ditado usa `getUserMedia`. Quem decide essa permissão é o WebView2, por
//! origem, e a decisão fica salva no perfil do app (pasta `EBWebView`). Uma
//! recusa salva (o diálogo do WebView2 fechado ou respondido com "Bloquear")
//! vale para sempre, e o usuário não tem onde desfazê-la: o Reminder nem
//! aparece em Configurações > Privacidade > Microfone do Windows, porque quem
//! abre o microfone é o processo `msedgewebview2.exe`. O app ficava preso em
//! "Permissão de microfone negada".
//!
//! A única página que a janela carrega é o próprio app, então o microfone é
//! liberado só para as origens dele:
//!   1. grava "permitir" no perfil, o que desfaz um bloqueio salvo antes;
//!   2. responde aos pedidos novos sem abrir o diálogo do WebView2.
//! Outras origens e outras permissões seguem o comportamento padrão.
//! A chave geral do Windows ("Permitir que aplicativos da área de trabalho
//! acessem o microfone") continua valendo: desligada, o pedido falha.

use tauri::{Url, WebviewWindow};
use webview2_com::{
    take_pwstr,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Controller, ICoreWebView2Profile4, ICoreWebView2_13,
        COREWEBVIEW2_PERMISSION_KIND, COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
        COREWEBVIEW2_PERMISSION_STATE_ALLOW,
    },
    PermissionRequestedEventHandler, SetPermissionStateCompletedHandler,
};
use windows_core::{Interface, HSTRING, PWSTR};

/// Origem no formato do WebView2 (`http://localhost:5173`), ou `None` se não for uma URL.
pub fn origin_of(url: &str) -> Option<String> {
    let origin = Url::parse(url).ok()?.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

/// O pedido de `uri` vem de uma das origens do app?
pub fn is_app_origin(uri: &str, app_origins: &[String]) -> bool {
    origin_of(uri).is_some_and(|origin| app_origins.contains(&origin))
}

/// Libera o microfone para as origens do app na janela `window`.
pub fn allow_microphone(window: &WebviewWindow, app_origins: Vec<String>) {
    let result = window.with_webview(move |webview| {
        // SAFETY: chamadas COM ao WebView2 desta janela, feitas na thread da UI,
        // que é onde o Tauri executa este closure.
        if let Err(e) = unsafe { configure(&webview.controller(), app_origins) } {
            eprintln!("[aviso] Nao foi possivel liberar o microfone no WebView2: {e}");
        }
    });
    if let Err(e) = result {
        eprintln!("[aviso] WebView2 indisponivel para configurar o microfone: {e}");
    }
}

unsafe fn configure(
    controller: &ICoreWebView2Controller,
    app_origins: Vec<String>,
) -> windows_core::Result<()> {
    let core = controller.CoreWebView2()?;

    // 1. Desfaz um bloqueio salvo no perfil. Sem isto o WebView2 recusa direto,
    //    sem nem disparar o PermissionRequested abaixo. O runtime antigo, sem
    //    ICoreWebView2Profile4, cai só no passo 2.
    let profile = core
        .cast::<ICoreWebView2_13>()
        .and_then(|core| core.Profile())
        .and_then(|profile| profile.cast::<ICoreWebView2Profile4>());
    if let Ok(profile) = profile {
        for origin in &app_origins {
            profile.SetPermissionState(
                COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
                &HSTRING::from(origin.as_str()),
                COREWEBVIEW2_PERMISSION_STATE_ALLOW,
                &SetPermissionStateCompletedHandler::create(Box::new(|result| {
                    if let Err(e) = result {
                        eprintln!("[aviso] WebView2 recusou liberar o microfone: {e}");
                    }
                    Ok(())
                })),
            )?;
        }
    }

    // 2. Pedidos novos de microfone vindos do app: permite sem diálogo.
    let mut token = 0i64;
    core.add_PermissionRequested(
        &PermissionRequestedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else { return Ok(()) };
            let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
            args.PermissionKind(&mut kind)?;
            if kind != COREWEBVIEW2_PERMISSION_KIND_MICROPHONE {
                return Ok(());
            }
            let mut uri = PWSTR::null();
            args.Uri(&mut uri)?;
            if is_app_origin(&take_pwstr(uri), &app_origins) {
                args.SetState(COREWEBVIEW2_PERMISSION_STATE_ALLOW)?;
            }
            Ok(())
        })),
        &mut token,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origins() -> Vec<String> {
        vec!["http://tauri.localhost".into(), "http://localhost:5173".into()]
    }

    #[test]
    fn origem_do_app_em_producao_e_em_dev() {
        assert!(is_app_origin("http://tauri.localhost/index.html", &origins()));
        assert!(is_app_origin("http://localhost:5173/", &origins()));
    }

    #[test]
    fn outras_origens_nao_ganham_o_microfone() {
        assert!(!is_app_origin("http://localhost:5174/", &origins()));
        assert!(!is_app_origin("https://tauri.localhost/", &origins()));
        assert!(!is_app_origin("http://tauri.localhost.evil.com/", &origins()));
        assert!(!is_app_origin("https://example.com/", &origins()));
        assert!(!is_app_origin("nao e url", &origins()));
    }

    #[test]
    fn origem_sem_barra_nem_caminho() {
        assert_eq!(origin_of("http://localhost:5173/app?x=1").as_deref(), Some("http://localhost:5173"));
        assert_eq!(origin_of("http://tauri.localhost/").as_deref(), Some("http://tauri.localhost"));
    }
}
