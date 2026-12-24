//! Lo común de las pruebas: carpetas temporales propias, nunca las del jugador.
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

pub fn carpeta(nombre: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("cuarentena-{}-{nombre}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

static UNA: Mutex<()> = Mutex::new(());

/// El launcher y los datos del juego dentro de `base`, mientras viva lo que devuelve.
pub fn casa(base: &Path) -> MutexGuard<'static, ()> {
    let g = UNA.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("CUARENTENA_CASA", base.join("launcher"));
    std::env::set_var("CUARENTENA_DATOS", base.join("datos"));
    g
}
