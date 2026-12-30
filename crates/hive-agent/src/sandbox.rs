//! Validación de rutas en el agente. Es la última palabra: aunque el servidor
//! pida otra cosa, acá se rechaza todo lo que caiga fuera de `allowed_roots`.

use crate::config::expand_tilde;
use hive_protocol::OpError;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

pub struct Sandbox {
    /// Raíces canónicas (sin enlaces simbólicos).
    roots: Vec<PathBuf>,
    aliases: HashMap<String, PathBuf>,
    home: PathBuf,
}

fn default_aliases() -> [(&'static str, &'static str); 6] {
    [
        ("escritorio", "~/Desktop"),
        ("desktop", "~/Desktop"),
        ("documentos", "~/Documents"),
        ("documents", "~/Documents"),
        ("descargas", "~/Downloads"),
        ("downloads", "~/Downloads"),
    ]
}

impl Sandbox {
    /// Devuelve el sandbox y la lista de raíces descartadas (no existen).
    pub fn new(
        roots: &[String],
        extra_aliases: &HashMap<String, String>,
        home: PathBuf,
    ) -> (Self, Vec<String>) {
        let mut canon = Vec::new();
        let mut skipped = Vec::new();
        for r in roots {
            match expand_tilde(r, &home).canonicalize() {
                Ok(p) => canon.push(p),
                Err(_) => skipped.push(r.clone()),
            }
        }
        let mut aliases = HashMap::new();
        for (k, v) in default_aliases() {
            aliases.insert(k.to_string(), expand_tilde(v, &home));
        }
        for (k, v) in extra_aliases {
            aliases.insert(k.to_lowercase(), expand_tilde(v, &home));
        }
        (
            Sandbox {
                roots: canon,
                aliases,
                home,
            },
            skipped,
        )
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Alias + `~` + chequeos sintácticos. No toca el disco.
    pub fn expand(&self, input: &str) -> Result<PathBuf, OpError> {
        let input = input.trim();
        if input.is_empty() {
            return Err(OpError::InvalidPath("ruta vacía".into()));
        }
        if input.contains('\0') {
            return Err(OpError::InvalidPath("la ruta tiene un byte nulo".into()));
        }
        // Separador propio del sistema: en Unix `\` es un carácter de nombre válido.
        let (first, rest) = match input.find(std::path::is_separator) {
            Some(i) => (
                &input[..i],
                input[i + 1..].trim_start_matches(std::path::is_separator),
            ),
            None => (input, ""),
        };
        let p = if let Some(base) = self.aliases.get(&first.to_lowercase()) {
            if rest.is_empty() {
                base.clone()
            } else {
                base.join(rest)
            }
        } else {
            expand_tilde(input, &self.home)
        };
        if !p.is_absolute() {
            return Err(OpError::InvalidPath(format!(
                "'{input}' es relativa; usá una ruta absoluta, ~/... o un alias (escritorio, documentos, descargas)"
            )));
        }
        for c in p.components() {
            match c {
                Component::ParentDir => {
                    return Err(OpError::PathNotAllowed("'..' no está permitido".into()));
                }
                Component::CurDir => {
                    return Err(OpError::InvalidPath("'.' no está permitido".into()));
                }
                _ => {}
            }
        }
        Ok(p)
    }

    fn within(&self, canon: &Path) -> bool {
        self.roots.iter().any(|r| canon.starts_with(r))
    }

    fn not_allowed(&self, p: &Path) -> OpError {
        let roots: Vec<String> = self.roots.iter().map(|r| r.display().to_string()).collect();
        OpError::PathNotAllowed(format!(
            "{} está fuera de las rutas permitidas ({})",
            p.display(),
            roots.join(", ")
        ))
    }

    /// Ruta destino para un archivo nuevo: la carpeta padre tiene que existir y,
    /// resuelta sin enlaces, caer dentro de una raíz permitida. El nombre final
    /// se abre después con O_NOFOLLOW para que un enlace no lo saque afuera.
    pub fn resolve_file_target(&self, input: &str) -> Result<PathBuf, OpError> {
        let p = self.expand(input)?;
        let name = match p.components().next_back() {
            Some(Component::Normal(n)) => n.to_owned(),
            _ => {
                return Err(OpError::InvalidPath(format!(
                    "'{input}' no termina en un nombre de archivo"
                )));
            }
        };
        let parent = p
            .parent()
            .ok_or_else(|| OpError::InvalidPath(format!("'{input}' no tiene carpeta")))?;
        let canon_parent = parent.canonicalize().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                OpError::NotFound(format!("la carpeta {} no existe", parent.display()))
            }
            _ => OpError::Io(format!("{}: {e}", parent.display())),
        })?;
        if !self.within(&canon_parent) {
            return Err(self.not_allowed(&canon_parent));
        }
        Ok(canon_parent.join(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Sandbox) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join("Desktop/sub")).unwrap();
        std::fs::create_dir_all(home.join("secreto")).unwrap();
        let (sb, skipped) = Sandbox::new(
            &["~/Desktop".into(), "~/NoExiste".into()],
            &HashMap::new(),
            home,
        );
        assert_eq!(skipped, vec!["~/NoExiste".to_string()]);
        (tmp, sb)
    }

    #[test]
    fn alias_y_tilde() {
        let (_t, sb) = setup();
        let a = sb.resolve_file_target("escritorio/hola.txt").unwrap();
        let b = sb.resolve_file_target("~/Desktop/hola.txt").unwrap();
        let c = sb.resolve_file_target("Escritorio/sub/x.txt").unwrap();
        assert_eq!(a, b);
        assert!(c.ends_with("Desktop/sub/x.txt"));
    }

    #[test]
    fn bloquea_parent_y_relativas() {
        let (_t, sb) = setup();
        assert!(matches!(
            sb.resolve_file_target("~/Desktop/../secreto/x"),
            Err(OpError::PathNotAllowed(_))
        ));
        assert!(matches!(
            sb.resolve_file_target("hola.txt"),
            Err(OpError::InvalidPath(_))
        ));
        assert!(matches!(
            sb.resolve_file_target(""),
            Err(OpError::InvalidPath(_))
        ));
    }

    #[test]
    fn fuera_de_raiz() {
        let (_t, sb) = setup();
        assert!(matches!(
            sb.resolve_file_target("~/secreto/x.txt"),
            Err(OpError::PathNotAllowed(_))
        ));
        assert!(matches!(
            sb.resolve_file_target("/etc/x"),
            Err(OpError::PathNotAllowed(_))
        ));
        assert!(matches!(
            sb.resolve_file_target("~/Desktop"),
            Err(OpError::PathNotAllowed(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_de_carpeta_que_sale() {
        let (t, sb) = setup();
        let home = t.path().join("home");
        std::os::unix::fs::symlink(home.join("secreto"), home.join("Desktop/atajo")).unwrap();
        assert!(matches!(
            sb.resolve_file_target("~/Desktop/atajo/x.txt"),
            Err(OpError::PathNotAllowed(_))
        ));
    }

    #[test]
    fn carpeta_inexistente() {
        let (_t, sb) = setup();
        assert!(matches!(
            sb.resolve_file_target("~/Desktop/nada/x.txt"),
            Err(OpError::NotFound(_))
        ));
    }
}
