//! Skills compartidas (`<memory_dir>/skills/<nombre>/SKILL.md`, plano, `category` en el frontmatter).
//!
//! - `list` / `view`: cualquier skill activa, y las pendientes.
//! - `create`: una skill nueva NO queda activa: va a `.pendientes/<nombre>/` y se avisa al dueño
//!   para que la apruebe. Exige las secciones
//!   Cuándo usar / Procedimiento / Trampas / Verificación.
//! - `patch`: reemplazo exacto y único de un fragmento, solo sobre skills creadas por agentes
//!   (`created_by: agente`) o pendientes. Las del dueño y las de terceros son solo lectura.
//! - Uso (`.usage.json`): vistas y parches con fecha, para el curador (fase 3).

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const PENDING: &str = ".pendientes";
const MAX_SKILL: usize = 20 * 1024;
const SECTIONS: [(&str, &[&str]); 4] = [
    ("Cuándo usar", &["cuándo usar", "cuando usar"]),
    ("Procedimiento", &["procedimiento"]),
    ("Trampas", &["trampas"]),
    ("Verificación", &["verificación", "verificacion"]),
];
pub const CATEGORIES: [&str; 4] = ["desarrollo", "operacion", "investigacion", "producto"];

#[derive(Debug, Serialize, Clone)]
pub struct Info {
    pub name: String,
    pub category: String,
    pub description: String,
    /// "agente" si la creó un agente (se puede parchear); "terceros" si no.
    pub origin: String,
    pub pending: bool,
}

#[derive(Debug, Serialize, Clone)]
pub struct Summary {
    pub name: String,
    pub category: String,
    pub description: String,
    /// Sección "Cuándo usar" recortada (vacía si la skill no la tiene).
    pub when_to_use: String,
    /// true: necesita herramientas del servidor; pedila con delegate_task en vez de seguirla vos.
    pub runs_on_server: bool,
}

pub struct Skills {
    root: PathBuf,
    lock: Mutex<()>,
}

/// Frontmatter simple: `clave: valor` de primer nivel; `description` admite continuación indentada.
pub fn frontmatter(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(rest) = text.strip_prefix("---\n") else {
        return out;
    };
    let Some(end) = rest.find("\n---") else {
        return out;
    };
    let mut key: Option<String> = None;
    for ln in rest[..end].lines() {
        let top = !ln.starts_with([' ', '\t']);
        if let (true, Some((k, v))) = (top, ln.split_once(':')) {
            let k = k.trim();
            if !k.is_empty()
                && k.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                let v = v.trim();
                let v = if matches!(v, ">" | "|" | ">-" | "|-") {
                    ""
                } else {
                    v.trim_matches(['"', '\''])
                };
                out.insert(k.to_string(), v.to_string());
                key = Some(k.to_string());
                continue;
            }
        }
        if let Some(k) = key.as_deref().filter(|k| *k == "description" && !top) {
            let e = out.entry(k.to_string()).or_default();
            *e = format!("{} {}", e, ln.trim()).trim().to_string();
        }
    }
    out
}

pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !n.starts_with('-')
}

fn missing_sections(body: &str) -> Vec<&'static str> {
    let heads: Vec<String> = body
        .lines()
        .filter(|l| l.starts_with('#'))
        .map(|l| l.trim_start_matches('#').trim().to_lowercase())
        .collect();
    SECTIONS
        .iter()
        .filter(|(_, alts)| !heads.iter().any(|h| alts.iter().any(|a| h.starts_with(a))))
        .map(|(n, _)| *n)
        .collect()
}

impl Skills {
    pub fn new(root: PathBuf) -> Self {
        Skills {
            root,
            lock: Mutex::new(()),
        }
    }

    fn dir(&self, name: &str, pending: bool) -> PathBuf {
        if pending {
            self.root.join(PENDING).join(name)
        } else {
            self.root.join(name)
        }
    }

    fn info(&self, name: &str, pending: bool) -> Option<Info> {
        let text = std::fs::read_to_string(self.dir(name, pending).join("SKILL.md")).ok()?;
        let fm = frontmatter(&text);
        Some(Info {
            name: name.to_string(),
            category: fm.get("category").cloned().unwrap_or_default(),
            description: fm.get("description").cloned().unwrap_or_default(),
            origin: if fm.get("created_by").map(|s| s.as_str()) == Some("agente") {
                "agente".into()
            } else {
                "terceros".into()
            },
            pending,
        })
    }

    fn names(&self, pending: bool) -> Vec<String> {
        let base = if pending {
            self.root.join(PENDING)
        } else {
            self.root.clone()
        };
        let mut v: Vec<String> = std::fs::read_dir(base)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().join("SKILL.md").is_file())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.starts_with('.'))
            .collect();
        v.sort();
        v
    }

    pub fn list(&self, category: Option<&str>) -> Vec<Info> {
        let mut out: Vec<Info> = self
            .names(false)
            .iter()
            .filter_map(|n| self.info(n, false))
            .collect();
        out.extend(self.names(true).iter().filter_map(|n| self.info(n, true)));
        if let Some(c) = category.filter(|c| !c.is_empty()) {
            out.retain(|i| i.category == c);
        }
        out
    }

    /// Resumen corto de una skill activa: descripción + "Cuándo usar" (recortado) + si se ejecuta en el servidor.
    pub fn summary(&self, name: &str) -> Option<Summary> {
        let text = std::fs::read_to_string(self.dir(name, false).join("SKILL.md")).ok()?;
        let fm = frontmatter(&text);
        let body = strip_frontmatter(&text);
        let mut when = String::new();
        let mut inside = false;
        for ln in body.lines() {
            if ln.starts_with('#') {
                let h = ln.trim_start_matches('#').trim().to_lowercase();
                if inside {
                    break;
                }
                inside = h.starts_with("cuándo usar")
                    || h.starts_with("cuando usar")
                    || h.starts_with("when to use");
                continue;
            }
            if inside {
                when.push_str(ln.trim());
                when.push(' ');
            }
        }
        if when.trim().is_empty() {
            // Sin sección "Cuándo usar": el primer párrafo después del título.
            when = body
                .lines()
                .skip_while(|l| l.starts_with('#') || l.trim().is_empty())
                .take_while(|l| !l.starts_with('#'))
                .collect::<Vec<_>>()
                .join(" ");
        }
        let when: String = when
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(500)
            .collect();
        Some(Summary {
            name: name.to_string(),
            category: fm.get("category").cloned().unwrap_or_default(),
            description: fm.get("description").cloned().unwrap_or_default(),
            when_to_use: when,
            runs_on_server: fm.get("runs_on").map(|s| s.as_str()) == Some("server"),
        })
    }

    pub fn runs_on_server(&self, name: &str) -> bool {
        valid_name(name) && self.summary(name).is_some_and(|s| s.runs_on_server)
    }

    /// Busca primero activa, después pendiente.
    fn locate(&self, name: &str) -> Result<(PathBuf, bool)> {
        if !valid_name(name) {
            bail!("nombre de skill inválido: '{name}'");
        }
        for pending in [false, true] {
            let d = self.dir(name, pending);
            if d.join("SKILL.md").is_file() {
                return Ok((d, pending));
            }
        }
        bail!("no existe la skill '{name}' (ver skill_list)")
    }

    /// Contenido de SKILL.md o de un archivo dentro de la skill (references/, scripts/...).
    pub fn view(&self, name: &str, file: Option<&str>) -> Result<(String, bool)> {
        let (dir, pending) = self.locate(name)?;
        let rel = file
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .unwrap_or("SKILL.md");
        let p = Path::new(rel);
        if p.is_absolute()
            || p.components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            bail!("file tiene que ser una ruta relativa dentro de la skill, sin '..'");
        }
        let full = dir.join(p);
        let canon = full
            .canonicalize()
            .with_context(|| format!("no existe {rel} en la skill {name}"))?;
        if !canon.starts_with(dir.canonicalize()?) {
            bail!("ruta fuera de la skill");
        }
        let text = std::fs::read_to_string(&canon).with_context(|| format!("{rel} no es texto"))?;
        if text.len() > 200 * 1024 {
            bail!("{rel} es demasiado grande para mostrarlo");
        }
        if !pending {
            self.bump(name, "views");
        }
        let mut out = text;
        if rel == "SKILL.md" {
            let extra: Vec<String> = walk_files(&dir)
                .into_iter()
                .filter(|f| f != "SKILL.md")
                .collect();
            if !extra.is_empty() {
                out.push_str(&format!(
                    "\n\n<!-- otros archivos de la skill (pedilos con file=...): {} -->",
                    extra.join(", ")
                ));
            }
        }
        Ok((out, pending))
    }

    /// Crea una skill pendiente de aprobación. Devuelve la ruta.
    pub fn create(
        &self,
        author: &str,
        name: &str,
        category: &str,
        description: &str,
        body: &str,
    ) -> Result<PathBuf> {
        if !valid_name(name) {
            bail!("name: minúsculas, números y guiones (máx 64), ej. 'deploy-demo'");
        }
        if !CATEGORIES.contains(&category) {
            bail!("category tiene que ser una de: {}", CATEGORIES.join(", "));
        }
        let description = description
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace(['"', '\\'], "'");
        if description.len() < 20 || description.len() > 600 {
            bail!("description: entre 20 y 600 caracteres, diciendo cuándo se usa");
        }
        let body = strip_frontmatter(body).trim().to_string();
        let miss = missing_sections(&body);
        if !miss.is_empty() {
            bail!("faltan secciones (títulos ## ...): {}", miss.join(", "));
        }
        let _g = self.lock.lock().unwrap();
        if self.dir(name, false).exists() || self.dir(name, true).exists() {
            bail!(
                "ya existe una skill (activa o pendiente) llamada '{name}': usá patch o elegí otro nombre"
            );
        }
        let text = format!(
            "---\nname: {name}\ndescription: {}\ncategory: {category}\ncreated_by: agente\nauthor: {author}\ncreated: {}\n---\n\n{body}\n",
            yaml_str(&description),
            chrono::Local::now().format("%Y-%m-%d")
        );
        if text.len() > MAX_SKILL {
            bail!(
                "la skill supera {MAX_SKILL} bytes: resumila o pasá el detalle a references/ después de aprobada"
            );
        }
        let d = self.dir(name, true);
        std::fs::create_dir_all(&d)?;
        std::fs::write(d.join("SKILL.md"), text)?;
        Ok(d)
    }

    /// Reemplazo exacto y único de `old` por `new` en SKILL.md. Devuelve si la skill está pendiente.
    pub fn patch(&self, name: &str, old: &str, new: &str) -> Result<bool> {
        let _g = self.lock.lock().unwrap();
        let (dir, pending) = self.locate(name)?;
        let p = dir.join("SKILL.md");
        let text = std::fs::read_to_string(&p)?;
        let fm = frontmatter(&text);
        if fm.get("created_by").map(|s| s.as_str()) != Some("agente") {
            bail!(
                "'{name}' es de terceros: es solo lectura por MCP. Si hace falta cambiarla, proponéselo al dueño."
            );
        }
        if old.is_empty() {
            bail!("old_string vacío");
        }
        let n = text.matches(old).count();
        if n != 1 {
            bail!(
                "old_string aparece {n} veces: tiene que aparecer exactamente una (agregá contexto)"
            );
        }
        let out = text.replacen(old, new, 1);
        let nfm = frontmatter(&out);
        for k in ["name", "created_by", "author", "created"] {
            if fm.get(k) != nfm.get(k) {
                bail!("no se puede cambiar '{k}' del frontmatter");
            }
        }
        if !CATEGORIES.contains(&nfm.get("category").map(|s| s.as_str()).unwrap_or("")) {
            bail!("category inválida después del cambio");
        }
        let miss = missing_sections(strip_frontmatter(&out));
        if !miss.is_empty() {
            bail!("el cambio deja la skill sin secciones: {}", miss.join(", "));
        }
        if out.len() > MAX_SKILL {
            bail!("la skill quedaría en más de {MAX_SKILL} bytes");
        }
        std::fs::write(&p, out)?;
        if !pending {
            self.bump(name, "patches");
        }
        Ok(pending)
    }

    /// Contadores de uso en `.usage.json` (vistas, parches, fechas). Errores: solo log.
    fn bump(&self, name: &str, what: &str) {
        let p = self.root.join(".usage.json");
        let r = (|| -> Result<()> {
            let mut v: Value = std::fs::read(&p)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_else(|| json!({}));
            let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
            let e = v
                .as_object_mut()
                .context("usage")?
                .entry(name.to_string())
                .or_insert_with(|| json!({}));
            let cnt = e.get(what).and_then(Value::as_u64).unwrap_or(0) + 1;
            e[what] = json!(cnt);
            e[format!("last_{}", what.trim_end_matches('s'))] = json!(now);
            let tmp = p.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(&v)?)?;
            std::fs::rename(tmp, &p)?;
            Ok(())
        })();
        if let Err(e) = r {
            tracing::warn!("no pude actualizar .usage.json: {e:#}");
        }
    }
}

fn strip_frontmatter(t: &str) -> &str {
    if let Some(rest) = t.strip_prefix("---\n")
        && let Some(end) = rest.find("\n---")
    {
        return rest[end + 4..].trim_start_matches(['-', '\n']);
    }
    t
}

/// La descripción ya viene sin comillas dobles ni barras: alcanza con encerrarla.
fn yaml_str(s: &str) -> String {
    format!("\"{s}\"")
}

fn walk_files(dir: &Path) -> Vec<String> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(r) = p.strip_prefix(dir) {
                out.push(r.to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = "# Deploy\n\n## Cuándo usar\nx\n\n## Procedimiento\n1. y\n\n## Trampas\n- z\n\n## Verificación\n- w\n";

    fn setup() -> (tempfile::TempDir, Skills) {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("skills");
        std::fs::create_dir_all(root.join("humana")).unwrap();
        std::fs::write(root.join("humana/SKILL.md"), "---\nname: humana\ndescription: >\n  una skill escrita\n  por el dueño\ncategory: operacion\n---\n# H\n").unwrap();
        (t, Skills::new(root))
    }

    #[test]
    fn frontmatter_con_bloque() {
        let fm = frontmatter(
            "---\nname: a\ndescription: >\n  linea uno\n  linea dos\nmetadata:\n  x: 1\ncategory: producto\n---\nbody",
        );
        assert_eq!(fm["description"], "linea uno linea dos");
        assert_eq!(fm["category"], "producto");
        assert!(!fm.contains_key("x"));
    }

    #[test]
    fn crear_queda_pendiente_y_valida() {
        let (_t, s) = setup();
        assert!(
            s.create(
                "mcp:a",
                "Mala",
                "operacion",
                "describe cuándo usarla bien",
                BODY
            )
            .is_err(),
            "mayúsculas"
        );
        assert!(
            s.create("mcp:a", "x", "otra", "describe cuándo usarla bien", BODY)
                .is_err(),
            "categoría"
        );
        let e = s
            .create(
                "mcp:a",
                "x",
                "operacion",
                "describe cuándo usarla bien",
                "# solo titulo\n## Procedimiento\n",
            )
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("Cuándo usar") && e.contains("Trampas") && !e.contains("Procedimiento,"),
            "{e}"
        );
        assert!(
            s.create(
                "mcp:a",
                "humana",
                "operacion",
                "describe cuándo usarla bien",
                BODY
            )
            .is_err(),
            "ya existe"
        );
        let d = s
            .create(
                "mcp:a",
                "deploy-x",
                "operacion",
                "Usar al desplegar \"x\" en el host",
                BODY,
            )
            .unwrap();
        assert!(d.ends_with(".pendientes/deploy-x"));
        let l = s.list(None);
        let p = l.iter().find(|i| i.name == "deploy-x").unwrap();
        assert!(p.pending && p.origin == "agente");
        assert_eq!(p.description, "Usar al desplegar 'x' en el host");
        assert_eq!(
            l.iter().find(|i| i.name == "humana").unwrap().description,
            "una skill escrita por el dueño"
        );
        assert!(
            s.create(
                "mcp:b",
                "deploy-x",
                "operacion",
                "otra descripción suficiente",
                BODY
            )
            .is_err(),
            "pendiente con ese nombre"
        );
    }

    #[test]
    fn parches() {
        let (_t, s) = setup();
        assert!(
            s.patch("humana", "# H", "# J")
                .unwrap_err()
                .to_string()
                .contains("solo lectura")
        );
        s.create(
            "mcp:a",
            "deploy-x",
            "operacion",
            "Usar al desplegar x en el host",
            BODY,
        )
        .unwrap();
        // aprobar a mano (mover la carpeta fuera de .pendientes)
        std::fs::rename(s.dir("deploy-x", true), s.dir("deploy-x", false)).unwrap();
        assert!(s.patch("deploy-x", "- z", "- z2").is_ok());
        assert!(s.patch("deploy-x", "nada", "y").is_err());
        assert!(
            s.patch("deploy-x", "## Trampas", "## Otra")
                .unwrap_err()
                .to_string()
                .contains("Trampas")
        );
        assert!(
            s.patch("deploy-x", "created_by: agente", "created_by: humano")
                .is_err()
        );
        assert!(
            s.patch("deploy-x", "category: operacion", "category: cualquiera")
                .is_err()
        );
        let (txt, pend) = s.view("deploy-x", None).unwrap();
        assert!(!pend && txt.contains("- z2"));
        let u: Value =
            serde_json::from_slice(&std::fs::read(s.root.join(".usage.json")).unwrap()).unwrap();
        assert_eq!(u["deploy-x"]["patches"], 1);
        assert_eq!(u["deploy-x"]["views"], 1);
    }

    #[test]
    fn ver_archivos_internos() {
        let (_t, s) = setup();
        std::fs::create_dir_all(s.root.join("humana/references")).unwrap();
        std::fs::write(s.root.join("humana/references/a.md"), "ref").unwrap();
        let (txt, _) = s.view("humana", None).unwrap();
        assert!(txt.contains("references/a.md"));
        assert_eq!(s.view("humana", Some("references/a.md")).unwrap().0, "ref");
        assert!(s.view("humana", Some("../humana/SKILL.md")).is_err());
        assert!(s.view("humana", Some("/etc/passwd")).is_err());
        assert!(s.view("../x", None).is_err());
    }
}
