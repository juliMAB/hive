# hive

> Servidor MCP y agentes para operar tus equipos a través de Tailscale.

## Estado

- **v0.1.0** (2026-12-30): servidor MCP (Streamable HTTP), hub de agentes por WebSocket, memoria compartida con búsqueda híbrida, skills, subidas de archivos y API admin local.
- Servidor y agentes se conectan solo por Tailscale. El repo no contiene datos reales, tokens, bases ni configuración.
- Tests, build y CI en Linux y macOS.

## Próximo paso

- Publicar la primera release y ampliar las herramientas de agente expuestas por MCP (lectura/listado de archivos y comandos con lista blanca).

## Roadmap

- Agente para Windows.
- Más operaciones sobre equipos, siempre con validación en el agente.
- OAuth/Cloudflare como opción para clientes MCP fuera de la tailnet.
- Documentación en inglés.

## Documentación

- [README](README.md) — descripción, instalación, configuración, arquitectura y seguridad.
- [docs/spec.md](docs/spec.md) — documento de diseño original.
- [CHANGELOG](CHANGELOG.md) · [SECURITY](SECURITY.md) · [CONTRIBUTING](CONTRIBUTING.md).
