use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::path::Path;
use std::sync::Mutex;

pub struct Db(Mutex<Connection>);

#[derive(Clone, Copy)]
pub enum Table {
    Devices,
    Clients,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceRow {
    pub name: String,
    pub os: Option<String>,
    pub hostname: Option<String>,
    pub agent_version: Option<String>,
    pub last_seen: Option<i64>,
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let c = Connection::open(path)?;
        c.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS devices(
               name TEXT PRIMARY KEY,
               token_sha256 TEXT NOT NULL UNIQUE,
               os TEXT, hostname TEXT, agent_version TEXT,
               last_seen INTEGER,
               created_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS audit(
               id INTEGER PRIMARY KEY,
               ts INTEGER NOT NULL,
               tool TEXT NOT NULL,
               device TEXT,
               caller TEXT NOT NULL,
               params TEXT NOT NULL,
               ok INTEGER NOT NULL,
               result TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS audit_ts ON audit(ts);
             CREATE TABLE IF NOT EXISTS clients(
               name TEXT PRIMARY KEY,
               token_sha256 TEXT NOT NULL UNIQUE,
               created_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS uploads(
               sha256 TEXT PRIMARY KEY,
               path TEXT NOT NULL,
               bytes INTEGER NOT NULL,
               caller TEXT NOT NULL,
               created_at INTEGER NOT NULL);",
        )?;
        Ok(Db(Mutex::new(c)))
    }

    pub fn add_device(&self, name: &str, token_sha256: &str) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT INTO devices(name, token_sha256, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(name) DO UPDATE SET token_sha256 = excluded.token_sha256",
            params![name, token_sha256, now()],
        )?;
        Ok(())
    }

    /// Clientes MCP (Claude Code en la Mac, etc.). Mismo esquema que equipos.
    pub fn add_client(&self, name: &str, token_sha256: &str) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT INTO clients(name, token_sha256, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(name) DO UPDATE SET token_sha256 = excluded.token_sha256",
            params![name, token_sha256, now()],
        )?;
        Ok(())
    }

    /// Borra un equipo o cliente (revoca su token). Devuelve si existía.
    pub fn remove(&self, table: Table, name: &str) -> Result<bool> {
        let sql = match table {
            Table::Devices => "DELETE FROM devices WHERE name = ?1",
            Table::Clients => "DELETE FROM clients WHERE name = ?1",
        };
        Ok(self.0.lock().unwrap().execute(sql, [name])? > 0)
    }

    /// Clientes con fecha de alta (unix), para el panel.
    pub fn clients_detail(&self) -> Result<Vec<(String, i64)>> {
        let c = self.0.lock().unwrap();
        let mut st = c.prepare("SELECT name, created_at FROM clients ORDER BY name")?;
        let v = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(v)
    }

    pub fn exists(&self, table: Table, name: &str) -> Result<bool> {
        let sql = match table {
            Table::Devices => "SELECT 1 FROM devices WHERE name = ?1",
            Table::Clients => "SELECT 1 FROM clients WHERE name = ?1",
        };
        Ok(self
            .0
            .lock()
            .unwrap()
            .query_row(sql, [name], |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub fn clients(&self) -> Result<Vec<String>> {
        let c = self.0.lock().unwrap();
        let mut st = c.prepare("SELECT name FROM clients ORDER BY name")?;
        let v = st
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(v)
    }

    pub fn client_by_token(&self, token_sha256: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .query_row(
                "SELECT name FROM clients WHERE token_sha256 = ?1",
                [token_sha256],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn device_by_token(&self, token_sha256: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .query_row(
                "SELECT name FROM devices WHERE token_sha256 = ?1",
                [token_sha256],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn touch(&self, name: &str, os: &str, hostname: &str, version: &str) -> Result<()> {
        self.0.lock().unwrap().execute(
            "UPDATE devices SET os=?2, hostname=?3, agent_version=?4, last_seen=?5 WHERE name=?1",
            params![name, os, hostname, version, now()],
        )?;
        Ok(())
    }

    pub fn seen(&self, name: &str) -> Result<()> {
        self.0.lock().unwrap().execute(
            "UPDATE devices SET last_seen=?2 WHERE name=?1",
            params![name, now()],
        )?;
        Ok(())
    }

    pub fn devices(&self) -> Result<Vec<DeviceRow>> {
        let c = self.0.lock().unwrap();
        let mut st = c.prepare(
            "SELECT name, os, hostname, agent_version, last_seen FROM devices ORDER BY name",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(DeviceRow {
                    name: r.get(0)?,
                    os: r.get(1)?,
                    hostname: r.get(2)?,
                    agent_version: r.get(3)?,
                    last_seen: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Ruta (relativa al directorio de memoria) de un archivo ya subido con ese contenido.
    pub fn upload_by_sha(&self, sha256: &str) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .query_row(
                "SELECT path FROM uploads WHERE sha256 = ?1",
                [sha256],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn add_upload(&self, sha256: &str, path: &str, bytes: usize, caller: &str) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT INTO uploads(sha256, path, bytes, caller, created_at) VALUES (?1,?2,?3,?4,?5)
             ON CONFLICT(sha256) DO UPDATE SET path = excluded.path, bytes = excluded.bytes, caller = excluded.caller, created_at = excluded.created_at",
            params![sha256, path, bytes as i64, caller, now()],
        )?;
        Ok(())
    }

    pub fn audit(
        &self,
        tool: &str,
        device: Option<&str>,
        caller: &str,
        params: &serde_json::Value,
        ok: bool,
        result: &serde_json::Value,
    ) {
        let r = self.0.lock().unwrap().execute(
            "INSERT INTO audit(ts, tool, device, caller, params, ok, result) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![now(), tool, device, caller, params.to_string(), ok, result.to_string()],
        );
        if let Err(e) = r {
            tracing::error!("no pude escribir auditoría: {e}");
        }
    }
}
