//! Las partidas guardadas: `<datos>/Saves/<modo>/<nombre>`, la última jugada primero.
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq)]
pub struct Partida {
    pub modo: String,
    pub nombre: String,
    pub carpeta: PathBuf,
    pub jugada: SystemTime,
    /// La captura que guarda el juego al salir (`thumb.png`).
    pub foto: Option<PathBuf>,
}

impl Partida {
    /// Lo que espera el motor en `--load-game`.
    pub fn clave(&self) -> String {
        format!("{}/{}", self.modo, self.nombre)
    }
}

fn carpetas(de: &Path) -> Vec<PathBuf> {
    let Ok(entradas) = std::fs::read_dir(de) else { return Vec::new() };
    entradas.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
}

fn nombre(p: &Path) -> Option<String> {
    p.file_name()?.to_str().map(str::to_string)
}

pub fn listar(datos: &Path) -> Vec<Partida> {
    let mut lista = Vec::new();
    for modo in carpetas(&datos.join("Saves")) {
        for carpeta in carpetas(&modo) {
            // La versión del mapa la escribe el juego al crear la partida; la hora del mundo, cada
            // vez que guarda. Sin ninguna, la carpeta no es una partida que se pueda cargar.
            let cuando = |f: &str| std::fs::metadata(carpeta.join(f)).and_then(|m| m.modified()).ok();
            let Some(jugada) = cuando("map_t.bin").max(cuando("map_ver.bin")) else { continue };
            let (Some(m), Some(n)) = (nombre(&modo), nombre(&carpeta)) else { continue };
            let foto = carpeta.join("thumb.png");
            lista.push(Partida {
                modo: m,
                nombre: n,
                jugada,
                foto: foto.is_file().then_some(foto),
                carpeta,
            });
        }
    }
    lista.sort_by(|a, b| b.jugada.cmp(&a.jugada).then_with(|| a.clave().cmp(&b.clave())));
    lista
}

/// «hace 3 h», «ayer», «hace 12 días».
pub fn hace(cuando: SystemTime, ahora: SystemTime) -> String {
    let min = ahora.duration_since(cuando).map_or(0, |d| d.as_secs() / 60);
    match min {
        0..=1 => "ahora mismo".into(),
        2..=59 => format!("hace {min} min"),
        60..=1439 => format!("hace {} h", min / 60),
        1440..=2879 => "ayer".into(),
        _ => format!("hace {} días", min / 1440),
    }
}

/// Un nombre de partida que valga como carpeta en Windows, Linux y macOS.
pub fn nombre_valido(escrito: &str) -> Option<String> {
    let limpio: String = escrito
        .chars()
        .filter(|c| !c.is_control() && !r#"<>:"/\|?*"#.contains(*c))
        .collect();
    let limpio = limpio.trim().trim_end_matches('.').trim_start_matches('-').trim();
    let base = limpio.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reservado = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.ends_with(|c: char| c.is_ascii_digit()));
    (!limpio.is_empty() && !reservado).then(|| limpio.chars().take(60).collect())
}

/// El primer nombre libre: «Apocalipsis», «Apocalipsis 2»…
pub fn nombre_libre(datos: &Path, modo: &str, base: &str) -> String {
    let existe = |n: &str| datos.join("Saves").join(modo).join(n).exists();
    if !existe(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| !existe(n)).expect("hay números de sobra")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn lista_las_partidas_por_la_ultima_jugada() {
        let datos = crate::pruebas::carpeta("partidas");
        let crear = |ruta: &str, segundos: u64| {
            let c = datos.join("Saves").join(ruta);
            std::fs::create_dir_all(&c).unwrap();
            let f = std::fs::File::create(c.join("map_t.bin")).unwrap();
            f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(segundos)).unwrap();
        };
        crear("Sandbox/Vieja", 1_000);
        crear("Survival/Nueva", 9_000);
        std::fs::create_dir_all(datos.join("Saves/Sandbox/a medias")).unwrap();
        std::fs::write(datos.join("Saves/Survival/Nueva/thumb.png"), b"x").unwrap();
        let lista = listar(&datos);
        assert_eq!(lista.iter().map(Partida::clave).collect::<Vec<_>>(), ["Survival/Nueva", "Sandbox/Vieja"]);
        assert!(lista[0].foto.is_some() && lista[1].foto.is_none());
        assert_eq!(nombre_libre(&datos, "Sandbox", "Vieja"), "Vieja 2");
        assert_eq!(nombre_libre(&datos, "Sandbox", "Otra"), "Otra");
        assert!(listar(&datos.join("no existe")).is_empty());
    }

    #[test]
    fn los_nombres_valen_en_todos_los_sistemas() {
        assert_eq!(nombre_valido("  Día 1: ¡vivo! ").as_deref(), Some("Día 1 ¡vivo!"));
        assert_eq!(nombre_valido("../../fuera").as_deref(), Some("....fuera"));
        assert_eq!(nombre_valido("--seed").as_deref(), Some("seed"));
        for malo in ["", "   ", "///", "con", "NUL.txt", "com1", "..."] {
            assert_eq!(nombre_valido(malo), None, "{malo:?}");
        }
    }

    #[test]
    fn dice_cuando_se_jugo() {
        let t = |min: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(min * 60);
        assert_eq!(hace(t(100), t(100)), "ahora mismo");
        assert_eq!(hace(t(0), t(45)), "hace 45 min");
        assert_eq!(hace(t(0), t(300)), "hace 5 h");
        assert_eq!(hace(t(0), t(1500)), "ayer");
        assert_eq!(hace(t(0), t(1440 * 12)), "hace 12 días");
        // Un reloj cambiado no rompe nada.
        assert_eq!(hace(t(500), t(0)), "ahora mismo");
    }
}
