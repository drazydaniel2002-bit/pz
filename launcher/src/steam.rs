//! Dónde está instalado Project Zomboid: las bibliotecas de Steam de este equipo, o la carpeta que
//! elija el jugador.
use std::path::{Path, PathBuf};

/// La carpeta del usuario.
pub fn casa() -> PathBuf {
    let (a, b) = if cfg!(windows) { ("USERPROFILE", "HOME") } else { ("HOME", "USERPROFILE") };
    std::env::var_os(a).or_else(|| std::env::var_os(b)).map(PathBuf::from).unwrap_or_default()
}

/// Donde Steam dice que está instalado, esté en la carpeta que esté.
#[cfg(windows)]
fn segun_el_registro() -> Option<PathBuf> {
    let steam = windows_registry::CURRENT_USER.open(r"Software\Valve\Steam").ok()?;
    steam.get_string("SteamPath").ok().filter(|p| !p.is_empty()).map(PathBuf::from)
}

#[cfg(not(windows))]
fn segun_el_registro() -> Option<PathBuf> {
    None
}

fn raices(casa: &Path) -> Vec<PathBuf> {
    let mut r = Vec::from_iter(segun_el_registro());
    if cfg!(windows) {
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(p) = std::env::var_os(var) {
                r.push(PathBuf::from(p).join("Steam"));
            }
        }
        // Una biblioteca suelta en otra unidad, aunque Steam no esté en la de siempre.
        for unidad in 'C'..='Z' {
            r.push(PathBuf::from(format!(r"{unidad}:\SteamLibrary")));
            r.push(PathBuf::from(format!(r"{unidad}:\Steam")));
            r.push(PathBuf::from(format!(r"{unidad}:\Games\Steam")));
        }
    } else if cfg!(target_os = "macos") {
        r.push(casa.join("Library/Application Support/Steam"));
    } else {
        r.push(casa.join(".steam/steam"));
        r.push(casa.join(".local/share/Steam"));
        r.push(casa.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"));
        r.push(casa.join("snap/steam/common/.local/share/Steam"));
    }
    r
}

/// Las rutas `"path"` de un `libraryfolders.vdf`.
fn bibliotecas(vdf: &str) -> Vec<PathBuf> {
    vdf.lines()
        .filter_map(|linea| {
            let mut entre_comillas = linea.split('"').skip(1).step_by(2);
            if entre_comillas.next()?.eq_ignore_ascii_case("path") {
                Some(PathBuf::from(entre_comillas.next()?.replace(r"\\", r"\")))
            } else {
                None
            }
        })
        .collect()
}

/// La carpeta que tiene `media/` a partir de la que se elija: la del juego, la de Steam que la
/// contiene o la propia `media`.
pub fn carpeta_del_juego(elegida: &Path) -> Option<PathBuf> {
    if elegida.file_name().is_some_and(|n| n.eq_ignore_ascii_case("media")) && elegida.is_dir() {
        return elegida.parent().map(Path::to_path_buf);
    }
    ["", "projectzomboid", "ProjectZomboid", "Project Zomboid.app/Contents/Java"]
        .iter()
        .map(|sub| if sub.is_empty() { elegida.to_path_buf() } else { elegida.join(sub) })
        .find(|p| p.join("media").is_dir())
}

fn buscar_en(raices: &[PathBuf]) -> Option<PathBuf> {
    let mut todas = raices.to_vec();
    for raiz in raices {
        if let Ok(vdf) = std::fs::read_to_string(raiz.join("steamapps/libraryfolders.vdf")) {
            todas.extend(bibliotecas(&vdf));
        }
    }
    todas.iter().find_map(|b| carpeta_del_juego(&b.join("steamapps/common/ProjectZomboid")))
}

/// La instalación de Steam, si la hay (`PZ_GAME_DIR` va primero, como en el motor).
pub fn buscar() -> Option<PathBuf> {
    std::env::var_os("PZ_GAME_DIR")
        .and_then(|p| carpeta_del_juego(Path::new(&p)))
        .or_else(|| buscar_en(&raices(&casa())))
}

/// La versión instalada: el número de build que apunta Steam en su manifiesto.
pub fn build_de_steam(juego: &Path) -> Option<String> {
    let comun = juego.ancestors().find(|p| p.file_name().is_some_and(|n| n == "common"))?;
    let manifiesto = std::fs::read_to_string(comun.parent()?.join("appmanifest_108600.acf")).ok()?;
    manifiesto.lines().find_map(|l| {
        let mut entre_comillas = l.split('"').skip(1).step_by(2);
        (entre_comillas.next()? == "buildid").then(|| entre_comillas.next().map(str::to_string))?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encuentra_el_juego_en_otra_biblioteca_y_lee_su_build() {
        let base = crate::pruebas::carpeta("steam");
        let (raiz, otra) = (base.join("Steam"), base.join("Biblioteca 2"));
        std::fs::create_dir_all(raiz.join("steamapps")).unwrap();
        let ruta = otra.display().to_string().replace('\\', r"\\");
        std::fs::write(
            raiz.join("steamapps/libraryfolders.vdf"),
            format!("\"libraryfolders\"\n{{\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{ruta}\"\n\t}}\n}}\n"),
        )
        .unwrap();
        let juego = otra.join("steamapps/common/ProjectZomboid/projectzomboid");
        std::fs::create_dir_all(juego.join("media")).unwrap();
        std::fs::write(
            otra.join("steamapps/appmanifest_108600.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"108600\"\n\t\"buildid\"\t\t\"20899123\"\n}\n",
        )
        .unwrap();
        assert_eq!(buscar_en(&[raiz]), Some(juego.clone()));
        assert_eq!(build_de_steam(&juego).as_deref(), Some("20899123"));
        // Da igual qué carpeta señale el jugador.
        assert_eq!(carpeta_del_juego(&juego.join("media")), Some(juego.clone()));
        assert_eq!(carpeta_del_juego(&otra.join("steamapps/common/ProjectZomboid")), Some(juego));
        assert_eq!(carpeta_del_juego(&base), None);
    }
}
