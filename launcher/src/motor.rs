//! El motor: sacarlo del launcher, arrancarlo y seguir lo que dice.
use crate::ajustes::{Ajustes, Inicio};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};

/// El motor comprimido que mete `build.rs` (vacío si se compiló sin él).
static MOTOR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/motor.gz"));
/// La DLL de DLSS, que el motor busca a su lado (vacía si se compiló sin ella).
static DLSS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/dlss.gz"));
const HUELLA_DLSS: &str = env!("CUARENTENA_DLSS_HUELLA");
const NOMBRE_DLSS: &str = "nvngx_dlss.dll";
/// El SHA-256 del motor sin comprimir.
const HUELLA: &str = env!("CUARENTENA_MOTOR_HUELLA");
const NOMBRE: &str = if cfg!(windows) { "pz-client.exe" } else { "pz-client" };

fn huella(b: &[u8]) -> String {
    <sha2::Sha256 as sha2::Digest>::digest(b).iter().map(|b| format!("{b:02x}")).collect()
}

/// El ejecutable del motor, listo para arrancar.
pub fn preparar() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("CUARENTENA_MOTOR_RUTA") {
        return Ok(PathBuf::from(p));
    }
    if !MOTOR.is_empty() {
        let motor = sacar(MOTOR, HUELLA, &crate::rutas::launcher().join("motor"))?;
        if !DLSS.is_empty() {
            poner(DLSS, HUELLA_DLSS, &motor.with_file_name(NOMBRE_DLSS))?;
        }
        return Ok(motor);
    }
    let al_lado = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join(NOMBRE)));
    al_lado.filter(|p| p.is_file()).ok_or_else(|| format!("Falta el motor: pon {NOMBRE} al lado del launcher."))
}

/// Deja el motor en `carpeta/<huella>/`. Si ya está y es el mismo, no toca nada.
fn sacar(comprimido: &[u8], esperada: &str, carpeta: &Path) -> Result<PathBuf, String> {
    let destino = carpeta.join(&esperada[..12]).join(NOMBRE);
    if !poner(comprimido, esperada, &destino)? {
        return Ok(destino);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&destino, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    // Los motores de versiones anteriores ya no hacen falta.
    if let Ok(viejos) = std::fs::read_dir(carpeta) {
        for v in viejos.flatten().map(|v| v.path()).filter(|v| Some(v.as_path()) != destino.parent()) {
            let _ = std::fs::remove_dir_all(v);
        }
    }
    Ok(destino)
}

/// Descomprime en `destino` lo que tenga la huella `esperada`; `false` si ya estaba.
fn poner(comprimido: &[u8], esperada: &str, destino: &Path) -> Result<bool, String> {
    if std::fs::read(destino).is_ok_and(|b| huella(&b) == esperada) {
        return Ok(false);
    }
    let mut entero = Vec::new();
    flate2::read::GzDecoder::new(comprimido)
        .read_to_end(&mut entero)
        .map_err(|e| format!("El motor que trae el launcher está dañado: {e}"))?;
    if huella(&entero) != esperada {
        return Err("El motor que trae el launcher está dañado: vuelve a descargarlo.".into());
    }
    crate::rutas::escribir(destino, &entero).map_err(|e| format!("No se pudo guardar el motor en {}: {e}", destino.display()))?;
    Ok(true)
}

/// Lo que cuenta una partida en marcha.
#[derive(Clone, Debug, PartialEq)]
pub enum Aviso {
    Linea(String),
    /// Terminó: bien, o con su código.
    Fin { bien: bool, codigo: Option<i32> },
}

pub struct Partida {
    pub avisos: Receiver<Aviso>,
    pid: u32,
}

fn seguir(salida: impl Read + Send + 'static, a: Sender<Aviso>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut lector = BufReader::new(salida);
        let mut linea = Vec::new();
        while lector.read_until(b'\n', &mut linea).is_ok_and(|n| n > 0) {
            let texto = String::from_utf8_lossy(&linea).trim_end().to_string();
            linea.clear();
            if a.send(Aviso::Linea(texto)).is_err() {
                // La ventana se cerró: se sigue leyendo para que el juego no se atasque al escribir.
                continue;
            }
        }
    })
}

/// Arranca el motor. Todo lo que diga llega por `avisos` y queda en `registros/ultimo.log`.
pub fn arrancar(motor: &Path, juego: &Path, ajustes: &Ajustes, inicio: &Inicio) -> Result<Partida, String> {
    let datos = crate::rutas::datos();
    std::fs::create_dir_all(&datos).map_err(|e| format!("No se pudo crear {}: {e}", datos.display()))?;
    let registros = crate::rutas::launcher().join("registros");
    let _ = std::fs::create_dir_all(&registros);
    let _ = std::fs::rename(registros.join("ultimo.log"), registros.join("anterior.log"));
    let mut orden = Command::new(motor);
    orden
        .args(ajustes.argumentos(juego, &datos, inicio))
        .current_dir(juego)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Sin ventana de consola, y por delante de lo que haya abierto (navegador, Discord): los
        // tirones de los demás programas no le quitan el procesador al juego.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;
        orden.creation_flags(CREATE_NO_WINDOW | ABOVE_NORMAL_PRIORITY_CLASS);
    }
    let mut hijo: Child = orden.spawn().map_err(|e| format!("No se pudo abrir el motor: {e}"))?;
    let pid = hijo.id();
    let (a, avisos) = channel();
    let (crudo, lineas) = channel();
    let lectores = [
        seguir(hijo.stdout.take().expect("stdout"), crudo.clone()),
        seguir(hijo.stderr.take().expect("stderr"), crudo),
    ];
    std::thread::spawn(move || {
        let mut registro = std::fs::File::create(registros.join("ultimo.log")).ok();
        // Los segundos que lleva abierto: así se ve dónde se quedó esperando.
        let abierto = std::time::Instant::now();
        for aviso in lineas {
            if let (Aviso::Linea(l), Some(r)) = (&aviso, registro.as_mut()) {
                let _ = writeln!(r, "{:7.2} {l}", abierto.elapsed().as_secs_f32());
            }
            let _ = a.send(aviso);
        }
        for l in lectores {
            let _ = l.join();
        }
        let estado = hijo.wait();
        let _ = a.send(Aviso::Fin {
            bien: estado.as_ref().is_ok_and(|e| e.success()),
            codigo: estado.ok().and_then(|e| e.code()),
        });
    });
    Ok(Partida { avisos, pid })
}

/// El registro de la última partida para copiarlo: entero o, si es enorme, el principio y el final.
/// Lo del principio (la tarjeta, la versión del juego, qué no se ha podido leer) hace tanta falta como el final.
pub fn registro() -> Option<String> {
    let texto = std::fs::read(crate::rutas::launcher().join("registros").join("ultimo.log")).ok()?;
    Some(recortar(&String::from_utf8_lossy(&texto), 2000, 4000)).filter(|t| !t.is_empty())
}

fn recortar(texto: &str, principio: usize, final_: usize) -> String {
    let lineas: Vec<&str> = texto.lines().collect();
    if lineas.len() <= principio + final_ {
        return lineas.join("\n");
    }
    let quitadas = lineas.len() - principio - final_;
    let aviso = format!("[... {quitadas} líneas más en registros/ultimo.log ...]");
    [&lineas[..principio], &[aviso.as_str()], &lineas[lineas.len() - final_..]].concat().join("\n")
}

impl Partida {
    /// Cierra el juego a la fuerza (se ha quedado colgado): lo que no se haya guardado se pierde.
    pub fn matar(&self) {
        let pid = self.pid.to_string();
        let _ = if cfg!(windows) {
            Command::new("taskkill").args(["/F", "/PID", &pid]).status()
        } else {
            Command::new("kill").args(["-9", &pid]).status()
        };
    }
}

/// La tarjeta gráfica («NVIDIA GeForce RTX 3060 (vulkan, driver 576.02)») sin el controlador.
pub fn grafica(linea: &str) -> String {
    linea.rfind(" (vulkan").or_else(|| linea.rfind(" (dx12")).or_else(|| linea.rfind(" (metal")).map_or(linea, |i| &linea[..i]).to_string()
}

/// El resumen del motor («9000 frames, 59.8 drawn per second, 1% low 54.2») en español.
pub fn ritmo(resumen: &str) -> String {
    let mut partes = resumen.split(", ");
    let media = partes.find_map(|p| p.strip_suffix(" drawn per second"));
    let peor = partes.find_map(|p| p.strip_prefix("1% low "));
    let entero = |n: &str| n.parse::<f32>().ok().map(|n| n.round() as u32);
    match (media.and_then(entero), peor.and_then(entero)) {
        (Some(m), Some(p)) => format!("{m} dibujados por segundo, {p} en los peores momentos"),
        _ => resumen.to_string(),
    }
}

/// Cómo le fue a DLSS («on», o «off, it needs an NVIDIA RTX card…») en español.
pub fn dlss(estado: &str) -> String {
    match estado.strip_prefix("off, ") {
        None => "En la última partida estuvo encendido.".into(),
        Some(p) if p.starts_with("it needs an NVIDIA RTX card") => "En la última partida no se usó: hace falta una tarjeta NVIDIA RTX.".into(),
        Some(p) => format!("En la última partida no se pudo encender ({p}). Prueba con el controlador de NVIDIA al día."),
    }
}

/// Lo que se enseña cuando el juego se cierra mal: la línea que lo explica, sin rodeos.
pub fn motivo(consola: &[String], codigo: Option<i32>) -> String {
    let busca = |f: &dyn Fn(&str) -> bool| consola.iter().rev().take(200).find(|l| f(l)).cloned();
    busca(&|l| l.contains("panicked at"))
        .and_then(|l| {
            // El mensaje va en la línea siguiente a «panicked at».
            let i = consola.iter().rposition(|x| *x == l)?;
            consola.get(i + 1).cloned().or(Some(l))
        })
        .or_else(|| busca(&|l| l.starts_with("graphics: ") && l.contains("rror")))
        .or_else(|| busca(&|l| !l.trim().is_empty() && !["frame rate:", "graphics:", "DLSS:"].iter().any(|p| l.starts_with(p))))
        .unwrap_or_else(|| match codigo {
            Some(c) => format!("El motor se cerró con el código {c}."),
            None => "El sistema cerró el motor.".into(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comprimir(b: &[u8]) -> Vec<u8> {
        let mut g = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        g.write_all(b).unwrap();
        g.finish().unwrap()
    }

    #[test]
    fn el_registro_se_copia_con_su_principio() {
        let texto: String = (0..10).map(|i| format!("{i}\n")).collect();
        assert_eq!(recortar(&texto, 4, 6), "0\n1\n2\n3\n4\n5\n6\n7\n8\n9");
        assert_eq!(recortar(&texto, 2, 1), "0\n1\n[... 7 líneas más en registros/ultimo.log ...]\n9");
    }

    #[test]
    fn saca_el_motor_lo_repara_y_borra_los_viejos() {
        let base = crate::pruebas::carpeta("motor");
        std::fs::create_dir_all(base.join("viejo")).unwrap();
        std::fs::write(base.join("viejo/pz-client"), b"antiguo").unwrap();
        let (uno, h) = (comprimir(b"motor uno"), huella(b"motor uno"));
        let ruta = sacar(&uno, &h, &base).unwrap();
        assert_eq!(std::fs::read(&ruta).unwrap(), b"motor uno");
        assert!(!base.join("viejo").exists());
        // Un archivo a medias se vuelve a sacar.
        std::fs::write(&ruta, b"mot").unwrap();
        assert_eq!(std::fs::read(sacar(&uno, &h, &base).unwrap()).unwrap(), b"motor uno");
        // Lo que va a su lado, igual: solo se escribe si falta o no es el mismo.
        let (dll, hd) = (comprimir(b"dll"), huella(b"dll"));
        let al_lado = ruta.with_file_name(NOMBRE_DLSS);
        assert_eq!((poner(&dll, &hd, &al_lado), poner(&dll, &hd, &al_lado)), (Ok(true), Ok(false)));
        assert_eq!(std::fs::read(&al_lado).unwrap(), b"dll");
        assert_eq!(sacar(&uno, &h, &base).unwrap(), ruta);
        assert!(al_lado.exists());
        // Lo que no cuadra con su huella nunca se instala.
        assert!(sacar(&comprimir(b"otro"), &h.replace(|c: char| c.is_ascii_digit(), "a"), &base).is_err());
        assert!(sacar(&uno[..uno.len() / 2], &huella(b"x"), &base).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn arranca_sigue_y_cuenta_como_acabo() {
        use std::os::unix::fs::PermissionsExt;
        let base = crate::pruebas::carpeta("arrancar");
        let _casa = crate::pruebas::casa(&base);
        let motor = base.join("falso.sh");
        std::fs::write(&motor, "#!/bin/sh\necho \"graphics: GPU / Vulkan\"\necho \"$@\"\necho mal >&2\nexit 3\n").unwrap();
        std::fs::set_permissions(&motor, std::fs::Permissions::from_mode(0o755)).unwrap();
        let p = arrancar(&motor, &base, &Ajustes::default(), &Inicio::Menu).unwrap();
        let todo: Vec<Aviso> = p.avisos.iter().collect();
        assert_eq!(todo.last(), Some(&Aviso::Fin { bien: false, codigo: Some(3) }));
        assert!(todo.contains(&Aviso::Linea("mal".into())));
        assert!(todo.iter().any(|a| matches!(a, Aviso::Linea(l) if l.contains("--frame-gen auto"))));
        let registro = std::fs::read_to_string(base.join("launcher/registros/ultimo.log")).unwrap();
        assert!(registro.contains("graphics: GPU / Vulkan") && registro.contains("mal"));
        assert!(arrancar(&base.join("no esta"), &base, &Ajustes::default(), &Inicio::Menu).is_err());
    }

    #[test]
    fn la_grafica_y_el_ritmo_se_entienden() {
        assert_eq!(grafica("NVIDIA GeForce RTX 3060 (vulkan, driver NVIDIA 576.02)"), "NVIDIA GeForce RTX 3060");
        assert_eq!(
            grafica("llvmpipe (LLVM 20.1.2, 256 bits) (vulkan, driver llvmpipe Mesa 25.2.8 (LLVM 20.1.2))"),
            "llvmpipe (LLVM 20.1.2, 256 bits)"
        );
        assert_eq!(ritmo("9000 frames, 59.8 drawn per second, 1% low 54.2"), "60 dibujados por segundo, 54 en los peores momentos");
        assert_eq!(ritmo("otra cosa"), "otra cosa");
        assert!(dlss("on").contains("encendido"));
        assert!(dlss("off, it needs an NVIDIA RTX card, and this is a llvmpipe").contains("hace falta"));
        assert!(dlss("off, the driver lacks a Vulkan extension it needs").contains("Vulkan extension"));
    }

    #[test]
    fn el_motivo_es_el_error_y_no_la_ultima_linea_cualquiera() {
        let c = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let panico = c(&["graphics: X / Vulkan", "thread 'main' panicked at crates/a.rs:1:2:", "índice fuera", "note: run with"]);
        assert_eq!(motivo(&panico, Some(101)), "índice fuera");
        let error = c(&["open game JAR: no such file", "frame rate: 60 FPS"]);
        assert_eq!(motivo(&error, Some(1)), "open game JAR: no such file");
        assert_eq!(motivo(&[], Some(5)), "El motor se cerró con el código 5.");
        assert_eq!(motivo(&[], None), "El sistema cerró el motor.");
    }
}
