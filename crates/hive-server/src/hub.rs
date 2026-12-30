//! Registro en memoria de agentes conectados y pedidos en vuelo.

use crate::db::{Db, now};
use hive_protocol::{Op, OpResult, Os, ServerMsg};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

pub struct Conn {
    pub conn_id: u64,
    pub tx: mpsc::Sender<ServerMsg>,
    pub os: Os,
    pub hostname: String,
    pub agent_version: String,
    pub allowed_roots: Vec<String>,
    pub connected_at: i64,
    pub last_seen: Arc<AtomicI64>,
}

pub struct Hub {
    pub db: Db,
    conns: Mutex<HashMap<String, Conn>>,
    pending: Mutex<HashMap<Uuid, (String, oneshot::Sender<OpResult>)>>,
    next_conn: AtomicU64,
}

#[derive(Debug)]
pub enum CallError {
    Unknown(String),
    Offline(String),
    Timeout(String),
    Disconnected(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Unknown(d) => write!(f, "el equipo '{d}' no está registrado"),
            CallError::Offline(d) => write!(f, "el equipo '{d}' está fuera de línea"),
            CallError::Timeout(d) => write!(f, "'{d}' no respondió a tiempo"),
            CallError::Disconnected(d) => write!(f, "'{d}' se desconectó durante el pedido"),
        }
    }
}
impl std::error::Error for CallError {}

#[derive(Serialize)]
pub struct DeviceStatus {
    pub name: String,
    pub online: bool,
    pub os: Option<String>,
    pub hostname: Option<String>,
    pub agent_version: Option<String>,
    pub last_seen: Option<i64>,
    pub connected_since: Option<i64>,
    pub allowed_roots: Vec<String>,
}

impl Hub {
    pub fn new(db: Db) -> Self {
        Hub {
            db,
            conns: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            next_conn: AtomicU64::new(1),
        }
    }

    pub fn next_conn_id(&self) -> u64 {
        self.next_conn.fetch_add(1, Ordering::Relaxed)
    }

    /// Registra la conexión. Si ya había una del mismo equipo, se descarta
    /// (al soltar su `tx`, su tarea de escritura termina y cierra el socket).
    pub fn register(&self, name: &str, conn: Conn) -> bool {
        self.conns
            .lock()
            .unwrap()
            .insert(name.to_string(), conn)
            .is_some()
    }

    pub fn unregister(&self, name: &str, conn_id: u64) {
        let mut conns = self.conns.lock().unwrap();
        if conns.get(name).is_some_and(|c| c.conn_id == conn_id) {
            conns.remove(name);
            drop(conns);
            // Los pedidos en vuelo de este equipo fallan ya, no por timeout.
            self.pending.lock().unwrap().retain(|_, (d, _)| d != name);
        }
    }

    /// Corta la conexión de un equipo dado de baja (al soltar su tx, el socket se cierra).
    pub fn kick(&self, name: &str) -> bool {
        let gone = self.conns.lock().unwrap().remove(name).is_some();
        if gone {
            self.pending.lock().unwrap().retain(|_, (d, _)| d != name);
        }
        gone
    }

    pub fn resolve(&self, id: Uuid, result: OpResult) {
        if let Some((_, tx)) = self.pending.lock().unwrap().remove(&id) {
            let _ = tx.send(result);
        }
    }

    pub fn status(&self) -> anyhow::Result<Vec<DeviceStatus>> {
        let conns = self.conns.lock().unwrap();
        Ok(self
            .db
            .devices()?
            .into_iter()
            .map(|r| match conns.get(&r.name) {
                Some(c) => DeviceStatus {
                    online: true,
                    os: Some(c.os.as_str().into()),
                    hostname: Some(c.hostname.clone()),
                    agent_version: Some(c.agent_version.clone()),
                    last_seen: Some(c.last_seen.load(Ordering::Relaxed)),
                    connected_since: Some(c.connected_at),
                    allowed_roots: c.allowed_roots.clone(),
                    name: r.name,
                },
                None => DeviceStatus {
                    online: false,
                    os: r.os,
                    hostname: r.hostname,
                    agent_version: r.agent_version,
                    last_seen: r.last_seen,
                    connected_since: None,
                    allowed_roots: vec![],
                    name: r.name,
                },
            })
            .collect())
    }

    pub async fn call(
        &self,
        device: &str,
        op: Op,
        deadline: Duration,
    ) -> Result<OpResult, CallError> {
        let tx = {
            let conns = self.conns.lock().unwrap();
            match conns.get(device) {
                Some(c) => c.tx.clone(),
                None => {
                    drop(conns);
                    let known = self
                        .db
                        .devices()
                        .map(|v| v.iter().any(|d| d.name == device))
                        .unwrap_or(false);
                    return Err(if known {
                        CallError::Offline(device.into())
                    } else {
                        CallError::Unknown(device.into())
                    });
                }
            }
        };
        let id = Uuid::new_v4();
        let (otx, orx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap()
            .insert(id, (device.to_string(), otx));
        let msg = ServerMsg::Request {
            id,
            deadline_ms: deadline.as_millis() as u64,
            op,
        };
        if tx.send(msg).await.is_err() {
            self.pending.lock().unwrap().remove(&id);
            return Err(CallError::Disconnected(device.into()));
        }
        // Margen sobre el deadline del agente para que su Timeout llegue antes que el nuestro.
        let r = tokio::time::timeout(deadline + Duration::from_secs(2), orx).await;
        self.pending.lock().unwrap().remove(&id);
        match r {
            Ok(Ok(res)) => Ok(res),
            Ok(Err(_)) => Err(CallError::Disconnected(device.into())),
            Err(_) => Err(CallError::Timeout(device.into())),
        }
    }

    pub fn mark_seen(&self, last_seen: &AtomicI64) {
        last_seen.store(now(), Ordering::Relaxed);
    }
}
