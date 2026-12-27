# Reglas del repo

- Responde al dueño en español.
- **La versión 21 está a medias:** empieza por `docs/CONTINUAR-V21.md` (qué está hecho, qué falta y en qué orden).
- Lee `docs/CUARENTENA.md` antes de tocar nada: qué hemos añadido, qué es aproximado, qué falta y cómo se prueba.
- **Nunca** subas material del juego: código decompilado, Lua, texturas, mapas, sonidos ni datos sacados de ellos. Lo
  local va en `local/`, que git ignora.
- El motor es 100 % Rust al ejecutarse: sin JVM, sin puente a Java y sin Lua en C.
- No copies código de Majestic/Horizon (`launch`): es LGPL y esto es MIT. Mirar cómo lo resuelve, sí.
- No digas que algo funciona en el juego si solo pasa las pruebas. Las pruebas de aquí no llevan el juego.
- Antes de dar un cambio del motor por bueno: `cargo test --workspace`. Del launcher: `cargo test` en `launcher/` y
  una captura de lo que cambie.
- Una mejora de rendimiento se mide antes y después (`docs/CUARENTENA.md`, «Medir»).
- El `.exe` lo compila y publica GitHub Actions desde `main`; no subas binarios al repositorio.
