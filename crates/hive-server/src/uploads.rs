//! Subida de archivos a la memoria compartida (`<memory_dir>/archivos/`).
//!
//! Una subida puede venir en una sola llamada o en partes (`upload_id` + `more`).
//! Las partes se acumulan en `<data_dir>/uploads/<id>.part` y al cerrar se mueven
//! a `archivos/<proyecto>/AAAA-MM-DD-<nombre>`. El proyecto tiene que existir en
//! `~/proyectos/registro.json` (sin distinguir mayúsculas: se usa el slug canónico) o ser `general`. Si el contenido (sha256) ya estaba subido,
//! no se duplica: se devuelve la ruta existente.
//!
//! El contenido NO entra al índice de búsqueda (el corpus es lista blanca y no
//! incluye `archivos/`): lo que se busca es la línea que se escribe en el diario.

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Máximo por parte (decodificado). El body de /mcp admite 4 MiB y base64 suma un tercio.
pub const MAX_PART: usize = 2 * 1024 * 1024;
/// Máximo por archivo.
pub const MAX_TOTAL: usize = 25 * 1024 * 1024;
/// Una subida en partes que no se cierra en este tiempo se descarta.
const PENDING_TTL: Duration = Duration::from_secs(30 * 60);

struct Pending {
    caller: String,
    project: String,
    name: String,
    description: String,
    source: Option<String>,
    bytes: usize,
    touched: Instant,
}

pub struct Uploads {
    /// Carpeta final dentro del directorio de memoria.
    dir: PathBuf,
    /// Raíz de la memoria (para resolver y mostrar rutas).
    root: PathBuf,
    tmp: PathBuf,
    /// Registro de proyectos (herramienta local), fuente de los nombres de carpeta válidos.
    registry: PathBuf,
    pending: Mutex<HashMap<Uuid, Pending>>,
}

/// Lo que se guardó al cerrar una subida.
#[derive(Debug)]
pub struct Stored {
    pub path: PathBuf,
    pub rel: String,
    pub bytes: usize,
    pub sha256: String,
    pub project: String,
    pub name: String,
    pub description: String,
    pub source: Option<String>,
}

#[derive(Debug)]
pub enum Outcome {
    /// Falta al menos una parte; seguir con este upload_id.
    Partial { upload_id: Uuid, bytes: usize },
    /// Archivo nuevo guardado (hay que anotarlo en el diario).
    Stored(Stored),
    /// Ya existía el mismo contenido: no se guardó otra copia.
    Duplicate { rel: String, bytes: usize },
}

pub struct Start {
    /// Proyecto tal como lo escribió el cliente; se valida contra el registro.
    pub project: String,
    pub name: String,
    pub description: String,
    pub source: Option<String>,
}

/// Nombre seguro: solo la última parte, caracteres [A-Za-z0-9._-], sin empezar con punto.
pub fn sanitize_name(raw: &str) -> Result<String> {
    let base = raw.trim().rsplit(['/', '\\']).next().unwrap_or("");
    let mut out = String::new();
    for c in base.chars() {
        let c = if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
            c
        } else {
            '-'
        };
        if c == '-' && out.ends_with('-') {
            continue;
        }
        out.push(c);
    }
    let out = out.trim_matches(|c| c == '-' || c == '.').to_string();
    if out.is_empty() {
        bail!("nombre de archivo inválido: usá algo como 'pizarron-arquitectura.json'");
    }
    // Recortar a 80 caracteres conservando la extensión.
    if out.len() > 80 {
        let (stem, ext) = match out.rfind('.') {
            Some(i) if out.len() - i <= 10 => (&out[..i], &out[i..]),
            _ => (out.as_str(), ""),
        };
        return Ok(format!("{}{}", &stem[..80 - ext.len()], ext));
    }
    Ok(out)
}

/// Carpeta para lo que no es de ningún proyecto.
pub const GENERAL: &str = "general";

/// Devuelve el slug canónico del proyecto (o `general`). Error con la lista de válidos si no existe.
pub fn resolve_project(registry: &Path, raw: &str) -> Result<String> {
    let want = raw.trim();
    if want.is_empty() {
        bail!(
            "falta project: el slug del proyecto (ver el registro de proyectos local) o \"{GENERAL}\" si no es de ninguno"
        );
    }
    if want.eq_ignore_ascii_case(GENERAL) {
        return Ok(GENERAL.into());
    }
    let reg: serde_json::Value = serde_json::from_slice(
        &std::fs::read(registry).with_context(|| registry.display().to_string())?,
    )
    .with_context(|| format!("registro ilegible: {}", registry.display()))?;
    let mut slugs: Vec<String> = reg["proyectos"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| p["slug"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    slugs.sort_by_key(|s| s.to_lowercase());
    slugs.dedup();
    // Solo slugs que sirven como nombre de carpeta.
    slugs.retain(|s| {
        !s.is_empty()
            && !s.starts_with('.')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    });
    match slugs.iter().find(|s| s.eq_ignore_ascii_case(want)) {
        Some(s) => Ok(s.clone()),
        None => bail!(
            "proyecto desconocido: \"{want}\". Válidos: {GENERAL}, {}",
            slugs.join(", ")
        ),
    }
}

impl Uploads {
    pub fn new(root: &Path, data_dir: &Path, registry: PathBuf) -> Result<Self> {
        let tmp = data_dir.join("uploads");
        std::fs::create_dir_all(&tmp)?;
        // Restos de subidas en partes de una corrida anterior: no se pueden retomar.
        for e in std::fs::read_dir(&tmp)?.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
        Ok(Uploads {
            dir: root.join("archivos"),
            root: root.to_path_buf(),
            tmp,
            registry,
            pending: Mutex::new(HashMap::new()),
        })
    }

    fn part_path(&self, id: &Uuid) -> PathBuf {
        self.tmp.join(format!("{id}.part"))
    }

    fn expire(&self) {
        let mut m = self.pending.lock().unwrap();
        let dead: Vec<Uuid> = m
            .iter()
            .filter(|(_, p)| p.touched.elapsed() > PENDING_TTL)
            .map(|(k, _)| *k)
            .collect();
        for id in dead {
            m.remove(&id);
            let _ = std::fs::remove_file(self.part_path(&id));
        }
    }

    /// Agrega una parte. `start` va solo en la primera llamada (sin upload_id).
    /// `lookup` devuelve la ruta relativa ya guardada para un sha256, si existe.
    #[allow(clippy::too_many_arguments)]
    pub fn put(
        &self,
        caller: &str,
        upload_id: Option<&str>,
        start: Option<Start>,
        data: &[u8],
        more: bool,
        today: &str,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Outcome> {
        self.expire();
        if data.len() > MAX_PART {
            bail!(
                "parte demasiado grande ({} bytes, máx {MAX_PART}): mandalo en partes con more=true",
                data.len()
            );
        }
        let id = match upload_id {
            Some(s) => {
                let id =
                    Uuid::parse_str(s.trim()).map_err(|_| anyhow::anyhow!("upload_id inválido"))?;
                let mut m = self.pending.lock().unwrap();
                let p = m.get_mut(&id).context("upload_id desconocido o vencido (30 min sin partes): empezá de nuevo sin upload_id")?;
                if p.caller != caller {
                    bail!("ese upload_id es de otro cliente");
                }
                if p.bytes + data.len() > MAX_TOTAL {
                    m.remove(&id);
                    let _ = std::fs::remove_file(self.part_path(&id));
                    bail!(
                        "el archivo supera el máximo de {MAX_TOTAL} bytes; se descartó la subida"
                    );
                }
                p.bytes += data.len();
                p.touched = Instant::now();
                id
            }
            None => {
                let s =
                    start.context("falta project, name y description para empezar la subida")?;
                let project = resolve_project(&self.registry, &s.project)?;
                let name = sanitize_name(&s.name)?;
                if s.description.trim().is_empty() {
                    bail!(
                        "description es obligatoria: qué es el archivo, para encontrarlo después en la memoria"
                    );
                }
                let id = Uuid::new_v4();
                self.pending.lock().unwrap().insert(
                    id,
                    Pending {
                        caller: caller.into(),
                        project,
                        name,
                        description: s.description,
                        source: s.source,
                        bytes: data.len(),
                        touched: Instant::now(),
                    },
                );
                id
            }
        };
        {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.part_path(&id))?;
            f.write_all(data)?;
        }
        if more {
            let bytes = self
                .pending
                .lock()
                .unwrap()
                .get(&id)
                .map(|p| p.bytes)
                .unwrap_or(0);
            return Ok(Outcome::Partial {
                upload_id: id,
                bytes,
            });
        }
        let p = self
            .pending
            .lock()
            .unwrap()
            .remove(&id)
            .context("subida perdida")?;
        self.finish(&id, p, today, lookup)
    }

    fn finish(
        &self,
        id: &Uuid,
        p: Pending,
        today: &str,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Outcome> {
        let part = self.part_path(id);
        let r = (|| {
            if p.bytes == 0 {
                bail!("archivo vacío");
            }
            let data = std::fs::read(&part)?;
            let sha = hex::encode(Sha256::digest(&data));
            if let Some(rel) = lookup(&sha).filter(|rel| self.root.join(rel).is_file()) {
                return Ok(Outcome::Duplicate {
                    rel,
                    bytes: data.len(),
                });
            }
            let dir = self.dir.join(&p.project);
            std::fs::create_dir_all(&dir)?;
            let base = format!("{today}-{}", p.name);
            let (stem, ext) = match base.rfind('.') {
                Some(i) if i > today.len() => (&base[..i], &base[i..]),
                _ => (base.as_str(), ""),
            };
            // create_new: nunca se pisa un archivo; si el nombre está tomado, -2, -3...
            let mut n = 1;
            let path = loop {
                let cand = if n == 1 {
                    dir.join(&base)
                } else {
                    dir.join(format!("{stem}-{n}{ext}"))
                };
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&cand)
                {
                    Ok(mut f) => {
                        f.write_all(&data)?;
                        break cand;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
                    Err(e) => return Err(e).with_context(|| cand.display().to_string()),
                }
            };
            let rel = path
                .strip_prefix(&self.root)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned();
            Ok(Outcome::Stored(Stored {
                path,
                rel,
                bytes: data.len(),
                sha256: sha,
                project: p.project,
                name: p.name,
                description: p.description,
                source: p.source,
            }))
        })();
        let _ = std::fs::remove_file(&part);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Uploads) {
        let t = tempfile::tempdir().unwrap();
        let memory = t.path().join("memory");
        std::fs::create_dir_all(&memory).unwrap();
        let reg = t.path().join("registro.json");
        std::fs::write(
            &reg,
            r#"{"proyectos":[{"slug":"hive"},{"slug":"proyecto-a"},{"slug":"proyecto-b"}]}"#,
        )
        .unwrap();
        let u = Uploads::new(&memory, &t.path().join("state"), reg).unwrap();
        (t, u)
    }

    fn start(name: &str) -> Option<Start> {
        Some(Start {
            project: "hive".into(),
            name: name.into(),
            description: "prueba".into(),
            source: None,
        })
    }

    #[test]
    fn nombres_seguros() {
        assert_eq!(sanitize_name("../../etc/passwd").unwrap(), "passwd");
        assert_eq!(
            sanitize_name("Arquitectura hive.json").unwrap(),
            "Arquitectura-hive.json"
        );
        assert_eq!(
            sanitize_name("C:\\x\\pizarrón (v2).md").unwrap(),
            "pizarr-n-v2-.md"
        );
        assert_eq!(sanitize_name(".env").unwrap(), "env");
        assert!(sanitize_name("../..").is_err());
        let largo = format!("{}.json", "a".repeat(200));
        let s = sanitize_name(&largo).unwrap();
        assert_eq!(s.len(), 80);
        assert!(s.ends_with(".json"));
    }

    #[test]
    fn una_sola_llamada_y_duplicado() {
        let (_t, u) = setup();
        let r = u
            .put(
                "mcp:a",
                None,
                start("hola.txt"),
                b"hola",
                false,
                "2026-12-08",
                |_| None,
            )
            .unwrap();
        let Outcome::Stored(s) = r else {
            panic!("{r:?}")
        };
        assert_eq!(s.rel, "archivos/hive/2026-12-08-hola.txt");
        assert_eq!(std::fs::read(&s.path).unwrap(), b"hola");
        let rel = s.rel.clone();
        let sha = s.sha256.clone();
        let r = u
            .put(
                "mcp:a",
                None,
                start("otro.txt"),
                b"hola",
                false,
                "2026-12-08",
                |h| (h == sha).then(|| rel.clone()),
            )
            .unwrap();
        assert!(
            matches!(r, Outcome::Duplicate { ref rel, .. } if rel == "archivos/hive/2026-12-08-hola.txt"),
            "{r:?}"
        );
        // Mismo nombre, otro contenido: no pisa.
        let r = u
            .put(
                "mcp:a",
                None,
                start("hola.txt"),
                b"chau",
                false,
                "2026-12-08",
                |_| None,
            )
            .unwrap();
        let Outcome::Stored(s2) = r else { panic!() };
        assert_eq!(s2.rel, "archivos/hive/2026-12-08-hola-2.txt");
        assert_eq!(std::fs::read(&s.path).unwrap(), b"hola");
    }

    #[test]
    fn en_partes() {
        let (_t, u) = setup();
        let r = u
            .put(
                "mcp:a",
                None,
                start("x.bin"),
                &[1, 2],
                true,
                "2026-12-08",
                |_| None,
            )
            .unwrap();
        let Outcome::Partial { upload_id, .. } = r else {
            panic!()
        };
        let id = upload_id.to_string();
        assert!(
            u.put("mcp:b", Some(&id), None, &[3], true, "2026-12-08", |_| None)
                .is_err(),
            "otro cliente no puede seguirla"
        );
        u.put("mcp:a", Some(&id), None, &[3], true, "2026-12-08", |_| None)
            .unwrap();
        let r = u
            .put("mcp:a", Some(&id), None, &[4], false, "2026-12-08", |_| {
                None
            })
            .unwrap();
        let Outcome::Stored(s) = r else { panic!() };
        assert_eq!(std::fs::read(&s.path).unwrap(), vec![1, 2, 3, 4]);
        assert!(
            u.put("mcp:a", Some(&id), None, &[5], false, "2026-12-08", |_| {
                None
            })
            .is_err(),
            "cerrada no se reabre"
        );
        assert_eq!(
            std::fs::read_dir(&u.tmp).unwrap().count(),
            0,
            "no quedan .part"
        );
    }

    #[test]
    fn proyectos() {
        let (_t, u) = setup();
        assert_eq!(
            resolve_project(&u.registry, "PROYECTO-A").unwrap(),
            "proyecto-a",
            "slug canónico"
        );
        assert_eq!(
            resolve_project(&u.registry, " General ").unwrap(),
            "general"
        );
        let e = resolve_project(&u.registry, "inventado")
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("Válidos: general, hive, proyecto-a, proyecto-b"),
            "{e}"
        );
        assert!(resolve_project(&u.registry, "").is_err());
        let r = u
            .put(
                "mcp:a",
                None,
                Some(Start {
                    project: "PROYECTO-A".into(),
                    name: "a.md".into(),
                    description: "d".into(),
                    source: None,
                }),
                b"x",
                false,
                "2026-12-08",
                |_| None,
            )
            .unwrap();
        let Outcome::Stored(s) = r else { panic!() };
        assert_eq!(s.rel, "archivos/proyecto-a/2026-12-08-a.md");
        assert!(
            u.put(
                "mcp:a",
                None,
                Some(Start {
                    project: "inventado".into(),
                    name: "a.md".into(),
                    description: "d".into(),
                    source: None
                }),
                b"y",
                false,
                "d",
                |_| None
            )
            .is_err()
        );
    }

    #[test]
    fn limites() {
        let (_t, u) = setup();
        assert!(
            u.put(
                "mcp:a",
                None,
                start("x"),
                &vec![0; MAX_PART + 1],
                false,
                "d",
                |_| None
            )
            .is_err()
        );
        assert!(
            u.put("mcp:a", None, start("x"), b"", false, "2026-12-08", |_| {
                None
            })
            .is_err()
        );
        assert!(
            u.put(
                "mcp:a",
                None,
                Some(Start {
                    project: "hive".into(),
                    name: "x".into(),
                    description: " ".into(),
                    source: None
                }),
                b"a",
                false,
                "d",
                |_| None
            )
            .is_err()
        );
    }
}
