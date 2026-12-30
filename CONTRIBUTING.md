# Contribuir

Gracias por querer colaborar con hive. Este proyecto es un workspace Rust pequeño; las contribuciones chicas y bien probadas son bienvenidas.

## Requisitos

- Rust 1.85 o superior (edición 2024) y Cargo.
- Git.
- Para probar la red: Linux o macOS con Tailscale (opcional para tests unitarios).

## Desarrollo

```bash
git clone https://github.com/juliMAB/hive.git
cd hive
cargo test --workspace
cargo build --release
```

Antes de abrir un pull request:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

La CI corre esas verificaciones en Linux y macOS.

## Cómo trabajar

1. Abrí un issue para cambios grandes o de diseño antes de escribir código.
2. Hacé un fork o una rama corta desde `main`.
3. Mantené el cambio enfocado: un tema por pull request.
4. Agregá o actualizá tests cuando cambie el comportamiento.
5. Actualizá `README.md`, `AGENTS.md` o `docs/` si cambia la configuración o el uso.
6. Escribí mensajes de commit claros y en imperativo.

## Convenciones

- **Rust**: `cargo fmt` y `cargo clippy` sin warnings. No agregues dependencias sin justificarlo.
- **Idioma**: el código, los tests y la documentación están en español por ahora; el README en inglés es parte del roadmap.
- **Datos y secretos**: no incluyas tokens, contraseñas, IPs reales, hostnames, usuarios, emails personales ni el contenido de una memoria real en el código, los tests, los ejemplos o las capturas. Usá placeholders (`100.64.0.10`, `equipo-ejemplo`, `<token>`, `example.com`).
- **Seguridad**: la validación de rutas vive en el agente. No muevas esa lógica al servidor ni debilites las invariantes de `AGENTS.md`.
- **Tests**: los datos de prueba deben ser ficticios (`Calle Falsa`, `99.888.777`, etc.).
- **Licencia**: al contribuir aceptás que tu aporte se publique bajo la licencia MIT de este repositorio.

## Reportar problemas de seguridad

No abras un issue público: seguí [SECURITY.md](SECURITY.md).
