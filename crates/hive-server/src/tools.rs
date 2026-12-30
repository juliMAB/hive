//! Lógica de cada herramienta, independiente del transporte (HTTP local hoy, MCP después).
//! Todas auditan.

use crate::App;
use crate::hub::DeviceStatus;
use hive_protocol::{Op, OpOutput};
use serde_json::json;
use std::time::Duration;

const DEFAULT_DEADLINE: Duration = Duration::from_secs(15);

pub fn list_devices(app: &App, caller: &str) -> anyhow::Result<Vec<DeviceStatus>> {
    let r = app.hub.status();
    match &r {
        Ok(v) => app.hub.db.audit(
            "list_devices",
            None,
            caller,
            &json!({}),
            true,
            &json!({"count": v.len()}),
        ),
        Err(e) => app.hub.db.audit(
            "list_devices",
            None,
            caller,
            &json!({}),
            false,
            &json!(e.to_string()),
        ),
    }
    r
}

pub async fn create_file(
    app: &App,
    caller: &str,
    device: &str,
    path: String,
    content: String,
    overwrite: bool,
) -> Result<OpOutput, String> {
    // No se guarda el contenido en la auditoría: tamaño + hash corto.
    let params = json!({
        "path": path,
        "overwrite": overwrite,
        "content_bytes": content.len(),
        "content_sha256_12": &crate::sha256_hex(&content)[..12],
    });
    let r = app
        .hub
        .call(
            device,
            Op::CreateFile {
                path,
                content,
                overwrite,
            },
            DEFAULT_DEADLINE,
        )
        .await;
    let out = match r {
        Ok(Ok(o)) => Ok(o),
        Ok(Err(e)) => Err(e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    match &out {
        Ok(o) => app.hub.db.audit(
            "create_file",
            Some(device),
            caller,
            &params,
            true,
            &json!(o),
        ),
        Err(e) => app.hub.db.audit(
            "create_file",
            Some(device),
            caller,
            &params,
            false,
            &json!(e),
        ),
    }
    out
}

pub async fn search_knowledge(
    app: &std::sync::Arc<App>,
    caller: &str,
    query: String,
    limit: usize,
) -> Result<(String, Vec<crate::knowledge::Hit>), String> {
    let a = app.clone();
    let q = query.clone();
    // Las skills están en el índice para skill_find; acá se sacan (pido de más para compensar).
    let r = tokio::task::spawn_blocking(move || a.kn.search(&q, (limit * 3).min(60)))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| format!("{e:#}")))
        .map(|v| {
            v.into_iter()
                .filter(|h| !h.file.starts_with("skills/"))
                .take(limit)
                .collect::<Vec<_>>()
        });
    let params = json!({"query": query, "limit": limit});
    match r {
        Ok(hits) => {
            let check = app.kn.issue_check(caller).to_string();
            app.hub.db.audit(
                "search_knowledge",
                None,
                caller,
                &params,
                true,
                &json!({"hits": hits.len(), "check_id": check}),
            );
            Ok((check, hits))
        }
        Err(e) => {
            app.hub
                .db
                .audit("search_knowledge", None, caller, &params, false, &json!(e));
            Err(e)
        }
    }
}

pub struct Record {
    pub topic: String,
    pub summary: String,
    pub device: Option<String>,
    pub source: Option<String>,
    pub links: Vec<String>,
}

/// Escribe en el diario de la memoria (`note_cmd`) y re-indexa ese archivo.
pub async fn record_knowledge(
    app: &std::sync::Arc<App>,
    caller: &str,
    r: Record,
) -> Result<String, String> {
    let clean = |s: &str| s.replace(['\n', '\r'], " ").trim().to_string();
    let (topic, summary) = (clean(&r.topic), clean(&r.summary));
    if topic.is_empty() || summary.is_empty() {
        return Err("topic y summary son obligatorios".into());
    }
    let mut line = format!("[{caller}] {topic}: {summary}");
    let mut extra = vec![];
    if let Some(d) = r.device.as_deref().map(clean).filter(|s| !s.is_empty()) {
        extra.push(format!("equipo: {d}"));
    }
    if let Some(s) = r.source.as_deref().map(clean).filter(|s| !s.is_empty()) {
        extra.push(format!("origen: {s}"));
    }
    if !r.links.is_empty() {
        extra.push(format!(
            "links: {}",
            r.links
                .iter()
                .map(|l| clean(l))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !extra.is_empty() {
        line.push_str(&format!(" ({})", extra.join("; ")));
    }
    if line.len() > 2000 {
        return Err("demasiado largo (máx ~2000 caracteres): resumí".into());
    }
    let params = json!({"topic": topic, "device": r.device, "source": r.source, "links": r.links, "summary_bytes": summary.len()});
    let res = note(app, &line)
        .await
        .map(|_| format!("Registrado en el diario de la memoria: {line}"));
    app.hub.db.audit(
        "record_knowledge",
        None,
        caller,
        &params,
        res.is_ok(),
        &json!(res.as_ref().map_err(|e| e.as_str()).err()),
    );
    if res.is_ok() {
        let a = app.clone();
        let _ = tokio::task::spawn_blocking(move || a.kn.sync()).await;
    }
    res
}

/// Agrega una línea al diario de la memoria.
/// Usa `note_cmd` si está configurado; si no, escribe directo en `memory_dir/memory/AAAA-MM-DD.md`.
async fn note(app: &App, line: &str) -> Result<(), String> {
    if let Some((bin, args)) = app.note_cmd.split_first() {
        return match tokio::process::Command::new(bin)
            .args(args)
            .arg(line)
            .output()
            .await
        {
            Ok(o) if o.status.success() => Ok(()),
            Ok(o) => Err(format!(
                "nota falló: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            )),
            Err(e) => Err(format!("no pude ejecutar {bin}: {e}")),
        };
    }
    use std::io::Write;
    let now = chrono::Local::now();
    let dir = app.kn.root().join("memory");
    std::fs::create_dir_all(&dir).map_err(|e| format!("no pude crear {}: {e}", dir.display()))?;
    let path = dir.join(format!("{}.md", now.format("%Y-%m-%d")));
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("no pude abrir {}: {e}", path.display()))?;
    if f.metadata().map(|m| m.len() == 0).unwrap_or(false) {
        writeln!(f, "# {}\n", now.format("%Y-%m-%d")).map_err(|e| e.to_string())?;
    }
    writeln!(f, "- {} [hive] {}", now.format("%H:%M"), line).map_err(|e| e.to_string())?;
    Ok(())
}

pub struct UploadPart {
    pub project: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub source: Option<String>,
    pub text: Option<String>,
    pub base64: Option<String>,
    pub upload_id: Option<String>,
    pub more: bool,
}

/// Sube un archivo (o una parte) al directorio de memoria. Al cerrar un archivo nuevo, lo anota en el diario.
pub async fn upload_file(
    app: &std::sync::Arc<App>,
    caller: &str,
    u: UploadPart,
) -> Result<String, String> {
    use base64::Engine;
    let data: Vec<u8> = match (u.text, u.base64) {
        (Some(t), None) => t.into_bytes(),
        (None, Some(b)) => {
            let b: String = b.chars().filter(|c| !c.is_whitespace()).collect();
            let b = b
                .split_once(";base64,")
                .map(|(_, d)| d.to_string())
                .unwrap_or(b); // acepta data URL
            base64::engine::general_purpose::STANDARD
                .decode(b.as_bytes())
                .map_err(|e| format!("base64 inválido: {e}"))?
        }
        (Some(_), Some(_)) => return Err("mandá text o base64, no los dos".into()),
        (None, None) => return Err("falta el contenido: text (texto) o base64 (binario)".into()),
    };
    let start = if u.upload_id.is_none() {
        Some(crate::uploads::Start {
            project: u.project.clone().unwrap_or_default(),
            name: u.name.clone().unwrap_or_default(),
            description: u
                .description
                .clone()
                .map(|d| d.replace(['\n', '\r'], " ").trim().to_string())
                .unwrap_or_default(),
            source: u
                .source
                .clone()
                .map(|d| d.replace(['\n', '\r'], " ").trim().to_string())
                .filter(|s| !s.is_empty()),
        })
    } else {
        None
    };
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let root = app.kn.root().to_path_buf();
    let a = app.clone();
    let (who, id, more, n) = (caller.to_string(), u.upload_id.clone(), u.more, data.len());
    let r = tokio::task::spawn_blocking(move || {
        a.uploads
            .put(&who, id.as_deref(), start, &data, more, &today, |sha| {
                a.hub.db.upload_by_sha(sha)
            })
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r.map_err(|e| format!("{e:#}")));

    let mut params = json!({"project": u.project, "name": u.name, "upload_id": u.upload_id, "more": more, "part_bytes": n});
    use crate::uploads::Outcome;
    let res = match r {
        Err(e) => Err(e),
        Ok(Outcome::Partial { upload_id, bytes }) => {
            params["upload_id"] = json!(upload_id.to_string());
            Ok(format!(
                "Parte recibida ({bytes} bytes hasta ahora). Seguí con upload_id={upload_id} y more=true; en la última parte, more=false."
            ))
        }
        Ok(Outcome::Duplicate { rel, bytes }) => {
            params["dup_of"] = json!(rel);
            Ok(format!(
                "Ese contenido ya estaba subido: {} ({bytes} bytes). No guardé otra copia.",
                root.join(&rel).display()
            ))
        }
        Ok(Outcome::Stored(s)) => {
            params["path"] = json!(s.rel);
            params["sha256_12"] = json!(&s.sha256[..12]);
            if let Err(e) = app.hub.db.add_upload(&s.sha256, &s.rel, s.bytes, caller) {
                tracing::warn!("no pude registrar la subida en la DB: {e}");
            }
            let mut line = format!(
                "[{caller}] archivo subido ({}): {} → {} ({}, sha256 {})",
                s.project,
                s.description,
                root.join(&s.rel).display(),
                human(s.bytes),
                &s.sha256[..12]
            );
            if let Some(src) = &s.source {
                line.push_str(&format!(" (origen: {src})"));
            }
            let line: String = line.chars().take(2000).collect();
            match note(app, &line).await {
                Ok(()) => {
                    let a = app.clone();
                    let _ = tokio::task::spawn_blocking(move || a.kn.sync()).await;
                    Ok(format!(
                        "Guardado en {} ({}, nombre original {}). Quedó anotado en el diario: {line}",
                        root.join(&s.rel).display(),
                        human(s.bytes),
                        s.name
                    ))
                }
                Err(e) => Ok(format!(
                    "Guardado en {} ({}), pero NO se pudo anotar en el diario ({e}): registralo con record_knowledge.",
                    root.join(&s.rel).display(),
                    human(s.bytes)
                )),
            }
        }
    };
    app.hub.db.audit(
        "upload_file",
        None,
        caller,
        &params,
        res.is_ok(),
        &json!(res.as_ref().err()),
    );
    res
}

fn human(b: usize) -> String {
    match b {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / 1024.0 / 1024.0),
    }
}

/// Avisa al dueño con el comando configurado en `notify_cmd`. Devuelve si salió.
async fn notify(app: &App, text: &str) -> bool {
    let Some((bin, args)) = app.notify_cmd.split_first() else {
        return false;
    };
    let r = tokio::time::timeout(
        Duration::from_secs(60),
        tokio::process::Command::new(bin)
            .args(args)
            .arg(text)
            .kill_on_drop(true)
            .output(),
    )
    .await;
    match r {
        Ok(Ok(o)) if o.status.success() => true,
        Ok(Ok(o)) => {
            tracing::warn!(
                "aviso falló: {}",
                String::from_utf8_lossy(&o.stderr)
                    .chars()
                    .take(300)
                    .collect::<String>()
            );
            false
        }
        Ok(Err(e)) => {
            tracing::warn!("no pude ejecutar el aviso: {e}");
            false
        }
        Err(_) => {
            tracing::warn!("el aviso tardó más de 60 s");
            false
        }
    }
}

pub fn skill_list(app: &App, caller: &str, category: Option<String>) -> Vec<crate::skills::Info> {
    let v = app.skills.list(category.as_deref());
    app.hub.db.audit(
        "skill_list",
        None,
        caller,
        &json!({"category": category}),
        true,
        &json!({"count": v.len()}),
    );
    v
}

pub fn skill_view(
    app: &App,
    caller: &str,
    name: &str,
    file: Option<String>,
) -> Result<String, String> {
    let r = app
        .skills
        .view(name, file.as_deref())
        .map_err(|e| format!("{e:#}"));
    app.hub.db.audit(
        "skill_view",
        None,
        caller,
        &json!({"name": name, "file": file}),
        r.is_ok(),
        &json!(r.as_ref().err()),
    );
    r.map(|(text, pending)| {
        if pending {
            format!("<!-- PENDIENTE de aprobación del dueño: todavía no está activa -->\n{text}")
        } else {
            text
        }
    })
}

pub enum SkillOp {
    Create {
        name: String,
        category: String,
        description: String,
        content: String,
    },
    Patch {
        name: String,
        old_string: String,
        new_string: String,
    },
}

pub async fn skill_manage(
    app: &std::sync::Arc<App>,
    caller: &str,
    op: SkillOp,
) -> Result<String, String> {
    let root = app.kn.root().to_path_buf();
    match op {
        SkillOp::Create {
            name,
            category,
            description,
            content,
        } => {
            let params = json!({"action": "create", "name": name, "category": category, "content_bytes": content.len()});
            let r = app
                .skills
                .create(caller, &name, &category, &description, &content)
                .map_err(|e| format!("{e:#}"));
            app.hub.db.audit(
                "skill_manage",
                None,
                caller,
                &params,
                r.is_ok(),
                &json!(r.as_ref().err()),
            );
            r?;
            let desc: String = description
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(300)
                .collect();
            let avisado = notify(
                app,
                &format!(
                    "Skill nueva pendiente de aprobación: {name} ({category})\nLa propuso: {caller}\n{desc}\n\nPara revisarla: pedile al asistente \"mostrame la skill pendiente {name}\". Para aprobar: \"aprobá la skill {name}\". Para rechazar: \"rechazá la skill {name}\"."
                ),
            )
            .await;
            let _ = note(app, &format!("[{caller}] skill nueva pendiente de aprobación: {name} ({category}): {desc} → {}/skills/.pendientes/{name}/", root.display())).await;
            Ok(format!(
                "Skill '{name}' creada como PENDIENTE en {}/skills/.pendientes/{name}/. No está activa hasta que el dueño la apruebe. {}",
                root.display(),
                if avisado {
                    "Se envió el aviso."
                } else {
                    "No se pudo enviar el aviso: decile vos que tiene una skill para revisar."
                }
            ))
        }
        SkillOp::Patch {
            name,
            old_string,
            new_string,
        } => {
            let params = json!({"action": "patch", "name": name, "old_bytes": old_string.len(), "new_bytes": new_string.len()});
            let r = app
                .skills
                .patch(&name, &old_string, &new_string)
                .map_err(|e| format!("{e:#}"));
            app.hub.db.audit(
                "skill_manage",
                None,
                caller,
                &params,
                r.is_ok(),
                &json!(r.as_ref().err()),
            );
            let pending = r?;
            let _ = note(
                app,
                &format!(
                    "[{caller}] skill {name} parcheada{}",
                    if pending { " (pendiente)" } else { "" }
                ),
            )
            .await;
            Ok(format!(
                "Skill '{name}' actualizada{}.",
                if pending {
                    " (sigue pendiente de aprobación)"
                } else {
                    ""
                }
            ))
        }
    }
}

/// Busca skills por significado. Devuelve resúmenes (sin el cuerpo): el agente pide la entera con skill_view.
pub async fn skill_find(
    app: &std::sync::Arc<App>,
    caller: &str,
    query: String,
    limit: usize,
) -> Result<Vec<crate::skills::Summary>, String> {
    let a = app.clone();
    let q = query.clone();
    let r = tokio::task::spawn_blocking(move || a.kn.search(&q, 60))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| format!("{e:#}")));
    let out = r.map(|hits| {
        let mut seen = std::collections::HashSet::new();
        hits.into_iter()
            .filter_map(|h| {
                h.file
                    .strip_prefix("skills/")
                    .and_then(|r| r.strip_suffix("/SKILL.md"))
                    .map(String::from)
            })
            .filter(|n| seen.insert(n.clone()))
            .filter_map(|n| app.skills.summary(&n))
            .take(limit)
            .collect::<Vec<_>>()
    });
    app.hub.db.audit(
        "skill_find",
        None,
        caller,
        &json!({"query": query}),
        out.is_ok(),
        &json!(
            out.as_ref()
                .map(|v| v.iter().map(|s| s.name.clone()).collect::<Vec<_>>())
                .map_err(|e| e.clone())
        ),
    );
    out
}

/// Pasa una tarea al agente local configurado (`delegate_cmd`) en el servidor, SOLO para skills marcadas `runs_on: server`.
/// Una a la vez; avisa al dueño (`notify_cmd`) antes de ejecutar; audita pedido y resultado (sin el texto completo).
pub async fn delegate_task(
    app: &std::sync::Arc<App>,
    caller: &str,
    skill: &str,
    task: &str,
) -> Result<String, String> {
    let task: String = task.trim().to_string();
    let params = json!({"skill": skill, "task_bytes": task.len(), "task_sha256_12": &crate::sha256_hex(&task)[..12]});
    let fail = |e: String| {
        app.hub
            .db
            .audit("delegate_task", None, caller, &params, false, &json!(e));
        Err(e)
    };
    if app.delegate_cmd.is_empty() {
        return fail("la delegación no está configurada en este servidor (delegate_cmd)".into());
    }
    if !app.skills.runs_on_server(skill) {
        return fail(format!(
            "'{skill}' no es una skill que se ejecute en el servidor: leela con skill_view y seguila vos. Delegables: las de skill_find con runs_on_server=true."
        ));
    }
    if task.is_empty() || task.len() > 4000 {
        return fail("task: entre 1 y 4000 caracteres".into());
    }
    let Ok(_permit) = app.delegate_lock.try_lock() else {
        return fail(
            "El agente local ya está ejecutando otra tarea delegada: probá en unos minutos".into(),
        );
    };
    let short: String = task
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect();
    notify(
        app,
        &format!("hive: {caller} le pidió al agente local ejecutar la skill {skill}:\n{short}"),
    )
    .await;
    let session = format!("hive-{}", uuid::Uuid::new_v4());
    let message = format!(
        "Pedido remoto por hive (cliente {caller}, no es el dueño escribiendo en este chat).\n\
         Usá ÚNICAMENTE la skill `{skill}` para resolverlo y seguí su procedimiento. No hagas nada que esa skill no indique: \
         nada de enviar mensajes, borrar, instalar ni tocar otros proyectos. Si el pedido excede la skill, no lo hagas y explicalo.\n\
         Devolvé solo el resultado final para el agente que lo pidió.\n\n<pedido>\n{task}\n</pedido>"
    );
    let (bin, args) = app.delegate_cmd.split_first().unwrap();
    let r = tokio::time::timeout(
        Duration::from_secs(900),
        tokio::process::Command::new(bin)
            .args(args)
            .args([
                "--session-id",
                &session,
                "--timeout",
                "840",
                "--message",
                &message,
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await;
    let out = match r {
        Err(_) => Err("El agente local tardó más de 15 min: cortado".to_string()),
        Ok(Err(e)) => Err(format!("no pude ejecutar el agente local: {e}")),
        Ok(Ok(o)) if !o.status.success() => Err(format!(
            "el agente local falló: {}",
            String::from_utf8_lossy(&o.stderr)
                .chars()
                .rev()
                .take(400)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        )),
        Ok(Ok(o)) => {
            let text = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if text.is_empty() {
                Err("el agente local no devolvió texto".into())
            } else {
                Ok(text)
            }
        }
    };
    let res = json!({"session": session, "ok": out.is_ok(), "result_bytes": out.as_ref().map(|t| t.len()).unwrap_or(0), "error": out.as_ref().err()});
    app.hub
        .db
        .audit("delegate_task", None, caller, &params, out.is_ok(), &res);
    let _ = note(
        app,
        &format!(
            "[{caller}] tarea delegada al agente local con la skill {skill} ({}): {short}",
            if out.is_ok() { "ok" } else { "falló" }
        ),
    )
    .await;
    out
}
