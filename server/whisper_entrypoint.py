"""Entrypoint do ajudante de transcrição (`reminder-whisper`, PyInstaller).

O servidor Rust o inicia com `--host 127.0.0.1 --port <porta livre>` na
primeira transcrição. Em desenvolvimento ele roda direto deste arquivo, com o
Python de `server/.venv` (ver `native/reminder-server/src/whisper.rs`).
"""

import argparse
import os
import sys
from pathlib import Path

# Em builds PyInstaller sem console no Windows, stdout/stderr podem ser None.
if sys.stdout is None:
    sys.stdout = open(os.devnull, "w", encoding="utf-8")
if sys.stderr is None:
    sys.stderr = open(os.devnull, "w", encoding="utf-8")

ROOT = Path(__file__).resolve().parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

import uvicorn  # noqa: E402
from whisper_app import app  # noqa: E402


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Reminder1 whisper helper")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8001)
    return parser.parse_args()


def main() -> None:
    args = parse_args()
    uvicorn.run(app, host=args.host or "127.0.0.1", port=args.port, log_level="warning")


if __name__ == "__main__":
    main()
