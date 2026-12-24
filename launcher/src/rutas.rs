//! Las carpetas del launcher y las del juego.
use std::path::PathBuf;

/// Donde el launcher guarda lo suyo: ajustes, motor y registros. `CUARENTENA_CASA` la cambia (pruebas).
pub fn launcher() -> PathBuf {
    if let Some(p) = std::env::var_os("CUARENTENA_CASA") {
        return PathBuf::from(p);
    }
    let casa = crate::steam::casa();
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map_or_else(|| casa.join("AppData/Local"), PathBuf::from).join("Cuarentena")
    } else if cfg!(target_os = "macos") {
        casa.join("Library/Application Support/Cuarentena")
    } else {
        std::env::var_os("XDG_DATA_HOME").map_or_else(|| casa.join(".local/share"), PathBuf::from).join("cuarentena")
    }
}

/// Los datos del motor (partidas, opciones, mods): `~/Zomboid-rs`. La `~/Zomboid` del juego original no se toca nunca.
pub fn datos() -> PathBuf {
    std::env::var_os("CUARENTENA_DATOS").map_or_else(|| crate::steam::casa().join("Zomboid-rs"), PathBuf::from)
}

/// Escribe entero o nada: primero al lado y luego en su sitio.
pub fn escribir(ruta: &std::path::Path, contenido: &[u8]) -> std::io::Result<()> {
    if let Some(carpeta) = ruta.parent() {
        std::fs::create_dir_all(carpeta)?;
    }
    let aparte = ruta.with_extension("nuevo");
    std::fs::write(&aparte, contenido)?;
    std::fs::rename(&aparte, ruta)
}
