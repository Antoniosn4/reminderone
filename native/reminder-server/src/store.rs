//! Banco da sincronização (protocolo v1, `docs/SYNC_PROTOCOL.md`), o mesmo
//! `sync.db` do `server/sync_store.py`: mesmas tabelas, mesmas chaves de `meta`
//! e as mesmas transações. Um `sync.db` criado por um servidor abre no outro.
//!
//! O servidor é "cego": guarda os envelopes cifrados como chegam, numa ordem
//! global (`seq`), e só decide qual versão de cada registro fica — a de
//! `updatedAt` mais recente (comparação de texto, ISO 8601 com milissegundos).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub const ENTITIES: [&str; 8] = [
    "project",
    "task",
    "kanban_board",
    "kanban_column",
    "kanban_card",
    "note",
    "routine",
    "profile",
];

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS records (
    entity     TEXT    NOT NULL,
    id         TEXT    NOT NULL,
    seq        INTEGER NOT NULL UNIQUE,
    updated_at TEXT    NOT NULL,
    deleted    INTEGER NOT NULL DEFAULT 0,
    payload    TEXT    NOT NULL,
    device_id  TEXT,
    PRIMARY KEY (entity, id)
);
CREATE INDEX IF NOT EXISTS idx_records_seq ON records(seq);
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

#[derive(Debug)]
pub enum StoreError {
    /// Já pareado com outra chave e o pedido não autorizou o reset.
    AlreadyPaired,
    Sql(rusqlite::Error),
    Io(std::io::Error),
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        StoreError::Sql(error)
    }
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::AlreadyPaired => write!(f, "paired_with_another_key"),
            StoreError::Sql(error) => write!(f, "sqlite: {error}"),
            StoreError::Io(error) => write!(f, "io: {error}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope {
    pub entity: String,
    pub id: String,
    pub updated_at: String,
    pub deleted: bool,
    pub payload: String,
    pub seq: Option<i64>,
}

impl Envelope {
    pub fn to_wire(&self) -> Value {
        json!({
            "entity": self.entity,
            "id": self.id,
            "updatedAt": self.updated_at,
            "deleted": self.deleted,
            "payload": self.payload,
            "seq": self.seq,
        })
    }
}

#[derive(Debug)]
pub struct PushResult {
    pub accepted: Vec<(String, String)>,
    pub rejected: Vec<Envelope>,
    pub cursor: i64,
}

#[derive(Debug)]
pub struct PullResult {
    pub store_id: String,
    pub changes: Vec<Envelope>,
    pub cursor: i64,
    pub has_more: bool,
}

/// SQLite em modo autocommit, com uma conexão só por processo, usada por uma
/// operação de cada vez (o `BEGIN IMMEDIATE` continua cobrindo outros
/// processos usando o mesmo arquivo).
///
/// O Python abria uma conexão por operação. Aqui ela é reaproveitada (abrir
/// custa mais que a consulta) e serializada: no Windows, várias conexões lendo
/// ao mesmo tempo disputam o byte de trava do SQLite e caem no busy handler,
/// que dorme em passos de ~15 ms. Cada leitura continua vendo o que outro
/// processo gravou, porque a conexão nunca fica parada dentro de transação.
pub struct SyncStore {
    path: PathBuf,
    connection: Mutex<Option<Connection>>,
}

/// A conexão do processo, emprestada com exclusividade a uma operação.
pub struct Exclusive<'a> {
    slot: std::sync::MutexGuard<'a, Option<Connection>>,
}

impl std::ops::Deref for Exclusive<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.slot.as_ref().expect("conexão aberta em connect()")
    }
}

impl Drop for Exclusive<'_> {
    fn drop(&mut self) {
        // Transação que ficou aberta (erro no meio do ROLLBACK): a próxima
        // operação abre uma conexão nova em vez de herdar a transação.
        if self.slot.as_ref().is_some_and(|db| !db.is_autocommit()) {
            *self.slot = None;
        }
    }
}

impl SyncStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(StoreError::Io)?;
        }
        let store = Self { path, connection: Mutex::new(None) };
        store.connect()?.execute_batch(SCHEMA)?;
        Ok(store)
    }

    fn connect(&self) -> Result<Exclusive<'_>, StoreError> {
        let mut slot = self.connection.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot.is_none() {
            let db = Connection::open(&self.path)?;
            // sqlite3.connect(timeout=10) do Python.
            db.busy_timeout(Duration::from_secs(10))?;
            *slot = Some(db);
        }
        Ok(Exclusive { slot })
    }

    fn get_meta(db: &Connection, key: &str) -> Result<Option<String>, StoreError> {
        let mut statement = db.prepare_cached("SELECT value FROM meta WHERE key = ?")?;
        let value = statement.query_row([key], |row| row.get::<_, String>(0)).optional()?;
        Ok(value)
    }

    fn set_meta(db: &Connection, key: &str, value: &str) -> Result<(), StoreError> {
        db.execute(
            "INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    /// `int(meta.last_seq or 0)`.
    fn cursor(db: &Connection) -> Result<i64, StoreError> {
        Ok(Self::get_meta(db, "last_seq")?
            .filter(|value| !value.is_empty())
            .and_then(|value| value.trim().parse::<i64>().ok())
            .unwrap_or(0))
    }

    pub fn auth_hash(&self) -> Result<Option<String>, StoreError> {
        let db = self.connect()?;
        Self::get_meta(&db, "auth_hash")
    }

    pub fn status(&self) -> Result<(Option<String>, i64), StoreError> {
        let db = self.connect()?;
        Ok((Self::get_meta(&db, "store_id")?, Self::cursor(&db)?))
    }

    fn transaction<T>(
        db: &Connection,
        begin: &str,
        work: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        db.execute_batch(begin)?;
        match work(db) {
            Ok(value) => {
                db.execute_batch("COMMIT")?;
                Ok(value)
            }
            Err(error) => {
                let _ = db.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    /// Registra a chave. Idempotente para a mesma chave. Trocar de chave
    /// apaga todos os registros e gera outro `storeId` — só com `reset`.
    pub fn pair(&self, auth_hash: &str, reset: bool) -> Result<String, StoreError> {
        let db = self.connect()?;
        Self::transaction(&db, "BEGIN IMMEDIATE", |db| {
            let current = Self::get_meta(db, "auth_hash")?;
            let store_id = Self::get_meta(db, "store_id")?;
            if let (Some(current), Some(store_id)) = (&current, &store_id) {
                if current == auth_hash && !store_id.is_empty() && !reset {
                    return Ok(store_id.clone());
                }
            }
            if current.as_deref().is_some_and(|current| !current.is_empty() && current != auth_hash) && !reset {
                return Err(StoreError::AlreadyPaired);
            }
            db.execute("DELETE FROM records", [])?;
            let store_id = uuid::Uuid::new_v4().simple().to_string();
            Self::set_meta(db, "auth_hash", auth_hash)?;
            Self::set_meta(db, "store_id", &store_id)?;
            Ok(store_id)
        })
    }

    pub fn unpair(&self) -> Result<(), StoreError> {
        let db = self.connect()?;
        Self::transaction(&db, "BEGIN IMMEDIATE", |db| {
            db.execute("DELETE FROM records", [])?;
            db.execute("DELETE FROM meta WHERE key IN ('auth_hash', 'store_id')", [])?;
            Ok(())
        })
    }

    pub fn push(&self, changes: &[Envelope], device_id: &str) -> Result<PushResult, StoreError> {
        let db = self.connect()?;
        Self::transaction(&db, "BEGIN IMMEDIATE", |db| {
            let mut accepted = Vec::new();
            let mut rejected = Vec::new();
            let mut last_seq = Self::cursor(db)?;
            for change in changes {
                let row = db
                    .query_row(
                        "SELECT seq, updated_at, deleted, payload FROM records WHERE entity = ? AND id = ?",
                        params![change.entity, change.id],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, i64>(2)?,
                                row.get::<_, String>(3)?,
                            ))
                        },
                    )
                    .optional()?;
                if let Some((seq, updated_at, deleted, payload)) = row {
                    if updated_at.as_str() > change.updated_at.as_str() {
                        rejected.push(Envelope {
                            entity: change.entity.clone(),
                            id: change.id.clone(),
                            updated_at,
                            deleted: deleted != 0,
                            payload,
                            seq: Some(seq),
                        });
                        continue;
                    }
                    if updated_at == change.updated_at && (deleted != 0) == change.deleted && payload == change.payload {
                        // Reenvio do mesmo estado: nada muda, nem o seq.
                        accepted.push((change.entity.clone(), change.id.clone()));
                        continue;
                    }
                }
                last_seq += 1;
                db.execute(
                    "INSERT INTO records (entity, id, seq, updated_at, deleted, payload, device_id) \
                     VALUES (?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT(entity, id) DO UPDATE SET seq = excluded.seq, \
                     updated_at = excluded.updated_at, deleted = excluded.deleted, \
                     payload = excluded.payload, device_id = excluded.device_id",
                    params![
                        change.entity,
                        change.id,
                        last_seq,
                        change.updated_at,
                        change.deleted as i64,
                        change.payload,
                        (!device_id.is_empty()).then_some(device_id),
                    ],
                )?;
                accepted.push((change.entity.clone(), change.id.clone()));
            }
            Self::set_meta(db, "last_seq", &last_seq.to_string())?;
            Ok(PushResult { accepted, rejected, cursor: last_seq })
        })
    }

    pub fn pull(&self, since: i64, limit: i64) -> Result<PullResult, StoreError> {
        let db = self.connect()?;
        // Leitura consistente: storeId, página e cursor do mesmo instante.
        Self::transaction(&db, "BEGIN", |db| {
            let store_id = Self::get_meta(db, "store_id")?.unwrap_or_default();
            let mut statement = db.prepare_cached(
                "SELECT entity, id, seq, updated_at, deleted, payload FROM records WHERE seq > ? ORDER BY seq LIMIT ?",
            )?;
            let mut changes = statement
                .query_map(params![since, limit + 1], |row| {
                    Ok(Envelope {
                        entity: row.get(0)?,
                        id: row.get(1)?,
                        seq: Some(row.get(2)?),
                        updated_at: row.get(3)?,
                        deleted: row.get::<_, i64>(4)? != 0,
                        payload: row.get(5)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let has_more = changes.len() as i64 > limit;
            changes.truncate(limit.max(0) as usize);
            let mut cursor = changes.last().and_then(|change| change.seq).unwrap_or(since.max(0));
            if !has_more {
                // Sem mais páginas, o cursor pode ir ao fim da ordem global.
                cursor = cursor.max(Self::cursor(db)?);
            }
            Ok(PullResult { store_id, changes, cursor, has_more })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T1: &str = "2026-10-11T12:00:00.000Z";
    const T2: &str = "2026-10-11T12:00:05.000Z";
    const T3: &str = "2026-10-11T12:00:09.000Z";

    fn envelope(id: &str, updated_at: &str, deleted: bool, payload: &str) -> Envelope {
        Envelope {
            entity: "task".into(),
            id: id.into(),
            updated_at: updated_at.into(),
            deleted,
            payload: payload.into(),
            seq: None,
        }
    }

    fn open() -> (tempfile::TempDir, SyncStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = SyncStore::open(dir.path().join("sync.db")).unwrap();
        (dir, store)
    }

    #[test]
    fn pareamento_idempotente_e_outra_chave_recusada() {
        let (_dir, store) = open();
        let first = store.pair("a", false).unwrap();
        assert_eq!(store.pair("a", false).unwrap(), first);
        assert!(matches!(store.pair("b", false), Err(StoreError::AlreadyPaired)));
        let reset = store.pair("b", true).unwrap();
        assert_ne!(reset, first);
        assert_eq!(reset.len(), 32);
    }

    #[test]
    fn reset_apaga_os_registros() {
        let (_dir, store) = open();
        store.pair("a", false).unwrap();
        store.push(&[envelope("t", T1, false, "p")], "d").unwrap();
        store.pair("b", true).unwrap();
        assert!(store.pull(0, 10).unwrap().changes.is_empty());
    }

    #[test]
    fn versao_antiga_volta_a_do_servidor() {
        let (_dir, store) = open();
        store.push(&[envelope("a", T2, false, "novo")], "").unwrap();
        let result = store.push(&[envelope("a", T1, false, "velho")], "").unwrap();
        assert!(result.accepted.is_empty());
        assert_eq!(result.rejected[0].payload, "novo");
        assert_eq!(result.rejected[0].seq, Some(1));
    }

    #[test]
    fn reenvio_igual_nao_muda_o_seq() {
        let (_dir, store) = open();
        store.push(&[envelope("a", T1, false, "p")], "").unwrap();
        let result = store.push(&[envelope("a", T1, false, "p")], "").unwrap();
        assert_eq!(result.accepted, vec![("task".to_string(), "a".to_string())]);
        assert_eq!(result.cursor, 1);
    }

    #[test]
    fn lapide_mais_nova_substitui() {
        let (_dir, store) = open();
        store.push(&[envelope("a", T1, false, "1")], "").unwrap();
        store.push(&[envelope("a", T2, false, "2")], "").unwrap();
        store.push(&[envelope("a", T3, true, "3")], "").unwrap();
        let page = store.pull(0, 500).unwrap();
        assert_eq!(page.changes.len(), 1);
        assert!(page.changes[0].deleted);
        assert_eq!(page.changes[0].seq, Some(3));
    }

    #[test]
    fn paginacao() {
        let (_dir, store) = open();
        let changes: Vec<_> = (0..5).map(|i| envelope(&format!("t{i}"), T1, false, "p")).collect();
        store.push(&changes, "").unwrap();
        let first = store.pull(0, 2).unwrap();
        assert!(first.has_more);
        assert_eq!(first.cursor, 2);
        let second = store.pull(first.cursor, 2).unwrap();
        let third = store.pull(second.cursor, 2).unwrap();
        assert!(!third.has_more);
        assert_eq!(third.cursor, 5);
        assert_eq!(store.pull(5, 2).unwrap().cursor, 5);
        assert_eq!(store.pull(9, 2).unwrap().cursor, 9);
    }

    #[test]
    fn conexao_reaproveitada_ve_o_que_outro_processo_gravou() {
        let (dir, writer) = open();
        let reader = SyncStore::open(dir.path().join("sync.db")).unwrap();
        writer.pair("a", false).unwrap();
        let (store_id, cursor) = reader.status().unwrap();
        assert_eq!(cursor, 0);
        writer.push(&[envelope("a", T1, false, "p")], "").unwrap();
        assert_eq!(reader.status().unwrap(), (store_id, 1));
        assert_eq!(reader.pull(0, 10).unwrap().changes.len(), 1);
        let new_id = writer.pair("b", true).unwrap();
        assert_eq!(reader.status().unwrap().0.as_deref(), Some(new_id.as_str()));
        assert_eq!(reader.auth_hash().unwrap().as_deref(), Some("b"));
    }

    #[test]
    fn desparear_apaga_chave_e_registros() {
        let (_dir, store) = open();
        store.pair("a", false).unwrap();
        store.push(&[envelope("a", T1, false, "p")], "").unwrap();
        store.unpair().unwrap();
        assert_eq!(store.auth_hash().unwrap(), None);
        assert_eq!(store.status().unwrap(), (None, 1));
    }
}
