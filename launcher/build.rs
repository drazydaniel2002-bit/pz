//! Mete el motor dentro del .exe y le pone su icono en Windows.
//!
//! `CUARENTENA_MOTOR=ruta/pz-client.exe cargo build --release` guarda el motor comprimido dentro del
//! launcher: un solo archivo para descargar. Sin la variable, el launcher usa el motor que tenga al lado.
use std::io::Write;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=CUARENTENA_MOTOR");
    println!("cargo:rerun-if-changed=assets/icono.ico");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let (comprimido, huella) = match std::env::var_os("CUARENTENA_MOTOR") {
        Some(ruta) => {
            println!("cargo:rerun-if-changed={}", ruta.to_string_lossy());
            let motor = std::fs::read(&ruta).unwrap_or_else(|e| panic!("CUARENTENA_MOTOR {ruta:?}: {e}"));
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
            gz.write_all(&motor).expect("comprimir el motor");
            let huella = <sha2::Sha256 as sha2::Digest>::digest(&motor);
            let huella: String = huella.iter().map(|b| format!("{b:02x}")).collect();
            (gz.finish().expect("comprimir el motor"), huella)
        }
        None => (Vec::new(), String::new()),
    };
    std::fs::write(out.join("motor.gz"), comprimido).expect("motor.gz");
    println!("cargo:rustc-env=CUARENTENA_MOTOR_HUELLA={huella}");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // Las DLL de antes de `main` se buscan solo en System32, nunca en la carpeta de Descargas.
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
    #[cfg(windows)]
    {
        let mut recurso = winresource::WindowsResource::new();
        recurso.set_icon("assets/icono.ico");
        recurso.set("FileDescription", "Cuarentena");
        recurso.set("ProductName", "Cuarentena");
        recurso.compile().expect("el icono del .exe");
    }
}
