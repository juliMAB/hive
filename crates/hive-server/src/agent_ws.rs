//! Endpoint WebSocket para los agentes. Solo escucha en la IP de Tailscale.

use crate::hub::Conn;
use crate::{App, sha256_hex};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use hive_protocol::{
    AgentMsg, DEAD_AFTER_SECS, HEARTBEAT_SECS, HELLO_TIMEOUT_SECS, PROTOCOL_VERSION, ServerMsg,
    close,
};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::{info, warn};

pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::trim)
}

pub async fn upgrade(
    State(app): State<Arc<App>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(tok) = bearer(&headers) else {
        warn!(%addr, "agente sin token");
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let device = match app.hub.db.device_by_token(&sha256_hex(tok)) {
        Ok(Some(d)) => d,
        Ok(None) => {
            warn!(%addr, "token de agente desconocido");
            return StatusCode::UNAUTHORIZED.into_response();
        }
        Err(e) => {
            warn!("db: {e}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    ws.max_message_size(4 * 1024 * 1024)
        .on_upgrade(move |sock| handle(app, device, addr, sock))
}

async fn close_with(mut sock: WebSocket, code: u16, reason: &str) {
    let _ = sock
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.to_string().into(),
        })))
        .await;
}

async fn handle(app: Arc<App>, device: String, addr: SocketAddr, mut sock: WebSocket) {
    // 1) Hello
    let hello = tokio::time::timeout(Duration::from_secs(HELLO_TIMEOUT_SECS), sock.recv()).await;
    let (os, hostname, agent_version, allowed_roots) = match hello {
        Ok(Some(Ok(Message::Text(t)))) => match serde_json::from_str::<AgentMsg>(&t) {
            Ok(AgentMsg::Hello {
                protocol,
                agent_version,
                os,
                hostname,
                allowed_roots,
            }) => {
                if protocol != PROTOCOL_VERSION {
                    warn!(%device, protocol, "versión de protocolo incompatible");
                    let why = format!("servidor habla v{PROTOCOL_VERSION}, agente v{protocol}");
                    return close_with(sock, close::PROTOCOL_MISMATCH, &why).await;
                }
                (os, hostname, agent_version, allowed_roots)
            }
            _ => return close_with(sock, close::BAD_HANDSHAKE, "esperaba hello").await,
        },
        _ => return close_with(sock, close::BAD_HANDSHAKE, "esperaba hello").await,
    };

    // 2) Welcome + registro
    let welcome = ServerMsg::Welcome {
        device: device.clone(),
        server_time: crate::db::now(),
    };
    if sock
        .send(Message::Text(
            serde_json::to_string(&welcome).unwrap().into(),
        ))
        .await
        .is_err()
    {
        return;
    }
    let _ = app
        .hub
        .db
        .touch(&device, os.as_str(), &hostname, &agent_version);
    let conn_id = app.hub.next_conn_id();
    let last_seen = Arc::new(AtomicI64::new(crate::db::now()));
    let (tx, mut rx) = mpsc::channel::<ServerMsg>(64);
    let replaced = app.hub.register(
        &device,
        Conn {
            conn_id,
            tx,
            os,
            hostname: hostname.clone(),
            agent_version: agent_version.clone(),
            allowed_roots,
            connected_at: crate::db::now(),
            last_seen: last_seen.clone(),
        },
    );
    info!(%device, %addr, %hostname, %agent_version, os = os.as_str(), replaced, "agente conectado");

    // 3) Bucle
    let (mut sink, mut stream) = sock.split();
    let mut ping = tokio::time::interval(Duration::from_secs(HEARTBEAT_SECS));
    let dead = DEAD_AFTER_SECS as i64;
    let reason = loop {
        tokio::select! {
            out = rx.recv() => match out {
                Some(m) => {
                    if let Err(e) = sink.send(Message::Text(serde_json::to_string(&m).unwrap().into())).await {
                        break format!("error escribiendo: {e}");
                    }
                }
                None => {
                    let _ = sink.send(Message::Close(Some(CloseFrame { code: close::REPLACED, reason: "reemplazada por otra conexión".into() }))).await;
                    break "reemplazada por otra conexión".into();
                }
            },
            _ = ping.tick() => {
                if crate::db::now() - last_seen.load(Ordering::Relaxed) > dead {
                    break format!("{dead}s sin señal");
                }
                if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break "falló el ping".into();
                }
            }
            msg = stream.next() => {
                app.hub.mark_seen(&last_seen);
                match msg {
                    Some(Ok(Message::Text(t))) => match serde_json::from_str::<AgentMsg>(&t) {
                        Ok(AgentMsg::Response { id, result }) => app.hub.resolve(id, result),
                        Ok(AgentMsg::Hello { .. }) => warn!(%device, "hello repetido; se ignora"),
                        Err(e) => warn!(%device, "mensaje ilegible: {e}"),
                    },
                    Some(Ok(Message::Close(_))) | None => break "cerrada por el agente".into(),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => break format!("error leyendo: {e}"),
                }
            }
        }
    };
    app.hub.unregister(&device, conn_id);
    let _ = app.hub.db.seen(&device);
    info!(%device, %reason, "agente desconectado");
}
