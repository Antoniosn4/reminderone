# =============================================================
#  reminder-whisper.spec
#  Spec PyInstaller do ajudante de transcrição (`reminder-whisper`):
#  só o faster-whisper (server/whisper_app.py). O servidor do app é
#  o nativo em Rust (native/reminder-server), que sobe este ajudante
#  na primeira transcrição.
#
#  Por que `--onefile`?
#    - O Tauri empacota cada sidecar como um único executável.
#    - Reduz a complexidade de assinatura/code-signing.
#  Por que hidden imports?
#    - uvicorn/fastapi carregam módulos dinamicamente; o PyInstaller
#      não consegue detectá-los apenas pelos imports estáticos.
# =============================================================

# -*- mode: python ; coding: utf-8 -*-

from PyInstaller.utils.hooks import collect_data_files

block_cipher = None

hidden_imports = [
    "uvicorn",
    "uvicorn.lifespan",
    "uvicorn.lifespan.on",
    "uvicorn.loops",
    "uvicorn.loops.asyncio",
    "uvicorn.protocols",
    "uvicorn.protocols.http",
    "uvicorn.protocols.http.h11_impl",
    "uvicorn.protocols.websockets",
    "uvicorn.protocols.websockets.websockets_impl",
    "uvicorn.logging",
    "fastapi",
    "starlette",
    "pydantic",
    "faster_whisper",
]

a = Analysis(
    ["whisper_entrypoint.py"],
    pathex=["."],
    binaries=[],
    # O faster-whisper carrega o detector de voz (VAD) de um arquivo do
    # pacote, `faster_whisper/assets/silero_vad_v6.onnx`. Sem ele, toda
    # transcrição da sidecar falha com NO_SUCHFILE.
    datas=collect_data_files("faster_whisper"),
    hiddenimports=hidden_imports,
    hookspath=[],
    hooksconfig={},
    runtime_hooks=[],
    excludes=[
        # Plugins de type-checking do Pydantic/Mypy nao sao usados em runtime
        # e podem quebrar a extracao onefile em ambientes Windows restritos.
        "81d243bd2c585b0f4821__mypyc",
        "mypy",
        "pydantic.mypy",
        "pydantic.v1.mypy",
    ],
    win_no_prefer_redirects=False,
    win_private_assemblies=False,
    cipher=block_cipher,
    noarchive=False,
)

pyz = PYZ(a.pure, a.zipped_data, cipher=block_cipher)

exe = EXE(
    pyz,
    a.scripts,
    a.binaries,
    a.zipfiles,
    a.datas,
    [],
    name="reminder-whisper",
    debug=False,
    bootloader_ignore_signals=False,
    strip=False,
    upx=False,
    upx_exclude=[],
    runtime_tmpdir=None,
    console=False,
    disable_windowed_traceback=False,
    target_arch=None,
    codesign_identity=None,
    entitlements_file=None,
)
