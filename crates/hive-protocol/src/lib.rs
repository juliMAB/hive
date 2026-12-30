//! Protocolo servidor <-> agente de la colmena.
//!
//! Transporte: WebSocket sobre Tailscale, un mensaje JSON por frame de texto.
//! El agente abre la conexión (`GET /agent` con `Authorization: Bearer <token>`),
//! manda `Hello`, el servidor contesta `Welcome` y desde ahí el servidor manda
//! `Request` y el agente responde `Response` con el mismo `id`.
//! Vida: el servidor manda Ping de WebSocket cada `HEARTBEAT_SECS`; cualquiera de
//! los dos lados da la conexión por muerta tras `DEAD_AFTER_SECS` sin tráfico.

use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

pub const PROTOCOL_VERSION: u16 = 1;
pub const HEARTBEAT_SECS: u64 = 15;
pub const DEAD_AFTER_SECS: u64 = 45;
pub const HELLO_TIMEOUT_SECS: u64 = 10;

/// Códigos de cierre de WebSocket propios (rango 4000-4999).
pub mod close {
    pub const PROTOCOL_MISMATCH: u16 = 4001;
    pub const BAD_HANDSHAKE: u16 = 4002;
    pub const REPLACED: u16 = 4003;
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Os {
    Macos,
    Windows,
    Linux,
    Other,
}

impl Os {
    pub fn current() -> Self {
        match std::env::consts::OS {
            "macos" => Os::Macos,
            "windows" => Os::Windows,
            "linux" => Os::Linux,
            _ => Os::Other,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Os::Macos => "macos",
            Os::Windows => "windows",
            Os::Linux => "linux",
            Os::Other => "other",
        }
    }
}

/// Agente -> servidor.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentMsg {
    Hello {
        protocol: u16,
        agent_version: String,
        os: Os,
        hostname: String,
        /// Solo informativo: la validación real la hace el agente.
        allowed_roots: Vec<String>,
    },
    Response {
        id: Uuid,
        result: OpResult,
    },
}

/// Servidor -> agente.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    Welcome { device: String, server_time: i64 },
    Request { id: Uuid, deadline_ms: u64, op: Op },
}

/// Operaciones que el servidor puede pedir. Versión 1: solo crear archivo.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    CreateFile {
        path: String,
        content: String,
        #[serde(default)]
        overwrite: bool,
    },
}

impl Op {
    pub fn name(&self) -> &'static str {
        match self {
            Op::CreateFile { .. } => "create_file",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OpOutput {
    FileCreated { path: String, bytes: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "error", content = "detail", rename_all = "snake_case")]
pub enum OpError {
    InvalidPath(String),
    PathNotAllowed(String),
    NotFound(String),
    AlreadyExists(String),
    TooLarge(String),
    Timeout(String),
    Io(String),
    Unsupported(String),
}

impl fmt::Display for OpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (k, d) = match self {
            OpError::InvalidPath(d) => ("ruta inválida", d),
            OpError::PathNotAllowed(d) => ("ruta no permitida", d),
            OpError::NotFound(d) => ("no existe", d),
            OpError::AlreadyExists(d) => ("ya existe", d),
            OpError::TooLarge(d) => ("demasiado grande", d),
            OpError::Timeout(d) => ("timeout", d),
            OpError::Io(d) => ("error de E/S", d),
            OpError::Unsupported(d) => ("no soportado", d),
        };
        write!(f, "{k}: {d}")
    }
}

impl std::error::Error for OpError {}

pub type OpResult = Result<OpOutput, OpError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_request() {
        let m = ServerMsg::Request {
            id: Uuid::nil(),
            deadline_ms: 1000,
            op: Op::CreateFile {
                path: "~/Desktop/a.txt".into(),
                content: "hola".into(),
                overwrite: false,
            },
        };
        let s = serde_json::to_string(&m).unwrap();
        assert!(s.contains(r#""type":"request""#) && s.contains(r#""op":"create_file""#));
        let back: ServerMsg = serde_json::from_str(&s).unwrap();
        assert!(matches!(back, ServerMsg::Request { .. }));
    }

    #[test]
    fn roundtrip_response_err() {
        let m = AgentMsg::Response {
            id: Uuid::nil(),
            result: Err(OpError::PathNotAllowed("x".into())),
        };
        let s = serde_json::to_string(&m).unwrap();
        let back: AgentMsg = serde_json::from_str(&s).unwrap();
        match back {
            AgentMsg::Response {
                result: Err(OpError::PathNotAllowed(d)),
                ..
            } => assert_eq!(d, "x"),
            _ => panic!(),
        }
    }
}
