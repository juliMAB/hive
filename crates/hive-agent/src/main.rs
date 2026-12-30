mod config;
mod ops;
mod sandbox;

use anyhow::{Result, bail};
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use hive_protocol::{
    AgentMsg, DEAD_AFTER_SECS, HELLO_TIMEOUT_SECS, Os, PROTOCOL_VERSION, ServerMsg, close,
};
use ops::Limits;
use sandbox::Sandbox;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Message, http::header::AUTHORIZATION};
use tracing::{error, info, warn};

#[derive(Parser)]
#[command(
    version,
    about = "Agente de la colmena: ejecuta acciones locales pedidas por hive-server"
)]
struct Cli {
    /// Ruta de la config (por defecto <config_dir>/hive/agent.toml)
    #[arg(long)]
    config: Option<PathBuf>,
}

struct Ctx {
    server_url: String,
    token: String,
    sandbox: Sandbox,
    limits: Limits,
    hostname: String,
}

/// Resultado de una sesión: si llegó a quedar registrada, se resetea el backoff.
enum End {
    AfterWelcome(anyhow::Error),
    Fatal(anyhow::Error),
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cli = Cli::parse();
    let cfg_path = cli.config.unwrap_or_else(config::default_path);
    let cfg = config::load(&cfg_path)?;
    let home = config::home()?;
    let token = config::read_token(&cfg, &home)?;
    let (sandbox, skipped) = Sandbox::new(&cfg.allowed_roots, &cfg.aliases, home);
    for s in &skipped {
        warn!(root = %s, "raíz permitida inexistente; se ignora");
    }
    if sandbox.roots().is_empty() {
        bail!("ninguna de las allowed_roots existe; no tiene sentido arrancar");
    }
    info!(roots = ?sandbox.roots(), server = %cfg.server_url, "agente listo");
    let ctx = Arc::new(Ctx {
        server_url: cfg.server_url,
        token,
        sandbox,
        limits: Limits {
            max_write_bytes: cfg.max_write_bytes,
        },
        hostname: gethostname::gethostname().to_string_lossy().into_owned(),
    });

    let mut backoff = 1u64;
    loop {
        match session(&ctx).await {
            End::AfterWelcome(e) => {
                warn!("conexión perdida: {e:#}");
                backoff = 1;
            }
            End::Fatal(e) => warn!("no pude conectar: {e:#}"),
        }
        let wait = Duration::from_secs(backoff) + jitter(backoff);
        info!("reintento en {:.1}s", wait.as_secs_f32());
        sleep(wait).await;
        backoff = (backoff * 2).min(60);
    }
}

/// Hasta un 30% extra, sin dependencia de rand.
fn jitter(base: u64) -> Duration {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0) as u64;
    Duration::from_millis((base * 1000 * 3 / 10) * (n % 1000) / 1000)
}

async fn session(ctx: &Arc<Ctx>) -> End {
    let mut req = match ctx.server_url.as_str().into_client_request() {
        Ok(r) => r,
        Err(e) => return End::Fatal(e.into()),
    };
    match format!("Bearer {}", ctx.token).parse() {
        Ok(h) => req.headers_mut().insert(AUTHORIZATION, h),
        Err(e) => return End::Fatal(anyhow::anyhow!("token inválido para header: {e}")),
    };
    let ws = match timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(req),
    )
    .await
    {
        Ok(Ok((ws, _))) => ws,
        Ok(Err(e)) => return End::Fatal(e.into()),
        Err(_) => return End::Fatal(anyhow::anyhow!("timeout conectando")),
    };
    let (mut sink, mut stream) = ws.split();

    // Handshake
    let hello = AgentMsg::Hello {
        protocol: PROTOCOL_VERSION,
        agent_version: env!("CARGO_PKG_VERSION").into(),
        os: Os::current(),
        hostname: ctx.hostname.clone(),
        allowed_roots: ctx
            .sandbox
            .roots()
            .iter()
            .map(|p| p.display().to_string())
            .collect(),
    };
    if let Err(e) = sink
        .send(Message::Text(serde_json::to_string(&hello).unwrap().into()))
        .await
    {
        return End::Fatal(e.into());
    }
    let device = match timeout(Duration::from_secs(HELLO_TIMEOUT_SECS), stream.next()).await {
        Ok(Some(Ok(Message::Text(t)))) => match serde_json::from_str::<ServerMsg>(&t) {
            Ok(ServerMsg::Welcome { device, .. }) => device,
            Ok(other) => return End::Fatal(anyhow::anyhow!("esperaba welcome, llegó {other:?}")),
            Err(e) => return End::Fatal(e.into()),
        },
        Ok(Some(Ok(Message::Close(Some(cf))))) => {
            let code: u16 = cf.code.into();
            if code == close::PROTOCOL_MISMATCH {
                error!(
                    "el servidor rechazó la versión del protocolo: {}",
                    cf.reason
                );
            }
            return End::Fatal(anyhow::anyhow!("servidor cerró ({code}): {}", cf.reason));
        }
        Ok(other) => return End::Fatal(anyhow::anyhow!("handshake inesperado: {other:?}")),
        Err(_) => return End::Fatal(anyhow::anyhow!("timeout esperando welcome")),
    };
    info!(%device, "conectado y registrado");

    let (tx, mut rx) = mpsc::channel::<AgentMsg>(64);
    let mut last_rx = Instant::now();
    let mut check = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            Some(out) = rx.recv() => {
                let s = serde_json::to_string(&out).unwrap();
                if let Err(e) = sink.send(Message::Text(s.into())).await {
                    return End::AfterWelcome(e.into());
                }
            }
            _ = check.tick() => {
                if last_rx.elapsed() > Duration::from_secs(DEAD_AFTER_SECS) {
                    return End::AfterWelcome(anyhow::anyhow!("{}s sin tráfico del servidor", DEAD_AFTER_SECS));
                }
            }
            msg = stream.next() => {
                last_rx = Instant::now();
                match msg {
                    Some(Ok(Message::Text(t))) => match serde_json::from_str::<ServerMsg>(&t) {
                        Ok(ServerMsg::Request { id, deadline_ms, op }) => {
                            let ctx = ctx.clone();
                            let tx = tx.clone();
                            tokio::spawn(async move {
                                let name = op.name();
                                let fut = tokio::task::spawn_blocking(move || ops::execute(&ctx.sandbox, &ctx.limits, op));
                                let result = match timeout(Duration::from_millis(deadline_ms), fut).await {
                                    Ok(Ok(r)) => r,
                                    Ok(Err(e)) => Err(hive_protocol::OpError::Io(format!("pánico interno: {e}"))),
                                    Err(_) => Err(hive_protocol::OpError::Timeout(format!("{deadline_ms} ms"))),
                                };
                                match &result {
                                    Ok(o) => info!(%id, op = name, ?o, "ok"),
                                    Err(e) => warn!(%id, op = name, "rechazado: {e}"),
                                }
                                let _ = tx.send(AgentMsg::Response { id, result }).await;
                            });
                        }
                        Ok(ServerMsg::Welcome { .. }) => warn!("welcome repetido; se ignora"),
                        Err(e) => warn!("mensaje del servidor ilegible: {e}"),
                    },
                    Some(Ok(Message::Close(cf))) => {
                        let why = cf.map(|c| format!("{} {}", u16::from(c.code), c.reason)).unwrap_or_default();
                        if why.starts_with(&close::REPLACED.to_string()) {
                            warn!("otra instancia con el mismo token tomó la conexión");
                        }
                        return End::AfterWelcome(anyhow::anyhow!("servidor cerró: {why}"));
                    }
                    Some(Ok(_)) => {} // ping/pong: tungstenite responde solo
                    Some(Err(e)) => return End::AfterWelcome(e.into()),
                    None => return End::AfterWelcome(anyhow::anyhow!("stream cerrado")),
                }
            }
        }
    }
}
