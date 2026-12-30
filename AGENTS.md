# AGENTS — hive

Guía para agentes de IA y desarrolladores que trabajen en este repositorio.

## Qué es

`hive` es un workspace Rust con tres crates:

- `hive-protocol`: tipos y protocolo de mensajes (JSON por WebSocket).
- `hive-server`: servidor MCP (Streamable HTTP), hub de agentes (WebSocket), API admin local, índice de memoria, skills y subidas.
- `hive-agent`: agente liviano por equipo; valida rutas y ejecuta operaciones locales.

El repositorio contiene **código, plantillas y documentación**. La configuración real, los tokens, las bases de datos y la memoria viven **fuera del repo**; ver la sección "Dónde viven los datos" en el [README](README.md).

## Cómo se corre

```bash
export PATH=$HOME/.cargo/bin:$PATH
cargo test
cargo build --release

# registrar un equipo (imprime el token una sola vez; guardarlo mode 600 en el equipo)
target/release/hive-server add-device equipo-ejemplo
# token para un cliente MCP
target/release/hive-server add-client cliente-ejemplo

# servidor: lee ~/.config/hive/server.toml (o --config <archivo>)
target/release/hive-server serve

# agente en cada equipo
target/release/hive-agent --config ~/.config/hive/agent.toml
```

Plantillas: `deploy/server.example.toml`, `deploy/agent.example.toml`, `deploy/systemd/hive-server.service`, `deploy/launchd/com.hive.agent.plist`.

## Configuración

`~/.config/hive/server.toml` (fuera del repo, mode 600). Claves:

- `agent_listen`, `admin_listen`, `mcp_tailnet_listen`: direcciones de escucha. `admin_listen` tiene que ser loopback y el listener de agentes solo va en la IP de Tailscale.
- `mcp_allowed_hosts`: hosts aceptados en el header `Host` de `/mcp` (protección contra DNS rebinding).
- `data_dir`: estado en disco (`hive.db`, `knowledge.db`, temporales). Por defecto, el directorio de estado del usuario.
- `memory_dir`: raíz de la memoria compartida en markdown. Por defecto `~/.local/share/hive/memory`. **No** se versiona.
- `embed_url`: endpoint compatible con OpenAI `/v1/embeddings` para la búsqueda semántica. Por defecto `http://127.0.0.1:8097/v1/embeddings`.
- `projects_registry`: registro JSON de proyectos válidos para `upload_file`. Por defecto `~/proyectos/registro.json`.
- `notify_cmd`: comando opcional de aviso al dueño (se le agrega el texto al final). Vacío = sin aviso.
- `delegate_cmd`: comando opcional para delegar skills con `runs_on: server`; se le agregan `--session-id`, `--timeout` y `--message`. Vacío = sin delegación.
- `note_cmd`: comando opcional para anotar en el diario (se le agrega el texto al final). Vacío = escribe directo en `memory_dir/memory/AAAA-MM-DD.md`.
- `public_email_domains`: dominios de email que no se redactan al indexar la memoria. Vacío = se redactan todos.

Las rutas configuradas aceptan un `~` inicial. Los valores reales y los tokens (`~/.config/hive/*.token`, mode 600) nunca van al repo.

## Memoria compartida

- El índice (`knowledge.db`) es derivado y descartable: se rearma solo desde los archivos de `memory_dir`.
- Corpus por lista blanca: `MEMORY.md`, `USER.md`, `ORDEN-EQUIPO.md`, `conclusiones.md`, `memoria/*.md`, diarios `memory/AAAA-MM-DD*.md` y skills activas.
- Los archivos `memoria/datos-personales.md` y `memoria/seguridad-y-secretos.md` quedan fuera del corpus y se usan para tapar valores personales antes de indexar.
- `record_knowledge` anota en el diario (vía `note_cmd` o fallback) y reindexa.
- `upload_file` guarda en `memory_dir/archivos/<proyecto>/AAAA-MM-DD-<nombre>`, deduplica por SHA-256 y no pisa archivos.
- Las skills viven en `memory_dir/skills/<nombre>/SKILL.md` (plano, con `category` en el frontmatter).

## Seguridad (invariantes)

- El listener de agentes escucha solo en Tailscale; nunca en loopback ni en `0.0.0.0`.
- La API admin (`/v1/*`) existe solo en loopback; en la tailnet solo se monta `/mcp`.
- `/mcp` valida el header `Host` contra `mcp_allowed_hosts`.
- Los tokens son aleatorios (32 bytes), se imprimen una sola vez y en la DB solo se guarda su SHA-256.
- La validación de rutas vive en el **agente** (`crates/hive-agent/src/sandbox.rs`): no moverla al servidor.
- No hay borrado de archivos.
- Los secretos, tokens, bases, memorias y configuraciones reales viven fuera del repo. `.gitignore` excluye `*.token`, `*.db`, `/target` y la carpeta local de auditoría.

## Herramientas MCP

- `list_devices`, `create_file`
- `search_knowledge`, `record_knowledge`
- `upload_file`
- `skill_list`, `skill_view`, `skill_manage`, `skill_find`
- `delegate_task`

## Pruebas y estilo

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

CI corre formateo, clippy, tests y build en Linux y macOS. Ver `CONTRIBUTING.md`.

## Documentación

- `README.md`: qué es, cómo funciona, instalación, configuración, seguridad y dónde viven los datos.
- `docs/spec.md`: diseño original.
- `SECURITY.md`, `CONTRIBUTING.md`, `CHANGELOG.md`.
