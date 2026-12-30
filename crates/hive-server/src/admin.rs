//! API HTTP local (127.0.0.1) para probar sin MCP. En la fase 3 la capa MCP
//! se monta en este mismo listener y usa las mismas funciones de `tools`.

use crate::{App, agent_ws::bearer, sha256_hex};
use axum::Json;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

pub async fn require_admin(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    match bearer(req.headers()) {
        Some(t) if sha256_hex(t) == app.admin_token_sha256 => next.run(req).await,
        _ => StatusCode::UNAUTHORIZED.into_response(),
    }
}

pub async fn list_devices(State(app): State<Arc<App>>) -> Response {
    match crate::tools::list_devices(&app, "admin-http") {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
pub struct CreateFileBody {
    path: String,
    content: String,
    #[serde(default)]
    overwrite: bool,
}

pub async fn create_file(
    State(app): State<Arc<App>>,
    Path(device): Path<String>,
    Json(b): Json<CreateFileBody>,
) -> Response {
    match crate::tools::create_file(&app, "admin-http", &device, b.path, b.content, b.overwrite)
        .await
    {
        Ok(out) => Json(json!({"ok": true, "result": out})).into_response(),
        Err(e) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"ok": false, "error": e})),
        )
            .into_response(),
    }
}

// ---------------------------------------------------------------- altas y bajas
// Las usa el panel local (/colmena) a través de su proxy. Solo loopback + token admin.

fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 40
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[derive(Deserialize)]
pub struct NameBody {
    name: String,
    /// true para rotar el token de uno que ya existe. Sin esto, si existe da 409.
    #[serde(default)]
    rotate: bool,
}

fn bad(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({"ok": false, "error": msg.into()}))).into_response()
}

async fn add(app: Arc<App>, table: crate::db::Table, b: NameBody) -> Response {
    let (kind, tool) = match table {
        crate::db::Table::Devices => ("equipo", "add_device"),
        crate::db::Table::Clients => ("cliente", "add_client"),
    };
    let name = b.name.trim().to_string();
    if !valid_name(&name) {
        return bad(
            StatusCode::BAD_REQUEST,
            "Nombre: solo letras, números, '-' y '_' (máx. 40).",
        );
    }
    match app.hub.db.exists(table, &name) {
        Ok(true) if !b.rotate => {
            return bad(
                StatusCode::CONFLICT,
                format!(
                    "Ya existe un {kind} '{name}'. Marcá «rotar token» si querés reemplazar su token (el viejo deja de andar)."
                ),
            );
        }
        Err(e) => return bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        _ => {}
    }
    let tok = crate::new_token();
    let h = sha256_hex(&tok);
    let r = match table {
        crate::db::Table::Devices => app.hub.db.add_device(&name, &h),
        crate::db::Table::Clients => app.hub.db.add_client(&name, &h),
    };
    // Nunca el token en la auditoría: solo el prefijo del hash.
    let params = json!({"name": name, "rotate": b.rotate});
    match r {
        Ok(()) => {
            app.hub.db.audit(
                tool,
                None,
                "panel",
                &params,
                true,
                &json!({"token_sha256_12": &h[..12]}),
            );
            Json(json!({"ok": true, "name": name, "token": tok})).into_response()
        }
        Err(e) => {
            app.hub
                .db
                .audit(tool, None, "panel", &params, false, &json!(e.to_string()));
            bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
        }
    }
}

async fn remove(app: Arc<App>, table: crate::db::Table, name: String) -> Response {
    let tool = match table {
        crate::db::Table::Devices => "remove_device",
        crate::db::Table::Clients => "remove_client",
    };
    let r = app.hub.db.remove(table, &name);
    let ok = matches!(r, Ok(true));
    if ok && matches!(table, crate::db::Table::Devices) {
        app.hub.kick(&name);
    }
    app.hub.db.audit(
        tool,
        None,
        "panel",
        &json!({"name": name}),
        ok,
        &json!(r.as_ref().map_err(|e| e.to_string()).ok()),
    );
    match r {
        Ok(true) => Json(json!({"ok": true})).into_response(),
        Ok(false) => bad(StatusCode::NOT_FOUND, format!("No existe '{name}'.")),
        Err(e) => bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub async fn add_device(State(app): State<Arc<App>>, Json(b): Json<NameBody>) -> Response {
    add(app, crate::db::Table::Devices, b).await
}
pub async fn add_client(State(app): State<Arc<App>>, Json(b): Json<NameBody>) -> Response {
    add(app, crate::db::Table::Clients, b).await
}
pub async fn remove_device(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    remove(app, crate::db::Table::Devices, name).await
}
pub async fn remove_client(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    remove(app, crate::db::Table::Clients, name).await
}
pub async fn list_clients(State(app): State<Arc<App>>) -> Response {
    match app.hub.db.clients_detail() {
        Ok(v) => Json(
            v.into_iter()
                .map(|(n, t)| json!({"name": n, "created_at": t}))
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(e) => bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

// ---------------------------------------------------------------- búsqueda local
// GET /v1/search?q=...&limit=N — búsqueda local para clientes del host.
// Solo loopback, sin token: devuelve lo mismo que cualquier proceso local
// ya puede leer del directorio de memoria, con los datos personales tapados. No emite check_id.

#[derive(Deserialize)]
pub struct SearchQuery {
    q: String,
    #[serde(default)]
    limit: Option<usize>,
}

pub async fn local_search(
    State(app): State<Arc<App>>,
    axum::extract::Query(sq): axum::extract::Query<SearchQuery>,
) -> Response {
    let limit = sq.limit.unwrap_or(5).clamp(1, 20);
    let q = sq.q.clone();
    let a = app.clone();
    let r = tokio::task::spawn_blocking(move || a.kn.search(&q, limit)).await;
    match r {
        Ok(Ok(hits)) => {
            app.hub.db.audit(
                "local_search",
                None,
                "local-search",
                &json!({"query": sq.q, "limit": limit}),
                true,
                &json!({"hits": hits.len()}),
            );
            Json(json!({"ok": true, "results": hits})).into_response()
        }
        Ok(Err(e)) => bad(StatusCode::SERVICE_UNAVAILABLE, format!("{e:#}")),
        Err(e) => bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
