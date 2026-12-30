<p align="center">
  <img src="assets/banner.svg" alt="hive — servidor MCP y agentes por Tailscale" width="100%">
</p>

<p align="center">
  <a href="https://github.com/juliMAB/hive/actions/workflows/ci.yml"><img src="https://github.com/juliMAB/hive/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/licencia-MIT-f59e0b.svg" alt="Licencia MIT"></a>
  <img src="https://img.shields.io/badge/Rust-1.85%2B-dea584?logo=rust&logoColor=white" alt="Rust 1.85+">
  <img src="https://img.shields.io/badge/MCP-Streamable%20HTTP-6f42c1" alt="MCP Streamable HTTP">
</p>

# hive

**Servidor MCP y agentes para operar tus equipos a través de Tailscale.**

`hive` te permite manejar archivos y tareas en tus máquinas desde un cliente MCP (Claude, Claude Code o cualquier cliente compatible), sin exponer puertos a internet. El servidor habla **MCP sobre Streamable HTTP** y los agentes de cada equipo se conectan a él por **WebSocket sobre Tailscale**.

> **El repositorio es solo código.** La memoria que se consulta, los archivos binarios subidos, las bases de datos, los tokens y la configuración real viven **fuera del repo**, en tu infraestructura. Ver [Dónde viven los datos](#dónde-viven-los-datos).

## Cómo funciona

<p align="center">
  <img src="assets/architecture.svg" alt="Arquitectura de hive: el repositorio contiene código; el runtime y los datos viven fuera" width="100%">
</p>

1. Un cliente MCP se conecta a `hive-server` (HTTP, con un token por cliente).
2. `hive-server` enruta los pedidos a los agentes conectados por WebSocket (solo Tailscale).
3. `hive-agent` valida la ruta y ejecuta la operación local dentro de las raíces permitidas.
4. La memoria compartida se indexa desde `memory_dir` en `knowledge.db` (índice híbrido: vectores + FTS5), usando el endpoint de embeddings que configures (por defecto, local). El índice no se versiona.

## Dónde viven los datos

| En el repositorio (público) | Fuera del repositorio (tu infraestructura) |
| --- | --- |
| Código Rust de `hive-server`, `hive-agent`, `hive-protocol` | `~/.config/hive/server.toml`: listeners, hosts, comandos |
| Plantillas `deploy/*.example.toml` y `deploy/` | `~/.config/hive/*.token` (modo 600) |
| Documentación, diagramas, tests y CI | `~/.local/state/hive/`: `hive.db`, `knowledge.db` |
| Placeholders (`100.64.0.10`, `hive-server`, `equipo-ejemplo`) | `memory_dir/`: memoria markdown, diarios, skills y `archivos/` |
| | `agente.toml` + token en cada equipo |

**Nada de lo que se consulta está versionado:** ni la memoria, ni los archivos binarios subidos, ni los índices, ni los tokens. El repo se puede publicar sin exponer datos; cada instalación arma su propio estado local.

## Herramientas MCP

| Herramienta | Qué hace |
| --- | --- |
| `list_devices` | Lista los equipos conectados, su estado, sistema, hostname y rutas permitidas. |
| `search_knowledge` | Busca en la memoria compartida. Devuelve fragmentos y un `check_id`; es obligatoria antes de operar sobre equipos. |
| `record_knowledge` | Registra una decisión o tarea en el diario y reindexa la memoria. |
| `create_file` | Crea un archivo de texto en un equipo (la ruta se valida en el agente). No pisa archivos salvo `overwrite=true`. |
| `upload_file` | Sube texto o binario (base64, en partes) a `memory_dir/archivos/<proyecto>/`; deduplica por SHA-256. |
| `skill_list` / `skill_view` | Lista y lee skills compartidas (`SKILL.md`). |
| `skill_manage` | Crea o mejora skills. Las nuevas quedan pendientes de aprobación. |
| `skill_find` | Busca skills por significado. |
| `delegate_task` | Delega una skill con `runs_on: server` a un agente local configurado (`delegate_cmd`). |

El detalle de cada herramienta está en `crates/hive-server/src/mcp.rs`.

## Instalación rápida

Requisitos: Linux o macOS, Rust 1.85+, Git y, para la red, Tailscale. Para la búsqueda de memoria, un endpoint de embeddings compatible con OpenAI (`POST /v1/embeddings`).

```bash
git clone https://github.com/juliMAB/hive.git
cd hive
cargo build --release
```

**1. Configurar el servidor** (fuera del repo, mode 600):

```bash
mkdir -p ~/.config/hive
cp deploy/server.example.toml ~/.config/hive/server.toml
chmod 600 ~/.config/hive/server.toml
# Editar: agent_listen, admin_listen, mcp_tailnet_listen, mcp_allowed_hosts,
# memory_dir, embed_url, etc. Las IPs y hosts de ejemplo son placeholders.
```

**2. Preparar la memoria** (opcional para probar; vacía si no tenés contenido):

```bash
mkdir -p ~/hive-memory
# memory_dir = "~/hive-memory" en server.toml
```

La búsqueda necesita un endpoint de embeddings. Por defecto se usa `http://127.0.0.1:8097/v1/embeddings` con el modelo `embeddinggemma`; podés apuntar `embed_url` a otro servicio compatible. Sin endpoint, el índice de memoria no se puede armar ni consultar.

**3. Registrar equipo y cliente** (cada token se imprime una sola vez):

```bash
./target/release/hive-server add-device equipo-ejemplo
./target/release/hive-server add-client cliente-ejemplo
```

**4. Levantar el servidor:**

```bash
./target/release/hive-server serve
```

**5. Instalar el agente en cada equipo** y copiar `hive-agent` + `agent.toml`:

```bash
# en el equipo destino
mkdir -p ~/.config/hive
# agent.toml: server_url = "ws://<IP-tailnet-del-servidor>:7411/agent"
#             token_file = "~/.config/hive/agent.token"   (mode 600)
hive-agent --config ~/.config/hive/agent.toml
```

Plantillas de servicio: `deploy/systemd/hive-server.service` y `deploy/launchd/com.hive.agent.plist`.

**6. Conectar el cliente MCP:**

```bash
claude mcp add --transport http hive http://<IP-tailnet>:7410/mcp \
  --header "Authorization: Bearer <token-del-cliente>"
```

Cualquier cliente MCP con Streamable HTTP sirve; también podés usar el MCP Inspector para probar `tools/list`.

## Configuración

`~/.config/hive/server.toml` (o `--config <archivo>`). Las rutas aceptan `~` inicial.

| Clave | Default | Descripción |
| --- | --- | --- |
| `agent_listen` | placeholder `100.64.0.10:7411` | IP de Tailscale y puerto del listener de agentes. |
| `admin_listen` | `127.0.0.1:7410` | API admin y MCP local; tiene que ser loopback. |
| `mcp_tailnet_listen` | placeholder `100.64.0.10:7410` | `/mcp` en la tailnet. Vacío = desactivado. |
| `mcp_allowed_hosts` | placeholders | Hosts aceptados en el header `Host` de `/mcp` (anti DNS rebinding). |
| `data_dir` | state dir + `/hive` | `hive.db`, `knowledge.db` y temporales. |
| `memory_dir` | data dir + `/hive/memory` | Raíz de la memoria compartida (markdown, skills, archivos). |
| `embed_url` | `http://127.0.0.1:8097/v1/embeddings` | Endpoint compatible con OpenAI para embeddings. |
| `projects_registry` | `~/proyectos/registro.json` | Proyectos válidos para `upload_file`. |
| `notify_cmd` | vacío | Comando de aviso al dueño (se le agrega el texto al final). |
| `delegate_cmd` | vacío | Comando para delegar skills `runs_on: server`; recibe `--session-id`, `--timeout`, `--message`. |
| `note_cmd` | vacío | Comando para anotar en el diario; vacío = escribe directo en `memory_dir/memory/AAAA-MM-DD.md`. |
| `public_email_domains` | vacío | Dominios de email que no se redactan al indexar. Vacío = se redactan todos. |

El config real y los tokens nunca van al repo. `deploy/server.example.toml` muestra todas las claves.

## Memoria compartida

- El índice (`knowledge.db`) es **derivado y descartable**: se rearma solo desde `memory_dir`.
- Corpus por lista blanca: `MEMORY.md`, `USER.md`, `ORDEN-EQUIPO.md`, `conclusiones.md`, `memoria/*.md`, diarios `memory/AAAA-MM-DD*.md` y skills activas.
- `memoria/datos-personales.md` y `memoria/seguridad-y-secretos.md` quedan fuera del corpus y alimentan el redactor de datos personales.
- `record_knowledge` escribe en el diario (vía `note_cmd` o fallback) y reindexa.
- Las subidas van a `memory_dir/archivos/<proyecto>/AAAA-MM-DD-<nombre>`; se deduplican por SHA-256 y no se pisan.

## Seguridad

- El listener de agentes escucha **solo en Tailscale**; nunca en loopback ni en `0.0.0.0`.
- La API admin (`/v1/*`) existe solo en loopback; en la tailnet solo se monta `/mcp`.
- `/mcp` valida `Host` contra `mcp_allowed_hosts`.
- Tokens aleatorios de 32 bytes, impresos una sola vez; en la base solo se guarda su SHA-256.
- La validación de rutas vive en el agente (`crates/hive-agent/src/sandbox.rs`), no en el servidor.
- No hay borrado de archivos.
- Los datos personales se redactan antes de indexar; `public_email_domains` permite dejar dominios públicos sin tapar.
- El repo no contiene credenciales, bases, memorias ni configuración real. Ver [SECURITY.md](SECURITY.md).

## Estructura

```text
crates/
  hive-protocol/   protocolo y tipos compartidos
  hive-server/     servidor MCP, hub de agentes, memoria, skills, subidas, API admin
  hive-agent/      agente por equipo: sandbox de rutas y operaciones locales
deploy/            ejemplos de config y plantillas systemd/launchd
docs/              diseño original
assets/            banner y diagrama de arquitectura
.github/           CI, templates y dependabot
```

## Desarrollo

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
```

CI corre esas verificaciones en Linux y macOS. Ver [CONTRIBUTING.md](CONTRIBUTING.md).

## Roadmap

- Más operaciones de agente expuestas por MCP (lectura y listado de archivos, comandos con lista blanca).
- Agente para Windows.
- OAuth/Cloudflare opcional para clientes MCP fuera de la tailnet.
- Documentación en inglés.

Cambios por versión en [CHANGELOG.md](CHANGELOG.md).

## Licencia

[MIT](LICENSE) © 2026 [juliMAB](https://github.com/juliMAB).
