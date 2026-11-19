"""Entrada automática na sincronização (sem QR code): o celular pede pela
rede, o app desktop aprova pela própria máquina e a chave cifrada sai uma vez.

O TestClient se apresenta como "testclient": por padrão conta como um
aparelho da rede; a fixture `local` o trata como a própria máquina.
"""

import base64

import pytest
from fastapi.testclient import TestClient

import main
import security
from join_requests import JoinRequests, MAX_PENDING, PENDING_TTL_SEC
from middleware.rate_limit import SlidingWindowRateLimiter
from routers import sync as sync_router

PHONE_KEY = base64.b64encode(bytes(range(32))).decode()
DESKTOP_KEY = base64.b64encode(bytes(range(32, 64))).decode()
SEALED = "v1.AAAAAAAAAAAAAAAA.c2VsYWRv"


@pytest.fixture(autouse=True)
def fresh_requests(monkeypatch):
    monkeypatch.setattr(sync_router, "_join_requests", JoinRequests())
    monkeypatch.setattr(sync_router, "_join_limiter", SlidingWindowRateLimiter(limit=1000, window_sec=60))


@pytest.fixture
def client():
    return TestClient(main.app)


@pytest.fixture
def local(monkeypatch):
    monkeypatch.setattr(security, "LOOPBACK_HOSTS", security.LOOPBACK_HOSTS | {"testclient"})


def ask(client, device_id="phone-1", public_key=PHONE_KEY):
    response = client.post("/api/sync/join", json={"deviceId": device_id, "deviceName": "Pixel", "publicKey": public_key})
    assert response.status_code == 200, response.text
    return response.json()["requestId"]


def test_aparelho_da_rede_pede_e_espera(client):
    request_id = ask(client)
    assert len(request_id) == 32
    assert client.get(f"/api/sync/join/{request_id}").json() == {"status": "pending"}


def test_rede_nao_lista_nem_aprova(client):
    request_id = ask(client)
    assert client.get("/api/sync/join-requests").status_code == 403
    response = client.post(
        f"/api/sync/join-requests/{request_id}/approve",
        json={"desktopPublicKey": DESKTOP_KEY, "sealed": SEALED},
    )
    assert response.status_code == 403
    assert client.post(f"/api/sync/join-requests/{request_id}/deny").status_code == 403


def test_desktop_aprova_e_a_chave_sai_uma_vez(client, local):
    request_id = ask(client)
    pending = client.get("/api/sync/join-requests").json()["requests"]
    assert [(item["id"], item["deviceName"], item["publicKey"]) for item in pending] == [(request_id, "Pixel", PHONE_KEY)]

    approved = client.post(
        f"/api/sync/join-requests/{request_id}/approve",
        json={"desktopPublicKey": DESKTOP_KEY, "sealed": SEALED},
    )
    assert approved.status_code == 200
    assert client.get("/api/sync/join-requests").json()["requests"] == []

    first = client.get(f"/api/sync/join/{request_id}").json()
    assert first == {"status": "approved", "desktopPublicKey": DESKTOP_KEY, "sealed": SEALED}
    assert client.get(f"/api/sync/join/{request_id}").status_code == 404


def test_desktop_recusa(client, local):
    request_id = ask(client)
    assert client.post(f"/api/sync/join-requests/{request_id}/deny").status_code == 200
    assert client.get(f"/api/sync/join/{request_id}").json() == {"status": "denied"}


def test_mesmo_aparelho_pedindo_de_novo_substitui_o_pedido(client, local):
    first = ask(client)
    second = ask(client)
    assert first != second
    assert [item["id"] for item in client.get("/api/sync/join-requests").json()["requests"]] == [second]
    assert client.get(f"/api/sync/join/{first}").status_code == 404


def test_validacao_da_chave_publica(client):
    response = client.post("/api/sync/join", json={"deviceId": "x", "publicKey": "curta"})
    assert response.status_code == 422
    assert client.get("/api/sync/join/nao-e-um-id").status_code == 422


def test_limite_de_pedidos_pendentes(client):
    for index in range(MAX_PENDING):
        ask(client, device_id=f"phone-{index}")
    response = client.post("/api/sync/join", json={"deviceId": "um-a-mais", "publicKey": PHONE_KEY})
    assert response.status_code == 429


def test_limite_por_ip(client, monkeypatch):
    monkeypatch.setattr(sync_router, "_join_limiter", SlidingWindowRateLimiter(limit=2, window_sec=60))
    ask(client, device_id="a")
    ask(client, device_id="b")
    response = client.post("/api/sync/join", json={"deviceId": "c", "publicKey": PHONE_KEY})
    assert response.status_code == 429


def test_pedido_expira():
    now = [1000.0]
    requests = JoinRequests(clock=lambda: now[0])
    item = requests.create("phone", "Pixel", PHONE_KEY)
    now[0] += PENDING_TTL_SEC + 1
    assert requests.poll(item.id) is None
    assert requests.pending() == []


def test_desparear_esquece_os_pedidos(client, local, tmp_path, monkeypatch):
    from sync_store import SyncStore

    monkeypatch.setattr(sync_router, "_store", SyncStore(tmp_path / "sync.db"))
    request_id = ask(client)
    assert client.post("/api/sync/unpair").status_code == 200
    assert client.get(f"/api/sync/join/{request_id}").status_code == 404


def test_health_check_anuncia_o_protocolo(client):
    body = client.get("/").json()
    assert body["service"] == "Reminder Local Server"
    assert body["syncProtocol"] == 1
