mod admin;
mod agent_ws;
mod db;
mod hub;
mod knowledge;
mod mcp;
mod skills;
mod tools;
mod uploads;

use anyhow::{Context, Result};
use axum::Router;
use axum::routing::{get, post};
use clap::{Parser, Subcommand};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::info;

#[derive(Parser)]
#[command(version, about = "Servidor central de la colmena")]
struct Cli {
    /// Config (por defecto ~/.config/hive/server.toml; si no existe se usan valores por defecto)
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Arranca el servidor
    Serve,
    /// Registra un equipo (o rota su token) e imprime el token UNA vez
    AddDevice { name: String },
    /// Registra un cliente MCP (ej. cliente-ejemplo) e imprime su token UNA vez
    AddClient { name: String },
    /// Da de baja un equipo (revoca su token; si está conectado, cae en la próxima reconexión)
    RemoveDevice { name: String },
    /// Da de baja un cliente MCP (revoca su token)
    RemoveClient { name: String },
    /// Lista equipos y clientes registrados
    List,
    /// Sincroniza el índice de la memoria y muestra estadísticas
    Reindex,
    /// Busca en la memoria (para probar)
    Search {
        query: String,
        #[arg(long, default_value_t = 5)]
        limit: usize,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Config {
    /// Listener de agentes: IP de Tailscale de este host
    agent_listen: SocketAddr,
    /// Listener local: API admin de prueba + /mcp (destino futuro de cloudflared)
    admin_listen: SocketAddr,
    /// /mcp en la tailnet, para Claude Code en otros equipos. Vacío = desactivado.
    mcp_tailnet_listen: Option<SocketAddr>,
    /// Hosts aceptados en el header Host de /mcp (protección contra DNS rebinding).
    mcp_allowed_hosts: Vec<String>,
    data_dir: Option<PathBuf>,
    /// Raíz de la memoria compartida (markdown). Por defecto: <data_dir>/hive/memory, o `~/.local/share/hive/memory`.
    memory_dir: Option<PathBuf>,
    /// Endpoint de embeddings (compatible con OpenAI).
    embed_url: String,
    /// Registro de proyectos (nombres válidos para upload_file). Por defecto ~/proyectos/registro.json.
    projects_registry: Option<PathBuf>,
    /// Comando de aviso al dueño, ej. ["mi-notificador","enviar","--destino","<id>","-m"].
    /// El texto va como último argumento. Vacío = sin aviso (solo diario).
    notify_cmd: Vec<String>,
    /// Comando para delegar tareas a un agente local, ej. ["mi-agente","run","--agent","main"]. Vacío = desactivado.
    delegate_cmd: Vec<String>,
    /// Comando para anotar en el diario (se le agrega el texto como último argumento).
    /// Vacío = escribe directo en `memory_dir/memory/AAAA-MM-DD.md`.
    note_cmd: Vec<String>,
    /// Dominios de email que no se redactan al indexar la memoria (públicos). Vacío = se redactan todos.
    public_email_domains: Vec<String>,
}

impl Default for Config {
    // Placeholders de ejemplo: los listeners reales se configuran en ~/.config/hive/server.toml,
    // fuera del repo, para que el binario no compile datos privados de la infraestructura.
    fn default() -> Self {
        Config {
            agent_listen: "100.64.0.10:7411".parse().unwrap(),
            admin_listen: "127.0.0.1:7410".parse().unwrap(),
            mcp_tailnet_listen: Some("100.64.0.10:7410".parse().unwrap()),
            mcp_allowed_hosts: [
                "localhost",
                "127.0.0.1",
                "100.64.0.10",
                "hive-server",
                "hive-server.tailXXXX.ts.net",
            ]
            .map(String::from)
            .to_vec(),
            data_dir: None,
            memory_dir: None,
            embed_url: "http://127.0.0.1:8097/v1/embeddings".into(),
            projects_registry: None,
            notify_cmd: vec![],
            delegate_cmd: vec![],
            note_cmd: vec![],
            public_email_domains: vec![],
        }
    }
}

pub struct App {
    pub hub: hub::Hub,
    pub kn: knowledge::Knowledge,
    pub uploads: uploads::Uploads,
    pub skills: skills::Skills,
    /// Comando para avisarle al dueño (se le agrega el texto como último argumento). Vacío = sin aviso.
    pub notify_cmd: Vec<String>,
    /// Comando para delegar a un agente local (se agregan --session-id/--timeout/--message). Vacío = sin delegación.
    pub delegate_cmd: Vec<String>,
    /// Comando para anotar en el diario (se le agrega el texto al final). Vacío = escribe directo en el diario.
    pub note_cmd: Vec<String>,
    /// Una tarea delegada a la vez.
    pub delegate_lock: tokio::sync::Mutex<()>,
    pub admin_token_sha256: String,
}

pub fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

pub fn new_token() -> String {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("getrandom");
    hex::encode(b)
}

fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("hive")
}

/// Expande un `~` inicial al home del usuario.
fn expand_tilde(p: PathBuf) -> PathBuf {
    match p.strip_prefix("~") {
        Ok(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        Err(_) => p,
    }
}

fn write_secret(path: &Path, content: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(content.as_bytes())?;
    Ok(())
}

fn admin_token_hash(dir: &Path) -> Result<String> {
    let p = dir.join("admin.token");
    if !p.exists() {
        write_secret(&p, &new_token())?;
        info!("token admin nuevo en {}", p.display());
    }
    Ok(sha256_hex(std::fs::read_to_string(&p)?.trim()))
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cli = Cli::parse();
    let cfg_dir = config_dir();
    std::fs::create_dir_all(&cfg_dir)?;
    let cfg_path = cli.config.unwrap_or_else(|| cfg_dir.join("server.toml"));
    let cfg: Config = if cfg_path.exists() {
        toml::from_str(&std::fs::read_to_string(&cfg_path)?)
            .with_context(|| cfg_path.display().to_string())?
    } else {
        Config::default()
    };
    let data_dir = expand_tilde(cfg.data_dir.clone().unwrap_or_else(|| {
        dirs::state_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("hive")
    }));
    std::fs::create_dir_all(&data_dir)?;
    let db = db::Db::open(&data_dir.join("hive.db"))?;
    let memory = cfg.memory_dir.clone().map(expand_tilde).unwrap_or_else(|| {
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("hive")
            .join("memory")
    });
    let kn = knowledge::Knowledge::open(
        memory.clone(),
        &data_dir.join("knowledge.db"),
        cfg.embed_url.clone(),
        cfg.public_email_domains.clone(),
    )?;

    let valid = |n: &str| {
        !n.is_empty()
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    match cli.cmd {
        Cmd::AddDevice { name } => {
            anyhow::ensure!(valid(&name), "nombre: solo letras, números, '-' y '_'");
            let tok = new_token();
            db.add_device(&name, &sha256_hex(&tok))?;
            eprintln!("Equipo '{name}' registrado. Token (no se vuelve a mostrar):");
            println!("{tok}");
            Ok(())
        }
        Cmd::AddClient { name } => {
            anyhow::ensure!(valid(&name), "nombre: solo letras, números, '-' y '_'");
            let tok = new_token();
            db.add_client(&name, &sha256_hex(&tok))?;
            eprintln!("Cliente MCP '{name}' registrado. Token (no se vuelve a mostrar):");
            println!("{tok}");
            Ok(())
        }
        Cmd::RemoveDevice { name } => {
            anyhow::ensure!(
                db.remove(db::Table::Devices, &name)?,
                "no existe el equipo '{name}'"
            );
            eprintln!("equipo '{name}' dado de baja");
            Ok(())
        }
        Cmd::RemoveClient { name } => {
            anyhow::ensure!(
                db.remove(db::Table::Clients, &name)?,
                "no existe el cliente '{name}'"
            );
            eprintln!("cliente '{name}' dado de baja");
            Ok(())
        }
        Cmd::List => {
            for d in db.devices()? {
                println!(
                    "equipo   {:<20} os={:<7} última señal={}",
                    d.name,
                    d.os.unwrap_or_default(),
                    d.last_seen.unwrap_or(0)
                );
            }
            for c in db.clients()? {
                println!("cliente  {c}");
            }
            Ok(())
        }
        Cmd::Reindex => {
            let t = std::time::Instant::now();
            let st = tokio::task::spawn_blocking(move || {
                kn.sync().map(|s| (s, kn.stats(), kn.redacted_literals()))
            })
            .await??;
            eprintln!(
                "{:?} en {:.1}s · índice: {:?} (archivos, fragmentos) · valores personales exactos tapados: {}",
                st.0,
                t.elapsed().as_secs_f32(),
                st.1?,
                st.2
            );
            Ok(())
        }
        Cmd::Search { query, limit } => {
            let t = std::time::Instant::now();
            let hits = tokio::task::spawn_blocking(move || kn.search(&query, limit)).await??;
            for h in &hits {
                println!(
                    "[{:.3}{}] {}:{} {} · {}\n    {}",
                    h.similarity,
                    if h.keyword_match { " +txt" } else { "" },
                    h.file,
                    h.lines,
                    h.date.clone().unwrap_or_default(),
                    h.section,
                    h.text
                        .replace('\n', " ")
                        .chars()
                        .take(220)
                        .collect::<String>()
                );
            }
            eprintln!(
                "{} resultados en {} ms",
                hits.len(),
                t.elapsed().as_millis()
            );
            Ok(())
        }
        Cmd::Serve => {
            let registry = expand_tilde(cfg.projects_registry.clone().unwrap_or_else(|| {
                dirs::home_dir()
                    .unwrap_or_default()
                    .join("proyectos/registro.json")
            }));
            let up = uploads::Uploads::new(&memory, &data_dir, registry)?;
            let sk = skills::Skills::new(memory.join("skills"));
            serve(cfg, db, kn, up, sk, &cfg_dir).await
        }
    }
}

async fn serve(
    cfg: Config,
    db: db::Db,
    kn: knowledge::Knowledge,
    uploads: uploads::Uploads,
    skills: skills::Skills,
    cfg_dir: &Path,
) -> Result<()> {
    anyhow::ensure!(
        cfg.admin_listen.ip().is_loopback(),
        "admin_listen tiene que ser loopback"
    );
    let app = Arc::new(App {
        hub: hub::Hub::new(db),
        kn,
        uploads,
        skills,
        notify_cmd: cfg.notify_cmd.clone(),
        delegate_cmd: cfg.delegate_cmd.clone(),
        note_cmd: cfg.note_cmd.clone(),
        delegate_lock: tokio::sync::Mutex::new(()),
        admin_token_sha256: admin_token_hash(cfg_dir)?,
    });

    // Índice de la memoria: sincronización al arrancar y cada 2 minutos.
    {
        let app = app.clone();
        tokio::spawn(async move {
            loop {
                let a = app.clone();
                match tokio::task::spawn_blocking(move || a.kn.sync()).await {
                    Ok(Ok(st)) if st.changed + st.removed > 0 => info!(?st, "memoria re-indexada"),
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => tracing::warn!("no pude indexar la memoria: {e:#}"),
                    Err(e) => tracing::warn!("sync de memoria: {e}"),
                }
                tokio::time::sleep(std::time::Duration::from_secs(120)).await;
            }
        });
    }

    let mcp_service = rmcp::transport::streamable_http_server::StreamableHttpService::new(
        {
            let app = app.clone();
            move || Ok(mcp::HiveMcp::new(app.clone()))
        },
        Arc::new(
            rmcp::transport::streamable_http_server::session::local::LocalSessionManager::default(),
        ),
        rmcp::transport::streamable_http_server::StreamableHttpServerConfig::default()
            .with_allowed_hosts(cfg.mcp_allowed_hosts.clone()),
    );
    let mcp_router = Router::new().nest_service("/mcp", mcp_service).layer(
        axum::middleware::from_fn_with_state(app.clone(), mcp::require_client),
    );

    let agents = Router::new()
        .route("/agent", get(agent_ws::upgrade))
        .with_state(app.clone());
    let admin = Router::new()
        .route(
            "/v1/devices",
            get(admin::list_devices).post(admin::add_device),
        )
        .route(
            "/v1/devices/{device}",
            axum::routing::delete(admin::remove_device),
        )
        .route(
            "/v1/clients",
            get(admin::list_clients).post(admin::add_client),
        )
        .route(
            "/v1/clients/{client}",
            axum::routing::delete(admin::remove_client),
        )
        .route("/v1/devices/{device}/create_file", post(admin::create_file))
        .layer(axum::middleware::from_fn_with_state(
            app.clone(),
            admin::require_admin,
        ))
        // Sin token y solo en este listener (loopback): búsqueda de solo lectura para clientes locales.
        .merge(
            Router::new()
                .route("/v1/search", get(admin::local_search))
                .with_state(app.clone()),
        )
        .with_state(app.clone())
        .merge(mcp_router.clone());

    let la = tokio::net::TcpListener::bind(cfg.agent_listen)
        .await
        .with_context(|| format!("bind {}", cfg.agent_listen))?;
    let lb = tokio::net::TcpListener::bind(cfg.admin_listen)
        .await
        .with_context(|| format!("bind {}", cfg.admin_listen))?;
    info!(agents = %cfg.agent_listen, admin = %cfg.admin_listen, "hive-server escuchando");

    let mcp_tail = match cfg.mcp_tailnet_listen {
        Some(addr) => {
            anyhow::ensure!(
                addr.ip().to_string().starts_with("100."),
                "mcp_tailnet_listen tiene que ser una IP de Tailscale"
            );
            let l = tokio::net::TcpListener::bind(addr)
                .await
                .with_context(|| format!("bind {addr}"))?;
            info!(mcp_tailnet = %addr, "MCP en la tailnet");
            Some(axum::serve(l, mcp_router))
        }
        None => None,
    };
    let a = axum::serve(
        la,
        agents.into_make_service_with_connect_info::<SocketAddr>(),
    );
    let b = axum::serve(lb, admin);
    let c = async move {
        match mcp_tail {
            Some(s) => s.await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        r = a => r?,
        r = b => r?,
        r = c => r?,
        _ = tokio::signal::ctrl_c() => info!("cortando"),
    }
    Ok(())
}
