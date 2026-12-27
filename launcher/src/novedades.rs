//! Las versiones nuevas (el launcher y su motor, en un .zip): se bajan de la Release fija del
//! repositorio, se comprueban con su SHA-256 y sustituyen a los archivos de ahora.
use crate::motor;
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
    /// El .zip con el launcher y el motor. (`archivo` y `sha256`, que también vienen, son para los
    /// launchers hasta la compilación 19, que solo saben cambiarse por otro .exe.)
    pub paquete: String,
    pub sha256_paquete: String,
    /// No es que haya algo más nuevo: a este launcher le falta su motor.
    #[serde(skip)]
    pub falta_motor: bool,
}

/// El launcher dentro del .zip.
const LAUNCHER: &str = "Cuarentena.exe";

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

/// La versión publicada, si es más nueva que esta o si a esta le falta el motor. Sin red, sin Release
/// o con el repositorio privado no hay novedad, y se juega igual.
pub fn buscar() -> Option<Novedad> {
    let mia: u64 = NUMERO?.parse().ok()?;
    let mut texto = String::new();
    pedir("version.json").ok()?.into_reader().take(64 << 10).read_to_string(&mut texto).ok()?;
    sirve(&texto, mia, motor::falta())
}

fn sirve(json: &str, mia: u64, falta_motor: bool) -> Option<Novedad> {
    let mut n: Novedad = serde_json::from_str(json).ok()?;
    n.falta_motor = falta_motor;
    let nombre_limpio = !n.paquete.is_empty() && !n.paquete.contains(['/', '\\', ':', '?', '#']) && !n.paquete.starts_with('.');
    let toca = n.numero > mia || (falta_motor && n.numero == mia);
    (toca && nombre_limpio && n.sha256_paquete.len() == 64).then_some(n)
}

/// Baja la versión nueva y la pone en el sitio de esta. Devuelve lo que hay que abrir.
pub fn instalar(n: &Novedad, avance: impl Fn(f32)) -> Result<PathBuf, String> {
    let respuesta = pedir(&n.paquete)?;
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
    if motor::huella(&todo) != n.sha256_paquete.to_ascii_lowercase() {
        return Err("La descarga no coincide con la publicada: no se instala.".into());
    }
    let yo = std::env::current_exe().map_err(|e| e.to_string())?;
    poner(&todo, &yo, &motor::carpeta())?;
    Ok(yo)
}

/// Pone lo que trae el .zip: el motor en su carpeta y, lo último, el launcher en el sitio de `yo`.
fn poner(zip: &[u8], yo: &Path, carpeta_motor: &Path) -> Result<(), String> {
    let danado = |e: String| format!("La versión nueva está dañada: {e}");
    let mut paquete = zip::ZipArchive::new(std::io::Cursor::new(zip)).map_err(|e| danado(e.to_string()))?;
    let mut leer = |nombre: &str| -> Result<Vec<u8>, String> {
        let mut archivo = paquete.by_name(&format!("Cuarentena/{nombre}")).map_err(|e| danado(format!("{nombre}: {e}")))?;
        let mut b = Vec::new();
        archivo.by_ref().take(TAMANO_MAX).read_to_end(&mut b).map_err(|e| danado(format!("{nombre}: {e}")))?;
        Ok(b)
    };
    // Todo leído antes de tocar nada.
    let (launcher, el_motor, dlss) = (leer(LAUNCHER)?, leer(motor::NOMBRE)?, leer(motor::NOMBRE_DLSS)?);
    std::fs::create_dir_all(carpeta_motor).map_err(|e| format!("No se pudo crear {}: {e}", carpeta_motor.display()))?;
    cambiar(&carpeta_motor.join(motor::NOMBRE_DLSS), &dlss)?;
    cambiar(&carpeta_motor.join(motor::NOMBRE), &el_motor)?;
    cambiar(yo, &launcher)
}

/// Pone `nuevo` en lugar de `yo`, si no es ya lo mismo. Un programa abierto no se puede sobrescribir en Windows, pero sí
/// apartar; si algo falla, vuelve a su sitio.
fn cambiar(yo: &Path, nuevo: &[u8]) -> Result<(), String> {
    if std::fs::read(yo).is_ok_and(|b| b == nuevo) {
        return Ok(());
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
    if yo.exists() {
        std::fs::rename(yo, &viejo).map_err(error)?;
    }
    std::fs::rename(&aparte, yo).map_err(|e| {
        let _ = std::fs::rename(&viejo, yo);
        error(e)
    })
}

/// Al abrir: fuera lo que dejó la última actualización, y los motores que los launchers hasta la
/// compilación 19 sacaban de dentro de sí a `motor/<huella>/`.
pub fn limpiar() {
    if let Ok(yo) = std::env::current_exe() {
        let _ = std::fs::remove_file(yo.with_extension("viejo"));
    }
    for n in [motor::NOMBRE, motor::NOMBRE_DLSS] {
        let _ = std::fs::remove_file(motor::carpeta().join(n).with_extension("viejo"));
    }
    limpiar_motores(&crate::rutas::launcher().join("motor"));
}

fn limpiar_motores(carpeta: &Path) {
    let Ok(dentro) = std::fs::read_dir(carpeta) else { return };
    for c in dentro.flatten().map(|c| c.path()) {
        let nombre = c.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if c.is_dir() && nombre.len() == 12 && nombre.bytes().all(|b| b.is_ascii_hexdigit()) {
            let _ = std::fs::remove_dir_all(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn solo_avisa_de_una_version_mas_nueva_o_del_motor_que_falta() {
        let j = |n: u64, a: &str| {
            let h = "a".repeat(64);
            format!(r#"{{"numero": {n}, "archivo": "Cuarentena.exe", "sha256": "{h}", "paquete": "{a}", "sha256_paquete": "{h}"}}"#)
        };
        assert_eq!(sirve(&j(8, "Cuarentena.zip"), 7, false).map(|n| (n.numero, n.falta_motor)), Some((8, false)));
        assert_eq!(sirve(&j(7, "Cuarentena.zip"), 7, false), None);
        assert_eq!(sirve(&j(7, "Cuarentena.zip"), 7, true).map(|n| (n.numero, n.falta_motor)), Some((7, true)));
        assert_eq!(sirve(&j(6, "Cuarentena.zip"), 7, true), None);
        assert_eq!(sirve(&j(9, "../otro.zip"), 7, false), None);
        assert_eq!(sirve(r#"{"numero": 19, "archivo": "Cuarentena.exe", "sha256": "a"}"#, 7, true), None);
        assert_eq!(sirve("<html>404</html>", 7, true), None);
    }

    fn paquete(archivos: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (n, b) in archivos {
            z.start_file(format!("Cuarentena/{n}"), zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(b).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    #[test]
    fn cambia_el_launcher_y_el_motor_o_los_deja_como_estaban() {
        let base = crate::pruebas::carpeta("novedad");
        let (yo, casa) = (base.join("Cuarentena.exe"), base.join("motor"));
        std::fs::write(&yo, b"vieja").unwrap();
        let que_hay = |p: &Path| std::fs::read(p).unwrap();
        // Le falta el motor: no se toca nada.
        assert!(poner(&paquete(&[(LAUNCHER, b"nueva")]), &yo, &casa).is_err());
        assert!(poner(b"no es un zip", &yo, &casa).is_err());
        assert_eq!((que_hay(&yo), casa.exists()), (b"vieja".to_vec(), false));
        let entero = paquete(&[(LAUNCHER, b"nueva"), (motor::NOMBRE, b"motor"), (motor::NOMBRE_DLSS, b"dll")]);
        for _ in 0..2 {
            poner(&entero, &yo, &casa).unwrap();
            assert_eq!(que_hay(&yo), b"nueva");
            assert_eq!(que_hay(&yo.with_extension("viejo")), b"vieja");
            assert_eq!(que_hay(&casa.join(motor::NOMBRE)), b"motor");
            assert_eq!(que_hay(&casa.join(motor::NOMBRE_DLSS)), b"dll");
        }
    }

    #[test]
    fn quita_solo_los_motores_de_antes() {
        let base = crate::pruebas::carpeta("motores");
        for c in ["0123456789ab", "mis cosas"] {
            std::fs::create_dir_all(base.join(c)).unwrap();
        }
        std::fs::write(base.join(motor::NOMBRE), b"motor").unwrap();
        limpiar_motores(&base);
        assert!(!base.join("0123456789ab").exists() && base.join("mis cosas").exists() && base.join(motor::NOMBRE).exists());
    }
}
