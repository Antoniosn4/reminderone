"""Ajudante de transcrição do servidor nativo: health check e o IP do cliente
original repassado pelo servidor Rust (o limite de 10/min continua por aparelho).

O TestClient se apresenta como "testclient"; a fixture `local` o trata como a
própria máquina (de onde o servidor Rust fala com o ajudante)."""

import pytest
from fastapi.testclient import TestClient

import security
import whisper_app
from middleware.rate_limit import SlidingWindowRateLimiter
from routers import whisper

PNG = {"file": ("foto.png", b"0" * 10, "image/png")}


@pytest.fixture(autouse=True)
def limite_de_um(monkeypatch):
    monkeypatch.setattr(whisper, "_whisper_limiter", SlidingWindowRateLimiter(limit=1, window_sec=60))


@pytest.fixture
def client():
    return TestClient(whisper_app.app)


@pytest.fixture
def local(monkeypatch):
    monkeypatch.setattr(security, "LOOPBACK_HOSTS", security.LOOPBACK_HOSTS | {"testclient"})


def test_health_check(client):
    assert client.get("/").json() == {"status": "ok", "service": "Reminder Whisper Helper"}


def test_sem_documentacao(client):
    assert client.get("/docs").status_code == 404
    assert client.get("/openapi.json").status_code == 404


def test_limite_conta_por_aparelho_de_origem(client, local):
    # O primeiro pedido de cada aparelho passa do limite e cai no tipo de arquivo (415).
    assert client.post("/api/whisper", files=PNG, headers={"X-Reminder-Client": "192.168.1.10"}).status_code == 415
    assert client.post("/api/whisper", files=PNG, headers={"X-Reminder-Client": "192.168.1.11"}).status_code == 415
    # O segundo do mesmo aparelho estoura o limite.
    assert client.post("/api/whisper", files=PNG, headers={"X-Reminder-Client": "192.168.1.10"}).status_code == 429


def test_header_ignorado_fora_do_loopback(client):
    assert client.post("/api/whisper", files=PNG, headers={"X-Reminder-Client": "a"}).status_code == 415
    # O header não troca o cliente: o segundo pedido conta para o mesmo IP e estoura.
    assert client.post("/api/whisper", files=PNG, headers={"X-Reminder-Client": "b"}).status_code == 429
