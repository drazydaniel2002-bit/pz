//! Cuarentena: el launcher de Project Zomboid con el motor en Rust.
//!
//! Encuentra el juego en Steam y el motor a su lado, lo arranca con los gráficos elegidos y enseña
//! las partidas y lo que dice el motor. El juego (mapas, texturas, sonidos, Lua) lo pone la copia del
//! jugador: aquí no va nada suyo.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ajustes;
mod estilo;
mod motor;
mod novedades;
mod partidas;
#[cfg(test)]
mod pruebas;
mod rutas;
mod steam;
mod ventana;

use gpui::{App, AppContext, AssetSource, Bounds, SharedString, WindowBounds, WindowOptions};
use std::borrow::Cow;

struct Recursos;

macro_rules! recursos {
    ($($nombre:literal),* $(,)?) => {
        &[$(($nombre, include_bytes!(concat!("../assets/", $nombre)))),*]
    };
}

const ARCHIVOS: &[(&str, &[u8])] = recursos![
    "fondo.jpg",
    "iconos/aviso.svg",
    "iconos/bajar.svg",
    "iconos/carpeta.svg",
    "iconos/cerrar.svg",
    "iconos/copiar.svg",
    "iconos/jugar.svg",
    "iconos/mas.svg",
    "iconos/maximizar.svg",
    "iconos/menu.svg",
    "iconos/minimizar.svg",
    "iconos/papelera.svg",
    "iconos/recargar.svg",
];

const LETRAS: [&[u8]; 5] = [
    include_bytes!("../assets/fuentes/Barlow-400.ttf"),
    include_bytes!("../assets/fuentes/Barlow-500.ttf"),
    include_bytes!("../assets/fuentes/Barlow-600.ttf"),
    include_bytes!("../assets/fuentes/Barlow-700.ttf"),
    include_bytes!("../assets/fuentes/Titulos-700.ttf"),
];

impl AssetSource for Recursos {
    fn load(&self, ruta: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(ARCHIVOS.iter().find(|(n, _)| *n == ruta).map(|(_, b)| Cow::Borrowed(*b)))
    }

    fn list(&self, ruta: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(ARCHIVOS.iter().filter(|(n, _)| n.starts_with(ruta)).map(|(n, _)| SharedString::from(*n)).collect())
    }
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--version") => return println!("cuarentena {}", novedades::version()),
        // Para la compilación automática: el motor de al lado es el suyo y responde.
        Some("--comprobar") => {
            let bien = motor::preparar().and_then(|m| {
                let r = std::process::Command::new(&m).arg("--help").output().map_err(|e| e.to_string())?;
                let ayuda = String::from_utf8_lossy(&r.stdout).to_string();
                ["--frame-gen", "--world-scale", "--dynamic-scale", "--dlss", "--max-fps", "--vsync", "--view", "--size", "--load-game"]
                    .iter()
                    .all(|a| ayuda.contains(a))
                    .then_some(m)
                    .ok_or(format!("el motor no responde como se espera: {ayuda}"))
            });
            match bien {
                Ok(m) => println!("motor: {}", m.display()),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
            return;
        }
        _ => {}
    }
    novedades::limpiar();
    gpui_platform::application().with_assets(Recursos).run(|cx: &mut App| {
        cx.text_system().add_fonts(LETRAS.iter().map(|l| Cow::Borrowed(*l)).collect()).expect("las letras del launcher");
        let pedido = (1180., 740.);
        // En un portátil al 150 % no caben 740 px de alto: como mucho, el 94 % de lo que quede libre.
        let bounds = match cx.primary_display().map(|d| d.visible_bounds()) {
            Some(util) => {
                let tam = gpui::size(
                    gpui::px(pedido.0).min(util.size.width * 0.94),
                    gpui::px(pedido.1).min(util.size.height * 0.94),
                );
                Bounds {
                    origin: util.origin
                        + gpui::point((util.size.width - tam.width) / 2., (util.size.height - tam.height) / 2.),
                    size: tam,
                }
            }
            None => Bounds::centered(None, gpui::size(gpui::px(pedido.0), gpui::px(pedido.1)), cx),
        };
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(gpui::size(gpui::px(900.), gpui::px(580.))),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("Cuarentena".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                #[cfg(target_os = "linux")]
                window_decorations: Some(gpui::WindowDecorations::Client),
                app_id: Some("cuarentena".into()),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| ventana::Launcher::new(window, cx)),
        )
        .expect("la ventana del launcher");
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        cx.activate(true);
    });
}
