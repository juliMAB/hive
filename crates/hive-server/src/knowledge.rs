//! Memoria compartida: índice híbrido (vectores + FTS5) sobre el directorio de memoria (`memory_dir`).
//!
//! - Fuente de verdad: los archivos markdown de `memory_dir`. Este índice es derivado y
//!   descartable (`knowledge.db`): se borra y se rearma solo.
//! - Corpus por lista blanca. Queda afuera el entorno interno del asistente
//!   (AGENTS/SOUL/IDENTITY/BOOTSTRAP/DREAMS, memory/dreaming, .dreams, state)
//!   y los archivos de datos personales.
//! - Los datos personales que aparezcan en el resto se tapan ANTES de indexar.
//! - Vectores: modelo de embeddings servido localmente (por defecto `embeddinggemma` en `embed_url`).

use anyhow::{Context, Result, bail};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

const PII_FILES: [&str; 2] = [
    "memoria/datos-personales.md",
    "memoria/seguridad-y-secretos.md",
];
/// Subir cuando cambie cómo se divide o se arma el texto a embeber: fuerza reindexado.
const CHUNKER_VERSION: &str = "2";
const MAX_CHUNK: usize = 1500;
/// Fragmentos más largos que esto se parten en ventanas por oraciones.
const LONG_CHUNK: usize = 700;
const WINDOW: usize = 500;
const LEAD_CHARS: usize = 120;
const MIN_CHUNK: usize = 15;
const EMBED_BATCH: usize = 16;
const RRF_K: f32 = 60.0;
const CANDIDATES: usize = 100;
const CHECK_TTL: Duration = Duration::from_secs(30 * 60);
pub const REDACTED: &str = "[dato personal]";

// ---------------------------------------------------------------- corpus

fn is_diary(name: &str) -> bool {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}(-\d{4})?\.md$").unwrap())
        .is_match(name)
}

/// Lista blanca de archivos a indexar (rutas relativas a la raíz del directorio de memoria).
pub fn corpus(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    // conclusiones.md: deducciones automáticas (no son dichos del dueño; el archivo lo aclara).
    for f in ["MEMORY.md", "USER.md", "ORDEN-EQUIPO.md", "conclusiones.md"] {
        if root.join(f).is_file() {
            out.push(f.to_string());
        }
    }
    let list = |dir: &str| -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(root.join(dir))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        v.sort();
        v
    };
    for name in list("memoria") {
        let rel = format!("memoria/{name}");
        if name.ends_with(".md")
            && !name.contains(".bak")
            && !name.starts_with("MEMORY-full")
            && !PII_FILES.contains(&rel.as_str())
        {
            out.push(rel);
        }
    }
    for name in list("memory") {
        if is_diary(&name) {
            out.push(format!("memory/{name}"));
        }
    }
    // Skills activas (no .pendientes/.archivo): las encuentra skill_find; search_knowledge las filtra.
    let mut skills: Vec<String> = std::fs::read_dir(root.join("skills"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| !n.starts_with('.') && root.join("skills").join(n).join("SKILL.md").is_file())
        .map(|n| format!("skills/{n}/SKILL.md"))
        .collect();
    skills.sort();
    out.extend(skills);
    out
}

// ---------------------------------------------------------------- redacción

pub struct Redactor {
    literals: Vec<String>,
    email: Regex,
    patterns: Vec<Regex>,
    public_email_domains: Vec<String>,
}

impl Redactor {
    /// Patrones genéricos + valores exactos sacados de los archivos de datos personales.
    /// `public_email_domains`: dominios de email que no se redactan (config del server).
    pub fn build(root: &Path, public_email_domains: &[String]) -> Self {
        let email = Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}").unwrap();
        let patterns = [
            r"(?i)\bDNI:?\s*\d{1,2}\.?\d{3}\.?\d{3}\b",
            r"\b(?:20|23|24|27|30|33|34)-?\d{8}-?\d\b",
            r"\+?54[\s-]?9?[\s-]?(?:11|[2-9]\d{1,3})[\s-]?\d{3,4}[\s-]?\d{4}\b",
            r"\b(?:15|11)[\s-]?\d{4}[\s-]?\d{4}\b",
            r"-3\d\.\d{4,},?\s*-[56]\d\.\d{4,}",
        ]
        .iter()
        .map(|p| Regex::new(p).unwrap())
        .collect();
        let label = Regex::new(r"(?i)(dni|cuit|cuil|domicilio|direcci[oó]n|tel[eé]fono|celular|whatsapp|coordenadas|email|mail|correo)").unwrap();
        let mut lit: HashSet<String> = HashSet::new();
        for f in PII_FILES {
            let Ok(text) = std::fs::read_to_string(root.join(f)) else {
                continue;
            };
            for line in text.lines() {
                for m in email.find_iter(line) {
                    lit.insert(m.as_str().to_string());
                }
                let Some((lab, val)) = line.split_once(':') else {
                    continue;
                };
                if !label.is_match(lab) {
                    continue;
                }
                let val = val
                    .trim()
                    .trim_matches(|c| c == '*' || c == '`' || c == ' ')
                    .to_string();
                if val.len() >= 6 {
                    lit.insert(val.clone());
                    // Domicilio "Calle 123, Barrio, Ciudad": la calle sola también es dato.
                    if let Some(first) = val.split(',').next()
                        && first.chars().any(|c| c.is_ascii_digit())
                        && first.trim().len() >= 6
                    {
                        lit.insert(first.trim().to_string());
                    }
                }
            }
        }
        lit.retain(|l| {
            !public_email_domains
                .iter()
                .any(|d| l.ends_with(&format!("@{d}")))
        });
        let mut literals: Vec<String> = lit.into_iter().collect();
        literals.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b))); // largos primero; orden estable
        Redactor {
            literals,
            email,
            patterns,
            public_email_domains: public_email_domains.to_vec(),
        }
    }

    pub fn literal_count(&self) -> usize {
        self.literals.len()
    }

    pub fn redact(&self, s: &str) -> String {
        let mut out = s.to_string();
        for l in &self.literals {
            if out.contains(l.as_str()) {
                out = out.replace(l.as_str(), REDACTED);
            }
        }
        out = self
            .email
            .replace_all(&out, |c: &regex::Captures| {
                let m = &c[0];
                if self
                    .public_email_domains
                    .iter()
                    .any(|d| m.ends_with(&format!("@{d}")))
                {
                    m.to_string()
                } else {
                    REDACTED.to_string()
                }
            })
            .into_owned();
        for p in &self.patterns {
            out = p.replace_all(&out, REDACTED).into_owned();
        }
        out
    }
}

// ---------------------------------------------------------------- división

#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub line_start: usize,
    pub line_end: usize,
    pub heading: String,
    pub body: String,
}

fn is_item_start(line: &str) -> bool {
    let b = line.as_bytes();
    line.starts_with("- ") || line.starts_with("* ") || line.starts_with("+ ") || {
        let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
        digits > 0 && b.get(digits) == Some(&b'.') && b.get(digits + 1) == Some(&b' ')
    }
}

/// Divide markdown en unidades con sentido propio: cada viñeta de primer nivel
/// (con sus sub-viñetas) o cada párrafo. Los títulos no son fragmentos: se
/// guardan como contexto de los fragmentos que encabezan.
pub fn chunk_markdown(text: &str) -> Vec<Chunk> {
    let mut out = Vec::new();
    let mut heads: Vec<(usize, String)> = Vec::new();
    let mut buf: Vec<&str> = Vec::new();
    let mut start = 0usize;
    let mut in_fence = false;

    let heading_of = |heads: &Vec<(usize, String)>| {
        heads
            .iter()
            .map(|(_, h)| h.as_str())
            .collect::<Vec<_>>()
            .join(" › ")
    };
    let flush =
        |buf: &mut Vec<&str>, start: usize, heads: &Vec<(usize, String)>, out: &mut Vec<Chunk>| {
            if buf.is_empty() {
                return;
            }
            let heading = heading_of(heads);
            // Partir fragmentos largos por líneas.
            let mut cur: Vec<&str> = Vec::new();
            let mut cur_start = start;
            let mut len = 0;
            for (i, l) in buf.iter().enumerate() {
                if len + l.len() > MAX_CHUNK && !cur.is_empty() {
                    let body = cur.join("\n");
                    if body.trim().len() >= MIN_CHUNK {
                        out.push(Chunk {
                            line_start: cur_start,
                            line_end: start + i - 1,
                            heading: heading.clone(),
                            body,
                        });
                    }
                    cur.clear();
                    len = 0;
                    cur_start = start + i;
                }
                cur.push(l);
                len += l.len() + 1;
            }
            let body = cur.join("\n");
            if body.trim().len() >= MIN_CHUNK {
                out.push(Chunk {
                    line_start: cur_start,
                    line_end: start + buf.len() - 1,
                    heading,
                    body,
                });
            }
            buf.clear();
        };

    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            if buf.is_empty() {
                start = n;
            }
            buf.push(line);
            continue;
        }
        if in_fence {
            buf.push(line);
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            flush(&mut buf, start, &heads, &mut out);
            let level = 1 + rest.chars().take_while(|c| *c == '#').count();
            let title = rest.trim_start_matches('#').trim().to_string();
            heads.retain(|(l, _)| *l < level);
            heads.push((level, title));
            continue;
        }
        if line.trim().is_empty() {
            flush(&mut buf, start, &heads, &mut out);
            continue;
        }
        if is_item_start(line) {
            flush(&mut buf, start, &heads, &mut out);
        }
        if buf.is_empty() {
            start = n;
        }
        buf.push(line);
    }
    flush(&mut buf, start, &heads, &mut out);
    out.into_iter().flat_map(split_long).collect()
}

/// Un fragmento largo (típico de los resúmenes de record_knowledge) mezcla varios temas y
/// su vector queda promediado. Se parte por oraciones en ventanas de ~WINDOW caracteres;
/// cada ventana después de la primera lleva el comienzo del fragmento como contexto.
fn split_long(c: Chunk) -> Vec<Chunk> {
    if c.body.len() <= LONG_CHUNK {
        return vec![c];
    }
    // Cortes después de ". " / "; " / ":\n" / ".\n", respetando límites de char.
    let mut sentences: Vec<&str> = Vec::new();
    let b = c.body.as_str();
    let mut last = 0;
    let bytes = b.as_bytes();
    for i in 0..bytes.len().saturating_sub(1) {
        if (bytes[i] == b'.' || bytes[i] == b';') && (bytes[i + 1] == b' ' || bytes[i + 1] == b'\n')
        {
            sentences.push(&b[last..=i]);
            last = i + 1;
        }
    }
    sentences.push(&b[last..]);
    let lead: String = {
        let first = sentences.first().map(|s| s.trim()).unwrap_or("");
        let mut l: String = first.chars().take(LEAD_CHARS).collect();
        if first.chars().count() > LEAD_CHARS {
            l.push('…');
        }
        l
    };
    let mut out = Vec::new();
    let mut cur = String::new();
    let push = |cur: &mut String, out: &mut Vec<Chunk>| {
        let t = cur.trim();
        if t.len() >= MIN_CHUNK {
            let body = if out.is_empty() {
                t.to_string()
            } else {
                format!("{lead} … {t}")
            };
            out.push(Chunk {
                line_start: c.line_start,
                line_end: c.line_end,
                heading: c.heading.clone(),
                body,
            });
        }
        cur.clear();
    };
    for s in sentences {
        if cur.len() + s.len() > WINDOW && !cur.is_empty() {
            push(&mut cur, &mut out);
        }
        cur.push_str(s);
    }
    push(&mut cur, &mut out);
    if out.is_empty() { vec![c] } else { out }
}

// ---------------------------------------------------------------- índice

pub struct Knowledge {
    root: PathBuf,
    embed_url: String,
    public_email_domains: Vec<String>,
    db: Mutex<Connection>,
    http: reqwest::blocking::Client,
    redactor: Mutex<Redactor>,
    last_sync: Mutex<Option<Instant>>,
    checks: Mutex<HashMap<Uuid, (String, Instant)>>,
}

#[derive(Debug, Default, Serialize)]
pub struct SyncStats {
    pub files: usize,
    pub changed: usize,
    pub removed: usize,
    pub chunks_written: usize,
    pub embedded: usize,
}

#[derive(Debug, Serialize)]
pub struct Hit {
    pub file: String,
    pub lines: String,
    pub date: Option<String>,
    pub section: String,
    pub text: String,
    pub similarity: f32,
    pub keyword_match: bool,
}

fn emb_to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}
fn blob_to_emb(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}
fn normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
}
fn doc_input(path: &str, heading: &str, body: &str) -> String {
    // Formato recomendado por EmbeddingGemma para documentos.
    let title = if heading.is_empty() {
        path.to_string()
    } else {
        format!("{path} › {heading}")
    };
    format!("title: {title} | text: {body}")
}
fn diary_date(path: &str) -> Option<String> {
    let name = path.strip_prefix("memory/")?;
    is_diary(name).then(|| name[..10].to_string())
}

impl Knowledge {
    pub fn open(
        root: PathBuf,
        db_path: &Path,
        embed_url: String,
        public_email_domains: Vec<String>,
    ) -> Result<Self> {
        let c = Connection::open(db_path)?;
        c.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS kn_files(path TEXT PRIMARY KEY, mtime INTEGER NOT NULL, size INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS kn_chunks(
               id INTEGER PRIMARY KEY, path TEXT NOT NULL, line_start INTEGER NOT NULL, line_end INTEGER NOT NULL,
               heading TEXT NOT NULL, date TEXT, text TEXT NOT NULL, emb BLOB NOT NULL);
             CREATE INDEX IF NOT EXISTS kn_chunks_path ON kn_chunks(path);
             CREATE VIRTUAL TABLE IF NOT EXISTS kn_fts USING fts5(text, heading, tokenize='unicode61 remove_diacritics 2');
             CREATE TABLE IF NOT EXISTS kn_emb_cache(hash TEXT PRIMARY KEY, emb BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS kn_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )
        .context("creando esquema de knowledge.db (¿SQLite sin FTS5?)")?;
        let ver: Option<String> = c
            .query_row("SELECT value FROM kn_meta WHERE key='chunker'", [], |r| {
                r.get(0)
            })
            .optional()?;
        if ver.as_deref() != Some(CHUNKER_VERSION) {
            // Fuerza re-división de todo; los vectores ya calculados se reusan por caché.
            c.execute("DELETE FROM kn_files", [])?;
            c.execute(
                "INSERT OR REPLACE INTO kn_meta(key, value) VALUES ('chunker', ?1)",
                [CHUNKER_VERSION],
            )?;
        }
        let redactor = Redactor::build(&root, &public_email_domains);
        Ok(Knowledge {
            root,
            embed_url,
            public_email_domains,
            db: Mutex::new(c),
            http: reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()?,
            redactor: Mutex::new(redactor),
            last_sync: Mutex::new(None),
            checks: Mutex::new(HashMap::new()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn embed(&self, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
        let mut out = Vec::with_capacity(inputs.len());
        for batch in inputs.chunks(EMBED_BATCH) {
            let resp: serde_json::Value = self
                .http
                .post(&self.embed_url)
                .json(&serde_json::json!({ "input": batch, "model": "embeddinggemma" }))
                .send()
                .context("el servicio de embeddings no responde")?
                .error_for_status()?
                .json()?;
            let mut data: Vec<(usize, Vec<f32>)> = resp["data"]
                .as_array()
                .context("respuesta de embeddings sin data")?
                .iter()
                .map(|d| {
                    let idx = d["index"].as_u64().unwrap_or(0) as usize;
                    let mut v: Vec<f32> = d["embedding"]
                        .as_array()
                        .map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect())
                        .unwrap_or_default();
                    normalize(&mut v);
                    (idx, v)
                })
                .collect();
            data.sort_by_key(|(i, _)| *i);
            if data.len() != batch.len() {
                bail!(
                    "embeddings: pedí {} y volvieron {}",
                    batch.len(),
                    data.len()
                );
            }
            out.extend(data.into_iter().map(|(_, v)| v));
        }
        Ok(out)
    }

    /// Re-indexa solo lo que cambió (mtime/tamaño). Bloqueante: llamar desde spawn_blocking.
    pub fn sync(&self) -> Result<SyncStats> {
        let mut st = SyncStats::default();
        // Los datos personales pueden cambiar: rearmar el redactor; si cambió, reindexar todo.
        let new_red = Redactor::build(&self.root, &self.public_email_domains);
        let red_changed = {
            let mut r = self.redactor.lock().unwrap();
            let changed = r.literals != new_red.literals;
            *r = new_red;
            changed
        };
        if red_changed {
            self.db
                .lock()
                .unwrap()
                .execute("DELETE FROM kn_files", [])?;
        }

        let files = corpus(&self.root);
        st.files = files.len();
        let known: HashMap<String, (i64, i64)> = {
            let c = self.db.lock().unwrap();
            let mut s = c.prepare("SELECT path, mtime, size FROM kn_files")?;
            s.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?))))?
                .collect::<Result<_, _>>()?
        };
        let wanted: HashSet<&String> = files.iter().collect();

        // Archivos que ya no están en el corpus.
        {
            let mut c = self.db.lock().unwrap();
            let tx = c.transaction()?;
            for p in known.keys().filter(|p| !wanted.contains(p)) {
                tx.execute(
                    "DELETE FROM kn_fts WHERE rowid IN (SELECT id FROM kn_chunks WHERE path=?1)",
                    [p],
                )?;
                tx.execute("DELETE FROM kn_chunks WHERE path=?1", [p])?;
                tx.execute("DELETE FROM kn_files WHERE path=?1", [p])?;
                st.removed += 1;
            }
            tx.commit()?;
        }

        for rel in &files {
            let full = self.root.join(rel);
            let meta = std::fs::metadata(&full)?;
            let mtime = meta
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos() as i64;
            let size = meta.len() as i64;
            if known.get(rel) == Some(&(mtime, size)) {
                continue;
            }
            st.changed += 1;
            let raw = std::fs::read_to_string(&full).with_context(|| rel.clone())?;
            let chunks = {
                let r = self.redactor.lock().unwrap();
                chunk_markdown(&raw)
                    .into_iter()
                    .map(|mut c| {
                        c.body = r.redact(&c.body);
                        c.heading = r.redact(&c.heading);
                        c
                    })
                    .collect::<Vec<_>>()
            };
            let inputs: Vec<String> = chunks
                .iter()
                .map(|c| doc_input(rel, &c.heading, &c.body))
                .collect();
            let hashes: Vec<String> = inputs
                .iter()
                .map(|s| hex::encode(Sha256::digest(s.as_bytes())))
                .collect();

            // Caché por contenido: agregar una línea al diario no re-embebe el resto.
            let mut embs: Vec<Option<Vec<f32>>> = {
                let c = self.db.lock().unwrap();
                let mut s = c.prepare("SELECT emb FROM kn_emb_cache WHERE hash=?1")?;
                hashes
                    .iter()
                    .map(|h| {
                        s.query_row([h], |r| r.get::<_, Vec<u8>>(0))
                            .optional()
                            .map(|o| o.map(|b| blob_to_emb(&b)))
                    })
                    .collect::<Result<_, _>>()?
            };
            let missing: Vec<usize> = (0..embs.len()).filter(|i| embs[*i].is_none()).collect();
            if !missing.is_empty() {
                let new = self.embed(
                    &missing
                        .iter()
                        .map(|i| inputs[*i].clone())
                        .collect::<Vec<_>>(),
                )?;
                st.embedded += new.len();
                let c = self.db.lock().unwrap();
                for (i, v) in missing.into_iter().zip(new) {
                    c.execute(
                        "INSERT OR REPLACE INTO kn_emb_cache(hash, emb) VALUES (?1, ?2)",
                        params![hashes[i], emb_to_blob(&v)],
                    )?;
                    embs[i] = Some(v);
                }
            }

            let date = diary_date(rel);
            let mut c = self.db.lock().unwrap();
            let tx = c.transaction()?;
            tx.execute(
                "DELETE FROM kn_fts WHERE rowid IN (SELECT id FROM kn_chunks WHERE path=?1)",
                [rel],
            )?;
            tx.execute("DELETE FROM kn_chunks WHERE path=?1", [rel])?;
            for (ch, e) in chunks.iter().zip(embs) {
                tx.execute(
                    "INSERT INTO kn_chunks(path, line_start, line_end, heading, date, text, emb) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![rel, ch.line_start as i64, ch.line_end as i64, ch.heading, date, ch.body, emb_to_blob(&e.unwrap())],
                )?;
                let id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO kn_fts(rowid, text, heading) VALUES (?1, ?2, ?3)",
                    params![id, ch.body, ch.heading],
                )?;
                st.chunks_written += 1;
            }
            tx.execute(
                "INSERT OR REPLACE INTO kn_files(path, mtime, size) VALUES (?1,?2,?3)",
                params![rel, mtime, size],
            )?;
            tx.commit()?;
        }
        *self.last_sync.lock().unwrap() = Some(Instant::now());
        Ok(st)
    }

    /// Sincroniza si pasaron más de `max_age` desde la última vez (chequeo barato de mtimes).
    pub fn sync_if_stale(&self, max_age: Duration) -> Result<()> {
        let stale = self
            .last_sync
            .lock()
            .unwrap()
            .is_none_or(|t| t.elapsed() > max_age);
        if stale {
            self.sync()?;
        }
        Ok(())
    }

    pub fn redacted_literals(&self) -> usize {
        self.redactor.lock().unwrap().literal_count()
    }

    pub fn stats(&self) -> Result<(i64, i64)> {
        let c = self.db.lock().unwrap();
        let files = c.query_row("SELECT count(*) FROM kn_files", [], |r| r.get(0))?;
        let chunks = c.query_row("SELECT count(*) FROM kn_chunks", [], |r| r.get(0))?;
        Ok((files, chunks))
    }

    /// Búsqueda híbrida: similitud de vectores + FTS5 (BM25), fusionadas por RRF.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Hit>> {
        self.sync_if_stale(Duration::from_secs(5))?;
        let q = query.trim();
        if q.is_empty() {
            bail!("consulta vacía");
        }
        let qv = self
            .embed(&[format!("task: search result | query: {q}")])?
            .remove(0);

        let c = self.db.lock().unwrap();
        // Vectores (fuerza bruta: ~8 mil fragmentos, decenas de ms).
        let mut sims: Vec<(i64, f32)> = {
            let mut s = c.prepare("SELECT id, emb FROM kn_chunks")?;
            s.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))?
                .filter_map(|r| r.ok())
                .map(|(id, b)| {
                    let e = blob_to_emb(&b);
                    (id, e.iter().zip(&qv).map(|(a, b)| a * b).sum::<f32>())
                })
                .collect()
        };
        sims.sort_by(|a, b| b.1.total_cmp(&a.1));
        let sim_of: HashMap<i64, f32> = sims.iter().copied().collect();

        // Palabras exactas (nombres propios, puertos, rutas).
        let words: Vec<String> = q
            .split(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '-' && ch != '.')
            .map(|w| w.trim_matches(|ch: char| ch == '.' || ch == '-'))
            .filter(|w| w.chars().count() >= 3)
            .map(|w| format!("\"{}\"", w.replace('"', "")))
            .collect();
        let fts: Vec<i64> = if words.is_empty() {
            vec![]
        } else {
            let mut s = c.prepare("SELECT rowid FROM kn_fts WHERE kn_fts MATCH ?1 ORDER BY bm25(kn_fts, 1.0, 0.5) LIMIT 100")?;
            s.query_map([words.join(" OR ")], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        let fts_set: HashSet<i64> = fts.iter().copied().collect();

        let mut score: HashMap<i64, f32> = HashMap::new();
        for (rank, (id, _)) in sims.iter().take(CANDIDATES).enumerate() {
            *score.entry(*id).or_default() += 1.0 / (RRF_K + rank as f32 + 1.0);
        }
        for (rank, id) in fts.iter().enumerate() {
            *score.entry(*id).or_default() += 1.0 / (RRF_K + rank as f32 + 1.0);
        }
        // Recencia: entre los candidatos, lo más nuevo suma un término RRF con medio peso.
        // MEMORY.md y memoria/ no tienen fecha pero son el estado vigente: cuentan como hoy.
        {
            let ids: Vec<i64> = score.keys().copied().collect();
            let mut dated: Vec<(i64, String)> = Vec::new();
            let mut s = c.prepare("SELECT date FROM kn_chunks WHERE id=?1")?;
            for id in ids {
                let d = s
                    .query_row([id], |r| r.get::<_, Option<String>>(0))?
                    .unwrap_or_else(|| "9999-99-99".into());
                dated.push((id, d));
            }
            dated.sort_by(|a, b| b.1.cmp(&a.1));
            for (rank, (id, _)) in dated.iter().enumerate() {
                *score.entry(*id).or_default() += 0.5 / (RRF_K + rank as f32 + 1.0);
            }
        }
        let mut ranked: Vec<(i64, f32)> = score.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));

        let mut out = Vec::new();
        let mut s = c.prepare(
            "SELECT path, line_start, line_end, date, heading, text FROM kn_chunks WHERE id=?1",
        )?;
        // Los diarios viejos repiten bloques enteros: un texto idéntico aparece una sola vez.
        let mut seen: HashSet<String> = HashSet::new();
        for (id, _) in ranked.into_iter() {
            if out.len() >= limit {
                break;
            }
            let (path, ls, le, date, heading, text): (
                String,
                i64,
                i64,
                Option<String>,
                String,
                String,
            ) = s.query_row([id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?;
            if !seen.insert(text.trim().to_string()) {
                continue;
            }
            out.push(Hit {
                file: path,
                lines: if ls == le {
                    ls.to_string()
                } else {
                    format!("{ls}-{le}")
                },
                date,
                section: heading,
                text,
                similarity: (sim_of.get(&id).copied().unwrap_or(0.0) * 1000.0).round() / 1000.0,
                keyword_match: fts_set.contains(&id),
            });
        }
        Ok(out)
    }

    // ------------------------------------------------ check_id (búsqueda previa obligatoria)

    pub fn issue_check(&self, caller: &str) -> Uuid {
        let id = Uuid::new_v4();
        let mut m = self.checks.lock().unwrap();
        m.retain(|_, (_, t)| t.elapsed() < CHECK_TTL);
        m.insert(id, (caller.to_string(), Instant::now()));
        id
    }

    pub fn verify_check(&self, caller: &str, check_id: &str) -> Result<(), String> {
        let msg = "Primero llamá a search_knowledge con lo que vas a hacer, contale al dueño lo que encontraste (o que no hay nada) y pasá el check_id que devuelve.";
        let id =
            Uuid::parse_str(check_id.trim()).map_err(|_| format!("check_id inválido. {msg}"))?;
        let m = self.checks.lock().unwrap();
        match m.get(&id) {
            Some((c, t)) if c == caller && t.elapsed() < CHECK_TTL => Ok(()),
            Some((c, _)) if c != caller => Err(format!("ese check_id es de otro cliente. {msg}")),
            Some(_) => Err(format!("el check_id venció (dura 30 min). {msg}")),
            None => Err(format!(
                "check_id desconocido (¿se reinició el servidor?). {msg}"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn divide_por_vinetas_y_titulos() {
        let md = "# Título\n\nIntro de párrafo largo suficiente.\n\n## Sección\n- primera viñeta con texto\n  - sub viñeta que va con la primera\n- segunda viñeta con texto\n\n```\ncodigo dentro de bloque\n\nsigue el bloque\n```\n";
        let c = chunk_markdown(md);
        assert_eq!(c.len(), 4, "{c:#?}");
        assert_eq!(c[0].heading, "Título");
        assert_eq!(c[1].heading, "Título › Sección");
        assert!(c[1].body.contains("sub viñeta"));
        assert_eq!((c[1].line_start, c[1].line_end), (6, 7));
        assert!(
            c[3].body.contains("sigue el bloque"),
            "el bloque de código no se corta en la línea vacía"
        );
    }

    #[test]
    fn titulo_de_menor_nivel_reemplaza() {
        let c = chunk_markdown("# A\n## B\n- x en B con texto\n# C\n- y en C con texto\n");
        assert_eq!(c[0].heading, "A › B");
        assert_eq!(c[1].heading, "C");
    }

    #[test]
    fn ventanas_por_oraciones() {
        let frase = |i: usize| {
            format!("Oración número {i} con bastante texto para sumar largo al fragmento. ")
        };
        let line = format!(
            "- proyecto-a: resumen. {}",
            (0..30).map(frase).collect::<String>()
        );
        let c = chunk_markdown(&line);
        assert!(c.len() > 2, "{}", c.len());
        assert!(c.iter().all(|x| x.body.len() <= WINDOW + LEAD_CHARS + 120));
        assert!(
            c[1].body.starts_with("- proyecto-a: resumen."),
            "cada ventana lleva el comienzo: {}",
            c[1].body
        );
        assert!(c.iter().all(|x| x.line_start == 1 && x.line_end == 1));
    }

    #[test]
    fn parte_fragmentos_largos() {
        let long = (0..200)
            .map(|i| format!("  línea número {i} de una viñeta larguísima"))
            .collect::<Vec<_>>()
            .join("\n");
        let c = chunk_markdown(&format!("- inicio\n{long}\n"));
        assert!(c.len() > 1);
        assert!(c.iter().all(|x| x.body.len() <= MAX_CHUNK + 100));
    }

    #[test]
    fn tapa_datos_personales() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("memoria")).unwrap();
        std::fs::write(
            t.path().join("memoria/datos-personales.md"),
            "- DNI: 99.888.777\n- Domicilio: Calle Falsa 742, Barrio, Ciudad\n- Emails: alguien@ejemplo.com, equipo@example.com\n",
        )
        .unwrap();
        let r = Redactor::build(t.path(), &["example.com".to_string()]);
        let s = r.redact("vive en Calle Falsa 742 y su DNI 99.888.777; escribile a alguien@ejemplo.com o a otro@x.org, marca equipo@example.com, cel +54 9 11 5555-4444, CUIT 20-12345678-9, coords -34.598765, -58.443210");
        for leak in [
            "Calle Falsa",
            "99.888.777",
            "alguien@",
            "otro@",
            "5555",
            "12345678",
            "-34.598",
        ] {
            assert!(!s.contains(leak), "se filtró {leak}: {s}");
        }
        assert!(s.contains("equipo@example.com"));
        // IPs de Tailscale (de ejemplo) y puertos no son datos personales.
        assert_eq!(r.redact("100.64.0.10:7410"), "100.64.0.10:7410");
    }

    #[test]
    fn corpus_lista_blanca() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path();
        for d in ["memoria", "memory/dreaming/rem", "memory/.dreams"] {
            std::fs::create_dir_all(p.join(d)).unwrap();
        }
        for f in [
            "MEMORY.md",
            "USER.md",
            "AGENTS.md",
            "SOUL.md",
            "IDENTITY.md",
            "DREAMS.md",
            "BOOTSTRAP.md",
            "memoria/finanzas.md",
            "memoria/datos-personales.md",
            "memoria/seguridad-y-secretos.md",
            "memoria/MEMORY-full-2026-10-04.md",
            "memoria/host.md.bak.123",
            "memory/2026-12-07.md",
            "memory/2026-09-12-1228.md",
            "memory/notas.md",
            "memory/dreaming/rem/2026-12-02.md",
        ] {
            std::fs::write(p.join(f), "x").unwrap();
        }
        assert_eq!(
            corpus(p),
            vec![
                "MEMORY.md",
                "USER.md",
                "memoria/finanzas.md",
                "memory/2026-09-12-1228.md",
                "memory/2026-12-07.md"
            ]
        );
    }
}
