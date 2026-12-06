"""Ajudante de transcrição de voz do servidor nativo (Rust).

O servidor do app (`native/reminder-server`) é em Rust; a transcrição continua
no faster-whisper, para o texto sair exatamente como antes. Este app expõe só
`POST /api/whisper` (o mesmo `routers/whisper.py`) e um health check, e o
servidor Rust o sobe na primeira transcrição, escutando apenas em 127.0.0.1.

O servidor Rust repassa o IP de quem pediu no header `X-Reminder-Client`: o
limite de 10 transcrições por minuto continua valendo por aparelho, e não
para "127.0.0.1" inteiro. O header só é aceito de conexões desta máquina.
"""

from __future__ import annotations

from dotenv import load_dotenv
from fastapi import FastAPI

from app_paths import env_file_candidates

for env_file in env_file_candidates():
    load_dotenv(dotenv_path=env_file, override=False)

from routers import whisper as whisper_router  # noqa: E402
import security  # noqa: E402

CLIENT_HEADER = b"x-reminder-client"


class TrustedClientMiddleware:
    """Troca o cliente da requisição pelo IP original informado pelo servidor Rust."""

    def __init__(self, app):
        self.app = app

    async def __call__(self, scope, receive, send):
        if scope["type"] == "http":
            client = scope.get("client")
            host = client[0] if client else ""
            if host in security.LOOPBACK_HOSTS or host.startswith("127."):
                for name, value in scope.get("headers", []):
                    if name == CLIENT_HEADER and value:
                        scope = dict(scope, client=(value.decode("latin-1"), 0))
                        break
        await self.app(scope, receive, send)


app = FastAPI(
    title="Reminder Whisper Helper",
    docs_url=None,
    redoc_url=None,
    openapi_url=None,
)
app.add_middleware(TrustedClientMiddleware)
app.include_router(whisper_router.router, prefix="/api")


@app.get("/")
async def root():
    """Health check: o servidor Rust espera esta resposta antes de repassar o áudio."""
    return {"status": "ok", "service": "Reminder Whisper Helper"}
