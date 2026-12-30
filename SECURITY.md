# Seguridad

## Versiones soportadas

| Versión | Soporte |
| --- | --- |
| 0.1.x | Sí |

## Reportar una vulnerabilidad

No abras un issue público para reportar una vulnerabilidad.

Usá **Security → Report a vulnerability** en la pestaña *Security* de este repositorio (GitHub Security Advisories). Si el reporte es aceptado, se coordina la divulgación.

Incluí, si es posible:

- descripción del problema y su impacto;
- pasos para reproducirlo o una prueba de concepto;
- versión de hive y sistema operativo;
- cualquier mitigación sugerida.

No incluyas tokens, direcciones reales, datos personales ni el contenido de tu memoria.

## Modelo de seguridad

hive está pensado para correr en una red privada de Tailscale:

- El listener de agentes escucha solo en la IP de Tailscale; nunca en loopback ni en `0.0.0.0`.
- La API admin (`/v1/*`) escucha solo en loopback; en la tailnet se monta únicamente `/mcp`.
- `/mcp` exige un token por cliente y valida el header `Host` contra `mcp_allowed_hosts`.
- Los tokens son aleatorios (32 bytes), se imprimen una sola vez y en la base solo se guarda su SHA-256.
- La validación de rutas se hace en el agente (`crates/hive-agent/src/sandbox.rs`), no en el servidor.
- No hay operaciones de borrado.
- Los datos personales se redactan antes de indexar; `public_email_domains` permite excluir dominios públicos de la redacción.
- El repositorio no contiene credenciales, bases, memorias ni configuración real. Si encontrás algo que parezca un secreto versionado, reportalo de forma privada.

## Buenas prácticas de despliegue

- Configurá `server.toml` (mode 600) y los tokens (`*.token`, mode 600) fuera del repo.
- No expongas `admin_listen` ni el listener de agentes a internet.
- Si un token se filtra, revocalo con `hive-server remove-client <nombre>` o `remove-device <nombre>` y generá uno nuevo.
- Mantené Tailscale actualizado y usá ACLs para limitar qué equipos pueden alcanzar el servidor.
- Revisá los avisos de Dependabot y mantené las dependencias al día.

## Alcance

Quedan fuera de alcance los problemas derivados de una instalación expuesta a internet, de configuraciones inseguras del usuario o de vulnerabilidades en dependencias de terceros (reportalas a su proyecto).
