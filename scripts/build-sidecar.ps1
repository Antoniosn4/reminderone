# =============================================================
#  build-sidecar.ps1
#  Gera os dois sidecars do app desktop em src-tauri/binaries/,
#  com o sufixo de target que o Tauri exige
#  (ex: -x86_64-pc-windows-msvc.exe):
#
#  1. reminder-server  — o servidor local, nativo em Rust
#     (native/reminder-server): sincronização, proxy do Gemini e
#     ponte para a voz. É o que o app sobe na porta 8000.
#  2. reminder-whisper — o ajudante de transcrição (faster-whisper,
#     PyInstaller, venv em server/.venv-build). O servidor Rust só
#     o inicia na primeira transcrição.
# =============================================================

$ErrorActionPreference = "Stop"
$Root      = Resolve-Path "$PSScriptRoot\.."
$ServerDir = Join-Path $Root "server"
$NativeDir = Join-Path $Root "native\reminder-server"
$DistDir   = Join-Path $ServerDir "dist"
$Venv      = Join-Path $ServerDir ".venv-build"
$Binaries  = Join-Path $Root "src-tauri\binaries"

function Assert-ExitCode($Step) {
    if ($LASTEXITCODE -ne 0) { throw "$Step falhou (código $LASTEXITCODE)" }
}

# Target triple do Rust para nomear os binários.
$Target = & rustc -vV | Select-String "host:" | ForEach-Object { ($_ -split " ")[1] }
if (-not $Target) { $Target = "x86_64-pc-windows-msvc" }

if (-not (Test-Path $Binaries)) {
    New-Item -ItemType Directory -Path $Binaries | Out-Null
}

# ── 1. Servidor nativo (Rust) ──────────────────────────────────
Write-Host "==> Compilando o servidor nativo (cargo build --release)"
& cargo build --release --manifest-path (Join-Path $NativeDir "Cargo.toml")
Assert-ExitCode "cargo build"
$ServerExe = Join-Path $NativeDir "target\release\reminder-server.exe"
Copy-Item -Force $ServerExe (Join-Path $Binaries "reminder-server-$Target.exe")

# ── 2. Ajudante de transcrição (PyInstaller) ───────────────────
if (-not (Test-Path $Venv)) {
    Write-Host "==> Criando venv de build em $Venv"
    python -m venv $Venv
    Assert-ExitCode "python -m venv"
}
$PythonExe = Join-Path $Venv "Scripts\python.exe"

Write-Host "==> Instalando dependências do ajudante (silencioso)"
& $PythonExe -m pip install --disable-pip-version-check --no-input -r (Join-Path $ServerDir "requirements.txt") | Out-Null
Assert-ExitCode "pip install -r requirements.txt"
& $PythonExe -m pip install --disable-pip-version-check --no-input pyinstaller | Out-Null
Assert-ExitCode "pip install pyinstaller"

Write-Host "==> Compilando reminder-whisper.spec"
Push-Location $ServerDir
try {
    & $PythonExe -m PyInstaller --noconfirm --clean reminder-whisper.spec
    Assert-ExitCode "PyInstaller"
} finally {
    Pop-Location
}
Copy-Item -Force (Join-Path $DistDir "reminder-whisper.exe") (Join-Path $Binaries "reminder-whisper-$Target.exe")

Write-Host "==> Sidecars prontos em $Binaries"
Get-ChildItem $Binaries -Filter "reminder-*-$Target.exe" | ForEach-Object {
    Write-Host ("    {0}  {1:N1} MB" -f $_.Name, ($_.Length / 1MB))
}
