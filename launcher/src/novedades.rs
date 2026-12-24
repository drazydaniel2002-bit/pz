//! Las versiones nuevas del launcher (llevan el motor dentro): se bajan de la Release fija del
//! repositorio, se comprueban con su SHA-256 y sustituyen a este mismo archivo.
use serde::Deserialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `dueño/repositorio`: lo pone GitHub Actions al compilar. Sin él no se busca nada.
const REPO: Option<&str> = option_env!("CUARENTENA_REPO");
/// El número de esta compilación.
const NUMERO: Option<&str> = option_env!("CUARENTENA_NUMERO");
const TAMANO_MAX: u64 = 1 << 30;

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Novedad {
    pub numero: u64,
    pub archivo: String,
    pub sha256: String,
}

pub fn version() -> String {
    match NUMERO {
        Some(n) => format!("{} · compilación {n}", env!("CARGO_PKG_VERSION")),
        None => format!("{} · sin publicar", env!("CARGO_PKG_VERSION")),
    }
}

fn pedir(archivo: &str) -> Result<ureq::Response, String> {
    let repo = REPO.ok_or("sin repositorio")?;
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(30))
        .user_agent("cuarentena-launcher")
        .build()
        .get(&format!("https://github.com/{repo}/releases/download/cuarentena/{archivo}"))
        .call()
        .map_err(|e| e.to_string())
}

/// La versión publicada, si es más nueva que esta. Sin red, sin Release o con el repositorio
/// privado no hay novedad, y se juega igual.
pub fn buscar() -> Option<Novedad> {
    let mia: u64 = NUMERO?.parse().ok()?;
    let mut texto = String::new();
    pedir("version.json").ok()?.into_reader().take(64 << 10).read_to_string(&mut texto).ok()?;
    mas_nueva(&texto, mia)
}

fn mas_nueva(json: &str, mia: u64) -> Option<Novedad> {
    let n: Novedad = serde_json::from_str(json).ok()?;
    let nombre_limpio = !n.archivo.is_empty() && !n.archivo.contains(['/', '\\', ':', '?', '#']) && !n.archivo.starts_with('.');
    (n.numero > mia && nombre_limpio && n.sha256.len() == 64).then_some(n)
}

/// Baja la versión nueva y la pone en el sitio de esta. Devuelve lo que hay que abrir.
pub fn instalar(n: &Novedad, avance: impl Fn(f32)) -> Result<PathBuf, String> {
    let respuesta = pedir(&n.archivo)?;
    let total = respuesta.header("content-length").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let (mut lector, mut todo) = (respuesta.into_reader().take(TAMANO_MAX), Vec::new());
    let mut trozo = vec![0; 256 << 10];
    loop {
        let leido = lector.read(&mut trozo).map_err(|e| format!("La descarga se cortó: {e}"))?;
        if leido == 0 {
            break;
        }
        todo.extend_from_slice(&trozo[..leido]);
        if total > 0 {
            avance(todo.len() as f32 / total as f32);
        }
    }
    let yo = std::env::current_exe().map_err(|e| e.to_string())?;
    cambiar(&yo, &todo, &n.sha256)?;
    Ok(yo)
}

/// Pone `nuevo` en lugar de `yo`. Un programa abierto no se puede sobrescribir en Windows, pero sí
/// apartar; si algo falla, vuelve a su sitio.
fn cambiar(yo: &Path, nuevo: &[u8], sha256: &str) -> Result<(), String> {
    let huella: String = <sha2::Sha256 as sha2::Digest>::digest(nuevo).iter().map(|b| format!("{b:02x}")).collect();
    if !huella.eq_ignore_ascii_case(sha256) {
        return Err("La descarga no coincide con la publicada: no se instala.".into());
    }
    let (aparte, viejo) = (yo.with_extension("nuevo"), yo.with_extension("viejo"));
    let error = |e: std::io::Error| format!("No se pudo actualizar: {e}");
    std::fs::write(&aparte, nuevo).map_err(error)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&aparte, std::fs::Permissions::from_mode(0o755)).map_err(error)?;
    }
    let _ = std::fs::remove_file(&viejo);
    std::fs::rename(yo, &viejo).map_err(error)?;
    std::fs::rename(&aparte, yo).map_err(|e| {
        let _ = std::fs::rename(&viejo, yo);
        error(e)
    })
}

/// Al abrir: fuera lo que dejó la última actualización.
pub fn limpiar() {
    if let Ok(yo) = std::env::current_exe() {
        let _ = std::fs::remove_file(yo.with_extension("viejo"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_avisa_de_una_version_mas_nueva_y_bien_escrita() {
        let j = |n: u64, a: &str| format!(r#"{{"numero": {n}, "archivo": "{a}", "sha256": "{}"}}"#, "a".repeat(64));
        assert_eq!(mas_nueva(&j(8, "Cuarentena.exe"), 7).map(|n| n.numero), Some(8));
        assert_eq!(mas_nueva(&j(7, "Cuarentena.exe"), 7), None);
        assert_eq!(mas_nueva(&j(9, "../otro.exe"), 7), None);
        assert_eq!(mas_nueva("<html>404</html>", 7), None);
    }

    #[test]
    fn cambia_el_programa_o_lo_deja_como_estaba() {
        let base = crate::pruebas::carpeta("novedad");
        let yo = base.join("Cuarentena.exe");
        std::fs::write(&yo, b"vieja").unwrap();
        assert!(cambiar(&yo, b"nueva", &"0".repeat(64)).is_err());
        assert_eq!(std::fs::read(&yo).unwrap(), b"vieja");
        let h: String = <sha2::Sha256 as sha2::Digest>::digest(b"nueva").iter().map(|b| format!("{b:02x}")).collect();
        cambiar(&yo, b"nueva", &h).unwrap();
        assert_eq!(std::fs::read(&yo).unwrap(), b"nueva");
        assert_eq!(std::fs::read(yo.with_extension("viejo")).unwrap(), b"vieja");
    }
}
