Sidecars do app desktop
=======================

Antes de rodar `npm run tauri dev` ou `npm run tauri:build`, este diretório precisa
conter os dois executáveis, com o nome exato que o Tauri espera:

  reminder-server-x86_64-pc-windows-msvc.exe    servidor local nativo (Rust, native/reminder-server)
  reminder-whisper-x86_64-pc-windows-msvc.exe   ajudante de transcrição (faster-whisper, PyInstaller)

Gere os dois com:

  npm run sidecar:build

Isso executa scripts/build-sidecar.ps1 e copia os binários para cá. O app sobe só o
reminder-server; ele inicia o reminder-whisper (que fica ao lado dele no app
instalado) na primeira transcrição de voz.
