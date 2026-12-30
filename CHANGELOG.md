# Changelog

Todos los cambios notables de este proyecto se documentan en este archivo.

El formato sigue [Keep a Changelog](https://keepachangelog.com/es-ES/1.1.0/) y el versionado usa [Semantic Versioning](https://semver.org/lang/es/).

## [0.1.0] - 2026-12-30

Primera versión pública.

### Agregado

- `hive-server`: servidor MCP sobre Streamable HTTP, hub de agentes por WebSocket y API admin local.
- `hive-agent`: agente por equipo con sandbox de rutas y lista blanca de comandos.
- `hive-protocol`: tipos y protocolo de mensajes compartidos.
- Herramientas MCP: `list_devices`, `create_file`, `search_knowledge`, `record_knowledge`, `upload_file`, `skill_list`, `skill_view`, `skill_manage`, `skill_find` y `delegate_task`.
- Memoria compartida con búsqueda híbrida (vectores + FTS5), corpus por lista blanca y redacción de datos personales.
- Skills en markdown con flujo de aprobación y delegación opcional a un agente local.
- Subida de archivos en partes con deduplicación por SHA-256.
- Autenticación por tokens por cliente/equipo, con solo el hash SHA-256 en la base.
- Configuración fuera del repositorio (`~/.config/hive/server.toml`), con `memory_dir`, `note_cmd` y `public_email_domains` configurables.
- CI en Linux y macOS, plantillas de issues/PR, política de seguridad y documentación en español.

### Seguridad

- El listener de agentes escucha solo en Tailscale; la API admin solo en loopback.
- Validación del header `Host` en `/mcp`; validación de rutas en el agente; sin borrado de archivos.
- El repositorio no contiene datos reales, tokens, bases, memorias ni configuración.

[0.1.0]: https://github.com/juliMAB/hive/releases/tag/v0.1.0
