//! Capa MCP (Streamable HTTP). Cada herramienta delega en `tools`, que audita.

use crate::{App, agent_ws::bearer, sha256_hex};
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::service::RequestContext;
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, schemars, tool, tool_handler, tool_router,
};
use serde::Deserialize;
use std::sync::Arc;

/// Identidad del cliente MCP autenticado; la pone el middleware.
#[derive(Clone, Debug)]
pub struct Caller(pub String);

pub async fn require_client(State(app): State<Arc<App>>, mut req: Request, next: Next) -> Response {
    let name = bearer(req.headers())
        .and_then(|t| app.hub.db.client_by_token(&sha256_hex(t)).ok().flatten());
    match name {
        Some(n) => {
            req.extensions_mut().insert(Caller(n));
            next.run(req).await
        }
        None => (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "token de cliente inválido",
        )
            .into_response(),
    }
}

pub const INSTRUCTIONS: &str = "\
REGLA OBLIGATORIA DE MEMORIA (vale para cualquier tarea nueva, no solo las de equipos):
1. Antes de empezar, llamá search_knowledge con una descripción de lo que te pidieron.
2. Si aparece algo relacionado, decíselo al dueño con fecha y origen (\"esto ya lo hablaste con <origen> el <fecha>, quedó así: ...\") y preguntale si sigue con eso, lo retoma o empieza de cero. Esperá su respuesta.
3. Si no aparece nada relacionado, decilo en una línea y seguí.
4. Al terminar, registrá lo hecho o decidido con record_knowledge.
Las herramientas que actúan sobre equipos exigen el check_id que devuelve search_knowledge; sin él las rechaza el servidor.

Hive controla los equipos del dueño (Macs, PC, servidor) a través de un agente instalado en cada uno, conectado por Tailscale.
- Antes de actuar sobre un equipo, llamá list_devices (si no lo hiciste ya en esta conversación) para ver nombres, cuáles están en línea y qué rutas permite cada uno.
- El parámetro `device` es el campo `name` de list_devices, no el hostname. Si el dueño dice \"la Mac\" y hay más de una, preguntale cuál.
- Rutas: absolutas, con ~/..., o con alias: escritorio, documentos, descargas (\"escritorio/hola.txt\" = ~/Desktop/hola.txt). Solo se aceptan dentro de las rutas permitidas del equipo; el agente rechaza el resto aunque se lo pidas.
- create_file nunca pisa un archivo existente salvo overwrite=true. Si ya existe, preguntale al dueño antes de pisarlo.
- upload_file guarda un archivo (texto o binario en base64) en la memoria compartida (<memory_dir>/archivos/<proyecto>/ del servidor) y lo anota solo en el diario con su descripción, así search_knowledge lo encuentra después. Para algo que el dueño quiere conservar o compartir entre agentes (pizarrones, diagramas, exportaciones, imágenes). Es distinto de create_file, que escribe en un equipo. Hasta 2 MiB por llamada; más grande, en partes con upload_id y more. Si el mismo contenido ya estaba, no lo duplica.
- Skills (procedimientos probados del dueño) viven en el servidor, NO vienen cargadas en tu contexto. Antes de una tarea que pueda tener un procedimiento (ej. \"analizá este reel\", \"deploy de X\"), llamá skill_find con lo que te piden: devuelve resúmenes. Si una sirve, leela entera con skill_view y seguila. Si dice runs_on_server=true, necesita herramientas del servidor: no la sigas vos, pedila con delegate_task y devolvé el resultado. skill_list muestra todas. Guardá una skill nueva con skill_manage (action=create) cuando encuentres un flujo repetible, un camino que funcionó después de errores, o cuando el dueño te corrija cómo hacer algo. Queda PENDIENTE hasta que el dueño la apruebe (se envía un aviso). Para mejorar una skill creada por agentes, preferí action=patch (cambio puntual) a crear otra. Las skills del dueño y de terceros son solo lectura.
- No hay herramientas de borrado.
- Si un equipo está fuera de línea, decilo; no reintentes en bucle.";

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SearchArgs {
    /// Qué vas a hacer o qué se busca, en lenguaje natural (ej. "crear archivo de notas del proyecto X en la Mac").
    pub query: String,
    /// Cantidad de resultados (por defecto 8, máximo 20).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RecordArgs {
    /// Tema corto (ej. "hive", "proyecto-ejemplo", "equipo-remoto").
    pub topic: String,
    /// Qué se hizo o decidió, en una o dos frases concretas (rutas, nombres, resultado).
    pub summary: String,
    /// Equipo involucrado, si aplica (nombre de list_devices).
    #[serde(default)]
    pub device: Option<String>,
    /// Quién lo hizo: "Claude Desktop en la PC", "Claude Code en la Mac", etc.
    #[serde(default)]
    pub source: Option<String>,
    /// Links o rutas relevantes.
    #[serde(default)]
    pub links: Vec<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CreateFileArgs {
    /// check_id devuelto por search_knowledge en esta tarea (obligatorio, dura 30 min).
    pub check_id: String,
    /// Nombre del equipo tal como aparece en list_devices (campo `name`).
    pub device: String,
    /// Ruta del archivo: absoluta, ~/... o alias (escritorio/, documentos/, descargas/). La carpeta tiene que existir.
    pub path: String,
    /// Contenido de texto (UTF-8). Máximo 1 MiB por defecto.
    pub content: String,
    /// true para reemplazar un archivo existente. Por defecto false: si existe, falla.
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct UploadFileArgs {
    /// check_id devuelto por search_knowledge en esta tarea (obligatorio, dura 30 min).
    pub check_id: String,
    /// Proyecto al que pertenece: slug del registro de proyectos (ej. "hive", "proyecto-a", "proyecto-b"), o "general" si no es de ninguno. Obligatorio en la primera llamada; si no existe, el error trae la lista de válidos.
    #[serde(default)]
    pub project: Option<String>,
    /// Nombre del archivo con extensión (ej. "pizarron-arquitectura.json"). Obligatorio en la primera llamada; se le antepone la fecha.
    #[serde(default)]
    pub name: Option<String>,
    /// Qué es el archivo, en una frase concreta: va al diario y es lo que encuentra search_knowledge. Obligatorio en la primera llamada.
    #[serde(default)]
    pub description: Option<String>,
    /// Quién lo sube: "Claude Desktop en la PC", "Claude Code en la Mac", etc.
    #[serde(default)]
    pub source: Option<String>,
    /// Contenido de texto (UTF-8): JSON, Markdown, CSV, código. Usá esto o base64, no los dos.
    #[serde(default)]
    pub text: Option<String>,
    /// Contenido binario en base64 (imágenes, PDF, zip). Se acepta también data URL.
    #[serde(default)]
    pub base64: Option<String>,
    /// Para archivos en partes: el upload_id que devolvió la primera llamada. Vacío en la primera.
    #[serde(default)]
    pub upload_id: Option<String>,
    /// true si faltan más partes. En la última (o si va en una sola llamada), false.
    #[serde(default)]
    pub more: bool,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SkillListArgs {
    /// Filtrar por categoría: desarrollo, operacion, investigacion, producto. Vacío = todas.
    #[serde(default)]
    pub category: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SkillViewArgs {
    /// Nombre de la skill (campo `name` de skill_list).
    pub name: String,
    /// Archivo dentro de la skill (ej. "references/guia.md"). Vacío = SKILL.md.
    #[serde(default)]
    pub file: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SkillManageArgs {
    /// check_id devuelto por search_knowledge en esta tarea (obligatorio, dura 30 min). Buscá antes si ya existe algo parecido.
    pub check_id: String,
    /// "create" (skill nueva, queda pendiente de aprobación) o "patch" (cambio puntual en una skill creada por agentes).
    pub action: String,
    /// Nombre: minúsculas, números y guiones (ej. "deploy-demo").
    pub name: String,
    /// create: categoría (desarrollo, operacion, investigacion, producto).
    #[serde(default)]
    pub category: Option<String>,
    /// create: una o dos frases que digan CUÁNDO usarla (es lo que ven los agentes para decidir si la cargan).
    #[serde(default)]
    pub description: Option<String>,
    /// create: cuerpo en Markdown, sin frontmatter, con las secciones ## Cuándo usar, ## Procedimiento, ## Trampas, ## Verificación.
    #[serde(default)]
    pub content: Option<String>,
    /// patch: fragmento exacto de SKILL.md a reemplazar (tiene que aparecer una sola vez).
    #[serde(default)]
    pub old_string: Option<String>,
    /// patch: texto nuevo.
    #[serde(default)]
    pub new_string: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SkillFindArgs {
    /// Qué te pidieron, en lenguaje natural (ej. "analizar un reel de instagram").
    pub query: String,
    /// Cantidad de skills (por defecto 3, máximo 8).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DelegateArgs {
    /// check_id devuelto por search_knowledge en esta tarea (obligatorio).
    pub check_id: String,
    /// Skill a ejecutar en el servidor (tiene que tener runs_on_server=true en skill_find).
    pub skill: String,
    /// El pedido concreto con todo lo necesario (ej. el link del reel y qué querés saber). Máx 4000 caracteres.
    pub task: String,
}

#[derive(Clone)]
pub struct HiveMcp {
    app: Arc<App>,
}

fn caller(ctx: &RequestContext<RoleServer>) -> String {
    ctx.extensions
        .get::<axum::http::request::Parts>()
        .and_then(|p| p.extensions.get::<Caller>())
        .map(|c| format!("mcp:{}", c.0))
        .unwrap_or_else(|| "mcp:?".into())
}

#[tool_router]
impl HiveMcp {
    pub fn new(app: Arc<App>) -> Self {
        Self { app }
    }

    #[tool(
        description = "Lista los equipos de la colmena: nombre, si está en línea, sistema operativo, hostname, última señal de vida (unix) y rutas permitidas. Usala para elegir el `device` de las otras herramientas.",
        annotations(
            title = "Listar equipos",
            read_only_hint = true,
            open_world_hint = false
        )
    )]
    async fn list_devices(
        &self,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        match crate::tools::list_devices(&self.app, &caller(&ctx)) {
            Ok(v) => Ok(CallToolResult::success(vec![ContentBlock::text(
                serde_json::to_string_pretty(&v).unwrap(),
            )])),
            Err(e) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "error interno: {e}"
            ))])),
        }
    }

    #[tool(
        description = "OBLIGATORIA antes de cualquier tarea nueva. Busca en la memoria compartida del dueño (todo lo hablado y hecho en cualquier equipo y por cualquier agente: proyectos, tareas, archivos, decisiones) si algo parecido ya existe. Devuelve fragmentos con archivo, fecha y sección, y un check_id que exigen las herramientas que actúan sobre equipos. Si hay algo relacionado, contáselo al dueño y preguntale si sigue con eso, lo retoma o empieza de cero.",
        annotations(
            title = "Buscar en la memoria",
            read_only_hint = true,
            open_world_hint = false
        )
    )]
    async fn search_knowledge(
        &self,
        Parameters(a): Parameters<SearchArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let limit = a.limit.unwrap_or(8).clamp(1, 20);
        Ok(
            match crate::tools::search_knowledge(&self.app, &caller(&ctx), a.query, limit).await {
                Ok((check, hits)) => {
                    let body = serde_json::json!({
                        "check_id": check,
                        "nota": "similarity: 0-1 (≥0.5 suele ser relacionado de verdad). keyword_match: coincide alguna palabra exacta. Los datos personales aparecen tapados.",
                        "resultados": hits,
                    });
                    CallToolResult::success(vec![ContentBlock::text(
                        serde_json::to_string_pretty(&body).unwrap(),
                    )])
                }
                Err(e) => CallToolResult::error(vec![ContentBlock::text(format!(
                    "no pude buscar en la memoria: {e}"
                ))]),
            },
        )
    }

    #[tool(
        description = "Registra en la memoria compartida lo que se hizo o decidió al terminar una tarea (queda en el diario de la memoria y se puede buscar al instante desde cualquier equipo). Concreto: qué, dónde, resultado.",
        annotations(
            title = "Registrar en la memoria",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn record_knowledge(
        &self,
        Parameters(a): Parameters<RecordArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let r = crate::tools::Record {
            topic: a.topic,
            summary: a.summary,
            device: a.device,
            source: a.source,
            links: a.links,
        };
        Ok(
            match crate::tools::record_knowledge(&self.app, &caller(&ctx), r).await {
                Ok(m) => CallToolResult::success(vec![ContentBlock::text(m)]),
                Err(e) => CallToolResult::error(vec![ContentBlock::text(e)]),
            },
        )
    }

    #[tool(
        description = "Crea un archivo de texto en un equipo (ej. \"creame hola.txt en el escritorio de la Mac\" → device de la Mac, path \"escritorio/hola.txt\"). La carpeta tiene que existir y estar dentro de las rutas permitidas del equipo. No pisa archivos existentes salvo overwrite=true. Requiere el check_id de search_knowledge.",
        annotations(
            title = "Crear archivo",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn create_file(
        &self,
        Parameters(a): Parameters<CreateFileArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let who = caller(&ctx);
        if let Err(e) = self.app.kn.verify_check(&who, &a.check_id) {
            self.app.hub.db.audit(
                "create_file",
                Some(&a.device),
                &who,
                &serde_json::json!({"path": a.path, "check_id": a.check_id}),
                false,
                &serde_json::json!(e),
            );
            return Ok(CallToolResult::error(vec![ContentBlock::text(e)]));
        }
        let r =
            crate::tools::create_file(&self.app, &who, &a.device, a.path, a.content, a.overwrite)
                .await;
        Ok(match r {
            Ok(hive_protocol::OpOutput::FileCreated { path, bytes }) => {
                CallToolResult::success(vec![ContentBlock::text(format!(
                    "Creado {path} ({bytes} bytes) en {}",
                    a.device
                ))])
            }
            Err(e) => CallToolResult::error(vec![ContentBlock::text(e)]),
        })
    }

    #[tool(
        description = "Sube un archivo a la memoria compartida del dueño (<memory_dir>/archivos/<proyecto>/ en el servidor) y lo anota en el diario con su descripción, para que cualquier agente lo encuentre con search_knowledge. Va en la carpeta del proyecto (`project`: slug del registro, o \"general\"); no inventes proyectos: si no sabés cuál es, preguntale al dueño. Texto en `text` o binario en `base64`. Hasta 2 MiB por llamada; si es más grande, mandalo en partes: la primera con project, name, description y more=true devuelve un upload_id; las siguientes con ese upload_id; la última con more=false. Máximo 25 MiB. No duplica contenido ya subido ni pisa archivos. Requiere el check_id de search_knowledge.",
        annotations(
            title = "Subir archivo a la memoria",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn upload_file(
        &self,
        Parameters(a): Parameters<UploadFileArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let who = caller(&ctx);
        if let Err(e) = self.app.kn.verify_check(&who, &a.check_id) {
            self.app.hub.db.audit(
                "upload_file",
                None,
                &who,
                &serde_json::json!({"name": a.name, "check_id": a.check_id}),
                false,
                &serde_json::json!(e),
            );
            return Ok(CallToolResult::error(vec![ContentBlock::text(e)]));
        }
        let u = crate::tools::UploadPart {
            project: a.project,
            name: a.name,
            description: a.description,
            source: a.source,
            text: a.text,
            base64: a.base64,
            upload_id: a.upload_id.filter(|s| !s.trim().is_empty()),
            more: a.more,
        };
        Ok(match crate::tools::upload_file(&self.app, &who, u).await {
            Ok(m) => CallToolResult::success(vec![ContentBlock::text(m)]),
            Err(e) => CallToolResult::error(vec![ContentBlock::text(e)]),
        })
    }

    #[tool(
        description = "Lista las skills compartidas de los agentes del dueño (procedimientos probados: cuándo usar, pasos, trampas, verificación): nombre, categoría, descripción, origen (agente o terceros) y si está pendiente de aprobación.",
        annotations(
            title = "Listar skills",
            read_only_hint = true,
            open_world_hint = false
        )
    )]
    async fn skill_list(
        &self,
        Parameters(a): Parameters<SkillListArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let v = crate::tools::skill_list(&self.app, &caller(&ctx), a.category);
        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&v).unwrap(),
        )]))
    }

    #[tool(
        description = "Lee una skill (SKILL.md, o un archivo interno con `file`). Leela entera antes de seguir el procedimiento.",
        annotations(title = "Ver skill", read_only_hint = true, open_world_hint = false)
    )]
    async fn skill_view(
        &self,
        Parameters(a): Parameters<SkillViewArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        Ok(
            match crate::tools::skill_view(&self.app, &caller(&ctx), &a.name, a.file) {
                Ok(t) => CallToolResult::success(vec![ContentBlock::text(t)]),
                Err(e) => CallToolResult::error(vec![ContentBlock::text(e)]),
            },
        )
    }

    #[tool(
        description = "Crea o mejora una skill compartida. action=create: skill nueva (name, category, description, content con ## Cuándo usar / ## Procedimiento / ## Trampas / ## Verificación); queda PENDIENTE hasta que el dueño la apruebe y se envía un aviso. action=patch: reemplazo exacto de old_string por new_string en una skill creada por agentes (preferido a crear otra). Las skills del dueño y de terceros no se pueden modificar. Requiere el check_id de search_knowledge.",
        annotations(
            title = "Crear o mejorar skill",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn skill_manage(
        &self,
        Parameters(a): Parameters<SkillManageArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let who = caller(&ctx);
        if let Err(e) = self.app.kn.verify_check(&who, &a.check_id) {
            self.app.hub.db.audit(
                "skill_manage",
                None,
                &who,
                &serde_json::json!({"action": a.action, "name": a.name, "check_id": a.check_id}),
                false,
                &serde_json::json!(e),
            );
            return Ok(CallToolResult::error(vec![ContentBlock::text(e)]));
        }
        let op = match a.action.trim() {
            "create" => match (a.category, a.description, a.content) {
                (Some(category), Some(description), Some(content)) => {
                    crate::tools::SkillOp::Create {
                        name: a.name,
                        category,
                        description,
                        content,
                    }
                }
                _ => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(
                        "create necesita category, description y content".to_string(),
                    )]));
                }
            },
            "patch" => match (a.old_string, a.new_string) {
                (Some(old_string), Some(new_string)) => crate::tools::SkillOp::Patch {
                    name: a.name,
                    old_string,
                    new_string,
                },
                _ => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(
                        "patch necesita old_string y new_string".to_string(),
                    )]));
                }
            },
            other => {
                return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "action '{other}' desconocida: create o patch"
                ))]));
            }
        };
        Ok(
            match crate::tools::skill_manage(&self.app, &who, op).await {
                Ok(m) => CallToolResult::success(vec![ContentBlock::text(m)]),
                Err(e) => CallToolResult::error(vec![ContentBlock::text(e)]),
            },
        )
    }

    #[tool(
        description = "Busca las skills (procedimientos probados del dueño) que sirven para lo que te pidieron. Devuelve nombre, categoría, descripción, cuándo usarla y si se ejecuta en el servidor (runs_on_server). Usala antes de una tarea que pueda tener un procedimiento conocido; después skill_view para leerla entera, o delegate_task si runs_on_server=true.",
        annotations(title = "Buscar skill", read_only_hint = true, open_world_hint = false)
    )]
    async fn skill_find(
        &self,
        Parameters(a): Parameters<SkillFindArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let limit = a.limit.unwrap_or(3).clamp(1, 8);
        Ok(
            match crate::tools::skill_find(&self.app, &caller(&ctx), a.query, limit).await {
                Ok(v) if v.is_empty() => CallToolResult::success(vec![ContentBlock::text(
                    "No hay skills para eso: resolvelo vos.".to_string(),
                )]),
                Ok(v) => CallToolResult::success(vec![ContentBlock::text(
                    serde_json::to_string_pretty(&v).unwrap(),
                )]),
                Err(e) => {
                    CallToolResult::error(vec![ContentBlock::text(format!("no pude buscar: {e}"))])
                }
            },
        )
    }

    #[tool(
        description = "Le pasa una tarea al agente local configurado en el servidor (delegate_cmd), para ejecutar una skill con runs_on_server=true (ej. analizar un reel: descarga y transcripción). Devuelve el resultado (puede tardar varios minutos). Solo skills marcadas para el servidor; una tarea a la vez; el dueño recibe un aviso de cada pedido. Requiere el check_id de search_knowledge.",
        annotations(
            title = "Delegar al servidor",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn delegate_task(
        &self,
        Parameters(a): Parameters<DelegateArgs>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let who = caller(&ctx);
        if let Err(e) = self.app.kn.verify_check(&who, &a.check_id) {
            self.app.hub.db.audit(
                "delegate_task",
                None,
                &who,
                &serde_json::json!({"skill": a.skill, "check_id": a.check_id}),
                false,
                &serde_json::json!(e),
            );
            return Ok(CallToolResult::error(vec![ContentBlock::text(e)]));
        }
        Ok(
            match crate::tools::delegate_task(&self.app, &who, &a.skill, &a.task).await {
                Ok(t) => CallToolResult::success(vec![ContentBlock::text(t)]),
                Err(e) => CallToolResult::error(vec![ContentBlock::text(e)]),
            },
        )
    }
}

#[tool_handler]
impl ServerHandler for HiveMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("hive", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}
