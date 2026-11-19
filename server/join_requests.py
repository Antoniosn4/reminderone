"""Pedidos de entrada automática na sincronização (sem QR code).

O celular acha o desktop na rede e pede para entrar mandando uma chave pública
X25519 descartável. O app desktop (que guarda a chave de sincronização no cofre)
lê os pedidos pela própria máquina, cifra a chave para aquele pedido e a deixa
aqui. O celular busca uma única vez e o pedido some.

O servidor só repassa: guarda chaves públicas e um envelope que ele não
consegue abrir. Tudo em memória — um pedido vale minutos, não precisa
sobreviver a um reinício (o celular simplesmente pede de novo).
"""

from __future__ import annotations

import secrets
import time
from dataclasses import dataclass
from threading import Lock

PENDING_TTL_SEC = 10 * 60
APPROVED_TTL_SEC = 2 * 60
MAX_PENDING = 20


class TooManyRequestsError(Exception):
    """Muitos pedidos pendentes ao mesmo tempo."""


@dataclass
class JoinRequest:
    id: str
    device_id: str
    device_name: str
    public_key: str
    created_at: float
    status: str = "pending"  # pending | approved | denied
    decided_at: float | None = None
    desktop_public_key: str | None = None
    sealed: str | None = None

    def summary(self) -> dict:
        return {
            "id": self.id,
            "deviceId": self.device_id,
            "deviceName": self.device_name,
            "publicKey": self.public_key,
            "createdAt": self.created_at,
        }


class JoinRequests:
    def __init__(self, clock=time.monotonic):
        self._clock = clock
        self._lock = Lock()
        self._items: dict[str, JoinRequest] = {}

    def _expire(self) -> None:
        now = self._clock()
        for request_id, item in list(self._items.items()):
            ttl = PENDING_TTL_SEC if item.status == "pending" else APPROVED_TTL_SEC
            since = item.created_at if item.status == "pending" else (item.decided_at or item.created_at)
            if now - since > ttl:
                del self._items[request_id]

    def create(self, device_id: str, device_name: str, public_key: str) -> JoinRequest:
        with self._lock:
            self._expire()
            # O mesmo aparelho pedindo de novo substitui o pedido anterior.
            for request_id, item in list(self._items.items()):
                if item.device_id == device_id and item.status == "pending":
                    del self._items[request_id]
            if sum(1 for item in self._items.values() if item.status == "pending") >= MAX_PENDING:
                raise TooManyRequestsError()
            item = JoinRequest(
                id=secrets.token_hex(16),
                device_id=device_id,
                device_name=device_name,
                public_key=public_key,
                created_at=self._clock(),
            )
            self._items[item.id] = item
            return item

    def poll(self, request_id: str) -> dict | None:
        """O estado do pedido para o aparelho. A chave cifrada sai uma vez só."""
        with self._lock:
            self._expire()
            item = self._items.get(request_id)
            if item is None:
                return None
            if item.status == "approved":
                del self._items[request_id]
                return {
                    "status": "approved",
                    "desktopPublicKey": item.desktop_public_key,
                    "sealed": item.sealed,
                }
            if item.status == "denied":
                del self._items[request_id]
                return {"status": "denied"}
            return {"status": "pending"}

    def pending(self) -> list[dict]:
        with self._lock:
            self._expire()
            return [item.summary() for item in self._items.values() if item.status == "pending"]

    def approve(self, request_id: str, desktop_public_key: str, sealed: str) -> bool:
        with self._lock:
            self._expire()
            item = self._items.get(request_id)
            if item is None or item.status != "pending":
                return False
            item.status = "approved"
            item.decided_at = self._clock()
            item.desktop_public_key = desktop_public_key
            item.sealed = sealed
            return True

    def deny(self, request_id: str) -> bool:
        with self._lock:
            self._expire()
            item = self._items.get(request_id)
            if item is None or item.status != "pending":
                return False
            item.status = "denied"
            item.decided_at = self._clock()
            return True

    def clear(self) -> None:
        with self._lock:
            self._items.clear()
