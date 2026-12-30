use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// ws://<ip-o-nombre-tailscale>:7411/agent
    pub server_url: String,
    /// Archivo con el token del equipo (mode 600). Acepta `~`.
    pub token_file: String,
    /// Únicas raíces donde el agente puede escribir/leer. Acepta `~`.
    pub allowed_roots: Vec<String>,
    /// Alias de la primera parte de la ruta: "escritorio" -> "~/Desktop".
    /// Se suman a los alias por defecto (y los pisan si repiten nombre).
    #[serde(default)]
    pub aliases: HashMap<String, String>,
    #[serde(default = "default_max_write")]
    pub max_write_bytes: usize,
}

fn default_max_write() -> usize {
    1024 * 1024
}

pub fn default_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("hive")
        .join("agent.toml")
}

pub fn load(path: &Path) -> Result<Config> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("leyendo {}", path.display()))?;
    let cfg: Config =
        toml::from_str(&raw).with_context(|| format!("parseando {}", path.display()))?;
    Ok(cfg)
}

pub fn home() -> Result<PathBuf> {
    dirs::home_dir().context("no encuentro el directorio home")
}

/// Expande `~` y `~/...`. No toca nada más.
pub fn expand_tilde(s: &str, home: &Path) -> PathBuf {
    if s == "~" {
        home.to_path_buf()
    } else if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        home.join(rest)
    } else {
        PathBuf::from(s)
    }
}

pub fn read_token(cfg: &Config, home: &Path) -> Result<String> {
    let p = expand_tilde(&cfg.token_file, home);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&p)
            .with_context(|| format!("token {}", p.display()))?
            .permissions()
            .mode();
        if mode & 0o077 != 0 {
            anyhow::bail!(
                "{} tiene permisos {:o}; tiene que ser 600",
                p.display(),
                mode & 0o777
            );
        }
    }
    let t =
        std::fs::read_to_string(&p).with_context(|| format!("leyendo token {}", p.display()))?;
    let t = t.trim().to_string();
    anyhow::ensure!(!t.is_empty(), "token vacío en {}", p.display());
    Ok(t)
}
