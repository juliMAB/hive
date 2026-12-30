# Proyecto: hive (servidor MCP central + agentes por equipo)

> Documento de diseño original. El estado actual, la instalación y la configuración están en el [README](../README.md).

## Objetivo
Construir un sistema que permita a cualquier sesión de Claude (web, app, voz, Claude Code) actuar sobre mis equipos. Ejemplo: le digo a Claude "creame un archivo de texto en el escritorio de la Mac" y eso se ejecuta realmente en la Mac.

## Contexto de mi entorno
- Este equipo (donde estás corriendo) es mi servidor central. Tiene acceso a todo mi entorno.
- Todos mis equipos (laptops, PC Windows, etc.) están conectados entre sí por **Tailscale**.
- La exposición a internet se va a hacer con **Cloudflare** (Cloudflare Tunnel). Nada se expone fuera de eso.
- Lenguaje: **Rust**.

## Arquitectura
Flujo de un pedido:

```
Claude (claude.ai)
   │  MCP sobre HTTPS (Streamable HTTP)
   ▼
Cloudflare Tunnel
   ▼
[hive-server] — servidor MCP central, en este equipo
   │  conexión persistente sobre Tailscale (WebSocket)
   ▼
[hive-agent] — agente liviano en cada equipo (Mac, etc.)
   │  ejecuta la acción localmente
   ▼
respuesta vuelve por el mismo camino hasta Claude
```

### Componente 1: `hive-server` (este equipo)
- Servidor MCP remoto usando transporte **Streamable HTTP**. Usar el SDK oficial de MCP para Rust (`rmcp`) si está maduro; si no, implementar el protocolo con `axum`.
- Escucha solo en localhost; Cloudflare Tunnel lo publica.
- Mantiene un registro de agentes conectados (nombre del equipo, SO, última señal de vida, estado en línea/fuera de línea).
- Recibe una llamada de herramienta, la enruta al agente del equipo indicado, espera la respuesta con timeout y la devuelve.
- Autenticación hacia Claude: implementar **OAuth 2.1 según la especificación de autorización de MCP** (es lo que pide claude.ai para conectores personalizados). Usuario único: yo.

### Componente 2: `hive-agent` (cada equipo)
- Binario único, multiplataforma (macOS primero, después Windows y Linux).
- **El agente inicia la conexión hacia el servidor** por la IP/nombre de Tailscale y la mantiene abierta (WebSocket con reconexión automática y heartbeat). El agente no abre puertos de escucha.
- Se autentica ante el servidor con un token propio por equipo.
- Corre como servicio: `launchd` en macOS, servicio de Windows, `systemd` en Linux.
- Archivo de configuración local por equipo con:
  - nombre del equipo
  - rutas permitidas (ej. `~/Desktop`, `~/Documents`, `~/proyectos`)
  - comandos permitidos (lista blanca)
- Todo lo que esté fuera de la configuración se rechaza en el agente, aunque el servidor lo pida.

## Herramientas MCP (primera versión)
1. `list_devices` — equipos conectados y su estado.
2. `create_file(device, path, content)` — crear archivo de texto.
3. `create_directory(device, path)`
4. `read_file(device, path)` — con límite de tamaño.
5. `list_directory(device, path)`
6. `run_command(device, command, args)` — solo comandos de la lista blanca del equipo, con timeout.

Detalles:
- Aceptar rutas con `~` y alias simples como "escritorio" → `~/Desktop`.
- Normalizar y validar rutas (bloquear `..` y enlaces simbólicos que salgan de las rutas permitidas).
- Sin borrado de archivos en la primera versión.
- Las descripciones de cada herramienta tienen que ser claras para que Claude sepa cuándo usarlas y qué equipo elegir.

## Memoria compartida y confirmación previa
Quiero que hive tenga una memoria común, para no repetir trabajo entre equipos ni entre agentes.

- `hive-server` guarda un registro central de lo que se habló y se hizo en cualquier equipo de mi red: proyectos, tareas, archivos creados, decisiones, con fecha, equipo y agente de origen (Claude web, Claude Code, otro agente local, etc.).
- Herramientas MCP nuevas:
  - `search_knowledge(query)` — busca en el registro si algo parecido ya existe o ya se habló. Búsqueda por texto primero; búsqueda semántica más adelante.
  - `record_knowledge(topic, summary, device, source, links)` — registra lo hecho o decidido.
- **Regla obligatoria, antes de cualquier tarea nueva:** el agente primero llama a `search_knowledge`. Si encuentra algo relacionado, me lo dice ("esto ya lo hablaste con Claude Code en la Mac el día X, quedó así") y me pide confirmación: seguir con eso, retomarlo o empezar de cero. Si no encuentra nada, lo dice y sigue.
- Después de terminar una tarea, el agente la registra con `record_knowledge`.
- Esta regla tiene que estar en las instrucciones del servidor MCP y en la descripción de las herramientas, para que cualquier Claude que se conecte la siga sin que yo la repita.
- Los agentes de cada equipo (por ejemplo Claude Code en la Mac) también tienen que poder consultar y escribir en este registro, conectándose al mismo servidor MCP.

## Seguridad (obligatorio)
- Ningún componente expuesto a internet salvo el servidor MCP, y solo a través de Cloudflare.
- Comunicación servidor↔agentes solo por Tailscale.
- Registro (log) de cada acción: fecha, herramienta, equipo, parámetros, resultado.
- Lista blanca en el agente, no solo en el servidor.
- Secretos y tokens fuera del repositorio.

## Plan de trabajo
1. Proponeme la estructura del workspace de Cargo (`hive-server`, `hive-agent`, `hive-protocol` compartido) y el protocolo de mensajes servidor↔agente. Esperá mi visto bueno.
2. Implementar servidor y agente con `list_devices` y `create_file`, probando primero en red local por Tailscale sin MCP.
3. Agregar la capa MCP y probarla con MCP Inspector.
4. Agregar OAuth y publicar por Cloudflare Tunnel.
5. Instalar el agente en la Mac como servicio.
6. Conectarlo en claude.ai como conector personalizado y probar: "creame un archivo hola.txt en el escritorio de la Mac".
7. Agregar la memoria compartida (`search_knowledge` y `record_knowledge`) con la regla de confirmación previa, y conectar Claude Code de la Mac al mismo servidor.
8. Sumar el resto de las herramientas y equipos.

Al terminar cada fase, contame qué quedó hecho, cómo probarlo y qué decisiones tomaste.
