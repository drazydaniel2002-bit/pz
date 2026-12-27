//! Lo que elige el jugador, y los argumentos con los que arranca el motor.
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub const LIMITES: [u32; 8] = [30, 60, 75, 90, 120, 144, 240, 0];
pub const TAMANOS: [(u32, u32); 5] = [(1280, 720), (1600, 900), (1920, 1080), (2560, 1440), (3840, 2160)];
/// El motor enseña como mucho cuatro imágenes por cada una que dibuja.
pub const IMAGENES_MAX: u32 = 4;
/// A qué tamaño se dibuja el mundo antes de ampliarlo, en tantos por ciento de la pantalla.
pub const RESOLUCIONES: [(u32, &str); 4] = [(100, "Completa"), (83, "Alta"), (67, "Media"), (50, "Baja")];
/// Cómo lo llama el motor, el jugador, y qué parte de los píxeles se dibuja.
pub const DLSS: [(&str, &str, &str); 6] = [
    ("off", "Apagado", ""),
    ("quality", "Calidad", "el 44 %"),
    ("balanced", "Equilibrado", "el 34 %"),
    ("performance", "Rendimiento", "el 25 %"),
    ("ultra", "Ultra", "el 11 %"),
    ("native", "Solo bordes", "todos"),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ajustes {
    /// La carpeta del juego elegida a mano; sin ella se busca en Steam.
    pub juego: Option<PathBuf>,
    /// Generación de fotogramas: imágenes en pantalla por cada una dibujada (1 = apagada). Con 0
    /// decide el motor, que sabe qué tarjeta hay.
    pub imagenes: u32,
    /// Tamaño al que se dibuja el mundo, en tantos por ciento ([`RESOLUCIONES`]).
    pub resolucion: u32,
    /// Bajar de `resolucion` mientras la gráfica no llegue al límite de fotogramas.
    pub dinamica: bool,
    /// Superresolución de NVIDIA ([`DLSS`]); donde la hay, en lugar de `resolucion`.
    pub dlss: String,
    /// Fotogramas dibujados por segundo como mucho (0 = sin límite).
    pub limite: u32,
    pub vsync: bool,
    pub ver_fps: bool,
    /// Ver los 360 grados alrededor del personaje, también lo que tiene detrás. Sin ella, el cono
    /// de visión del juego original.
    pub vista: bool,
    pub completa: bool,
    pub tamano: (u32, u32),
    /// Quitar el launcher de en medio mientras se juega.
    pub minimizar: bool,
}

impl Default for Ajustes {
    fn default() -> Self {
        Self {
            juego: None,
            imagenes: 0,
            resolucion: 100,
            dinamica: true,
            dlss: "off".into(),
            limite: 60,
            vsync: false,
            ver_fps: false,
            vista: true,
            completa: true,
            tamano: (1600, 900),
            minimizar: true,
        }
    }
}

/// Qué se abre al jugar.
#[derive(Clone, Debug, PartialEq)]
pub enum Inicio {
    Menu,
    Cargar(String),
    Nueva { nombre: String, mapa: String, semilla: String },
}

impl Ajustes {
    fn ruta() -> PathBuf {
        crate::rutas::launcher().join("ajustes.json")
    }

    /// Los guardados; un archivo roto o de otra versión no impide jugar.
    pub fn cargar() -> Self {
        std::fs::read(Self::ruta())
            .ok()
            .and_then(|b| serde_json::from_slice::<Self>(&b).ok())
            .unwrap_or_default()
            .en_orden()
    }

    pub fn guardar(&self) -> std::io::Result<()> {
        crate::rutas::escribir(&Self::ruta(), &serde_json::to_vec_pretty(self).expect("ajustes"))
    }

    /// Solo valores que el motor acepta.
    fn en_orden(mut self) -> Self {
        self.imagenes = self.imagenes.min(IMAGENES_MAX);
        if !RESOLUCIONES.iter().any(|(n, _)| *n == self.resolucion) {
            self.resolucion = 100;
        }
        if !DLSS.iter().any(|(n, ..)| *n == self.dlss) {
            self.dlss = "off".into();
        }
        if !LIMITES.contains(&self.limite) {
            self.limite = 60;
        }
        if !TAMANOS.contains(&self.tamano) {
            self.tamano = (1600, 900);
        }
        self
    }

    pub fn argumentos(&self, juego: &Path, datos: &Path, inicio: &Inicio) -> Vec<OsString> {
        let mut a: Vec<OsString> = vec!["--game-dir".into(), juego.into(), "--cache-dir".into(), datos.into()];
        let mut par = |nombre: &str, valor: String| a.extend([OsString::from(nombre), valor.into()]);
        par("--frame-gen", if self.imagenes == 0 { "auto".into() } else { self.imagenes.to_string() });
        par("--world-scale", self.resolucion.to_string());
        par("--dynamic-scale", if self.dinamica { "on" } else { "off" }.into());
        par("--dlss", self.dlss.clone());
        par("--max-fps", self.limite.to_string());
        par("--vsync", if self.vsync { "on" } else { "off" }.into());
        par("--view", if self.vista { "all" } else { "cone" }.into());
        if !self.completa {
            par("--size", format!("{}x{}", self.tamano.0, self.tamano.1));
        }
        match inicio {
            Inicio::Menu => {}
            Inicio::Cargar(clave) => par("--load-game", clave.clone()),
            Inicio::Nueva { nombre, mapa, semilla } => {
                par("--new-game", nombre.clone());
                par("--map", mapa.clone());
                if !semilla.is_empty() {
                    par("--seed", semilla.clone());
                }
            }
        }
        if self.completa {
            a.push("--fullscreen".into());
        }
        if self.ver_fps {
            a.push("--show-fps".into());
        }
        a
    }

    /// Los fotogramas que llegan a la pantalla si el equipo dibuja los del límite, sin contar los
    /// que genere el motor por su cuenta.
    pub fn en_pantalla(&self) -> Option<u32> {
        (self.limite > 0).then_some(self.limite * self.imagenes.max(1))
    }
}

/// Los mapas con sitio donde aparecer: las carpetas de `media/maps` que tienen `spawnpoints.lua`.
pub fn mapas(juego: &Path) -> Vec<String> {
    let Ok(entradas) = std::fs::read_dir(juego.join("media/maps")) else { return Vec::new() };
    let mut m: Vec<String> = entradas
        .flatten()
        .filter(|e| e.path().join("spawnpoints.lua").is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    m.sort();
    // Muldraugh es el mapa entero de Knox: el de siempre va el primero.
    if let Some(i) = m.iter().position(|n| n == "Muldraugh, KY") {
        let n = m.remove(i);
        m.insert(0, n);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texto(a: &Ajustes, i: &Inicio) -> String {
        let v = a.argumentos(Path::new("/juego"), Path::new("/datos"), i);
        v.iter().map(|x| x.to_str().unwrap()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn los_argumentos_son_los_del_motor() {
        let mut a = Ajustes::default();
        assert_eq!(
            texto(&a, &Inicio::Menu),
            "--game-dir /juego --cache-dir /datos --frame-gen auto --world-scale 100 --dynamic-scale on --dlss off --max-fps 60 --vsync off --view all --fullscreen"
        );
        a = Ajustes { completa: false, ver_fps: true, vsync: true, vista: false, limite: 0, imagenes: 1, resolucion: 67, dinamica: false, dlss: "quality".into(), ..a };
        assert_eq!(
            texto(&a, &Inicio::Cargar("Sandbox/Casa".into())),
            "--game-dir /juego --cache-dir /datos --frame-gen 1 --world-scale 67 --dynamic-scale off --dlss quality --max-fps 0 --vsync on --view cone --size 1600x900 --load-game Sandbox/Casa --show-fps"
        );
        let nueva = Inicio::Nueva { nombre: "Uno".into(), mapa: "Riverside, KY".into(), semilla: String::new() };
        assert!(texto(&a, &nueva).contains("--new-game Uno --map Riverside, KY --show-fps"));
    }

    #[test]
    fn un_archivo_roto_o_raro_no_impide_jugar() {
        let raro: Ajustes = serde_json::from_str(r#"{"imagenes": 99, "resolucion": 3, "dlss": "mucho", "limite": 7, "tamano": [1, 1], "otro": true}"#).unwrap();
        let bien = raro.en_orden();
        assert_eq!((bien.imagenes, bien.resolucion, bien.limite, bien.tamano), (4, 100, 60, (1600, 900)));
        assert_eq!(bien.dlss, "off");
        // De una versión sin resolución dinámica ni vista completa.
        assert!(bien.dinamica && bien.vista);
        assert_eq!(bien.en_pantalla(), Some(240));
        assert_eq!(Ajustes { limite: 0, ..bien }.en_pantalla(), None);
    }

    #[test]
    fn los_mapas_salen_del_juego() {
        let juego = crate::pruebas::carpeta("mapas");
        for m in ["Riverside, KY", "Muldraugh, KY", "Sin puntos"] {
            std::fs::create_dir_all(juego.join("media/maps").join(m)).unwrap();
        }
        for m in ["Riverside, KY", "Muldraugh, KY"] {
            std::fs::write(juego.join("media/maps").join(m).join("spawnpoints.lua"), "").unwrap();
        }
        assert_eq!(mapas(&juego), ["Muldraugh, KY", "Riverside, KY"]);
        assert!(mapas(&juego.join("nada")).is_empty());
    }
}
