//! Pedidos de entrada automática na sincronização, sem QR code
//! (`server/join_requests.py`).
//!
//! O celular manda uma chave pública X25519 descartável; o app desktop, pela
//! própria máquina, deixa aqui a chave de sincronização cifrada para aquele
//! pedido; o celular busca uma única vez e o pedido some. Tudo em memória.

use std::sync::Mutex;

use rand::RngCore;
use serde_json::{json, Value};

use crate::clock::{system_clock, Clock};

pub const PENDING_TTL_SEC: f64 = 10.0 * 60.0;
pub const APPROVED_TTL_SEC: f64 = 2.0 * 60.0;
pub const MAX_PENDING: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pending,
    Approved,
    Denied,
}

#[derive(Debug, Clone)]
pub struct JoinRequest {
    pub id: String,
    pub device_id: String,
    pub device_name: String,
    pub public_key: String,
    pub created_at: f64,
    pub status: Status,
    pub decided_at: Option<f64>,
    pub desktop_public_key: Option<String>,
    pub sealed: Option<String>,
}

impl JoinRequest {
    pub fn summary(&self) -> Value {
        json!({
            "id": self.id,
            "deviceId": self.device_id,
            "deviceName": self.device_name,
            "publicKey": self.public_key,
            "createdAt": self.created_at,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct TooManyRequests;

/// Lista na ordem de chegada (o `dict` do Python preserva a inserção).
pub struct JoinRequests {
    clock: Clock,
    items: Mutex<Vec<JoinRequest>>,
}

impl Default for JoinRequests {
    fn default() -> Self {
        Self::with_clock(system_clock())
    }
}

fn token_hex16() -> String {
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

impl JoinRequests {
    pub fn with_clock(clock: Clock) -> Self {
        Self { clock, items: Mutex::new(Vec::new()) }
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, Vec<JoinRequest>> {
        self.items.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn expire(&self, items: &mut Vec<JoinRequest>) {
        let now = (self.clock)();
        items.retain(|item| {
            let (ttl, since) = if item.status == Status::Pending {
                (PENDING_TTL_SEC, item.created_at)
            } else {
                (APPROVED_TTL_SEC, item.decided_at.unwrap_or(item.created_at))
            };
            now - since <= ttl
        });
    }

    pub fn create(&self, device_id: &str, device_name: &str, public_key: &str) -> Result<JoinRequest, TooManyRequests> {
        let mut items = self.locked();
        self.expire(&mut items);
        // O mesmo aparelho pedindo de novo substitui o pedido anterior.
        items.retain(|item| !(item.device_id == device_id && item.status == Status::Pending));
        if items.iter().filter(|item| item.status == Status::Pending).count() >= MAX_PENDING {
            return Err(TooManyRequests);
        }
        let item = JoinRequest {
            id: token_hex16(),
            device_id: device_id.to_string(),
            device_name: device_name.to_string(),
            public_key: public_key.to_string(),
            created_at: (self.clock)(),
            status: Status::Pending,
            decided_at: None,
            desktop_public_key: None,
            sealed: None,
        };
        items.push(item.clone());
        Ok(item)
    }

    /// O estado do pedido para o aparelho. A chave cifrada sai uma vez só.
    pub fn poll(&self, request_id: &str) -> Option<Value> {
        let mut items = self.locked();
        self.expire(&mut items);
        let index = items.iter().position(|item| item.id == request_id)?;
        match items[index].status {
            Status::Approved => {
                let item = items.remove(index);
                Some(json!({
                    "status": "approved",
                    "desktopPublicKey": item.desktop_public_key,
                    "sealed": item.sealed,
                }))
            }
            Status::Denied => {
                items.remove(index);
                Some(json!({"status": "denied"}))
            }
            Status::Pending => Some(json!({"status": "pending"})),
        }
    }

    pub fn pending(&self) -> Vec<Value> {
        let mut items = self.locked();
        self.expire(&mut items);
        items.iter().filter(|item| item.status == Status::Pending).map(JoinRequest::summary).collect()
    }

    pub fn approve(&self, request_id: &str, desktop_public_key: &str, sealed: &str) -> bool {
        let mut items = self.locked();
        self.expire(&mut items);
        let now = (self.clock)();
        match items.iter_mut().find(|item| item.id == request_id && item.status == Status::Pending) {
            Some(item) => {
                item.status = Status::Approved;
                item.decided_at = Some(now);
                item.desktop_public_key = Some(desktop_public_key.to_string());
                item.sealed = Some(sealed.to_string());
                true
            }
            None => false,
        }
    }

    pub fn deny(&self, request_id: &str) -> bool {
        let mut items = self.locked();
        self.expire(&mut items);
        let now = (self.clock)();
        match items.iter_mut().find(|item| item.id == request_id && item.status == Status::Pending) {
            Some(item) => {
                item.status = Status::Denied;
                item.decided_at = Some(now);
                true
            }
            None => false,
        }
    }

    pub fn clear(&self) {
        self.locked().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    fn fake_clock(start: u64) -> (Arc<AtomicU64>, Clock) {
        let now = Arc::new(AtomicU64::new(start));
        let reader = now.clone();
        (now, Arc::new(move || reader.load(Ordering::SeqCst) as f64))
    }

    #[test]
    fn aprovado_sai_uma_vez() {
        let requests = JoinRequests::default();
        let item = requests.create("phone", "Pixel", "pk").unwrap();
        assert_eq!(item.id.len(), 32);
        assert_eq!(requests.poll(&item.id), Some(json!({"status": "pending"})));
        assert!(requests.approve(&item.id, "dpk", "sealed"));
        assert!(requests.pending().is_empty());
        assert_eq!(
            requests.poll(&item.id),
            Some(json!({"status": "approved", "desktopPublicKey": "dpk", "sealed": "sealed"}))
        );
        assert_eq!(requests.poll(&item.id), None);
    }

    #[test]
    fn recusado() {
        let requests = JoinRequests::default();
        let item = requests.create("phone", "Pixel", "pk").unwrap();
        assert!(requests.deny(&item.id));
        assert!(!requests.approve(&item.id, "x", "y"));
        assert_eq!(requests.poll(&item.id), Some(json!({"status": "denied"})));
    }

    #[test]
    fn mesmo_aparelho_substitui_o_pedido() {
        let requests = JoinRequests::default();
        let first = requests.create("phone", "Pixel", "pk").unwrap();
        let second = requests.create("phone", "Pixel", "pk").unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(requests.poll(&first.id), None);
        assert_eq!(requests.pending().len(), 1);
    }

    #[test]
    fn limite_de_pendentes() {
        let requests = JoinRequests::default();
        for index in 0..MAX_PENDING {
            requests.create(&format!("phone-{index}"), "", "pk").unwrap();
        }
        assert_eq!(requests.create("mais-um", "", "pk").unwrap_err(), TooManyRequests);
    }

    #[test]
    fn pedido_expira() {
        let (now, clock) = fake_clock(1000);
        let requests = JoinRequests::with_clock(clock);
        let item = requests.create("phone", "Pixel", "pk").unwrap();
        now.store(1000 + PENDING_TTL_SEC as u64 + 1, Ordering::SeqCst);
        assert_eq!(requests.poll(&item.id), None);
        assert!(requests.pending().is_empty());
    }

    #[test]
    fn aprovado_expira_em_dois_minutos() {
        let (now, clock) = fake_clock(1000);
        let requests = JoinRequests::with_clock(clock);
        let item = requests.create("phone", "Pixel", "pk").unwrap();
        now.store(1500, Ordering::SeqCst);
        assert!(requests.approve(&item.id, "d", "s"));
        now.store(1500 + APPROVED_TTL_SEC as u64 + 1, Ordering::SeqCst);
        assert_eq!(requests.poll(&item.id), None);
    }
}
