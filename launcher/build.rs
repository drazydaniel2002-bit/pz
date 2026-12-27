//! Apunta en el launcher qué motor es el suyo y le pone su icono y sus datos en Windows.
//!
//! `CUARENTENA_MOTOR=ruta/pz-client.exe cargo build --release` guarda el SHA-256 de ese motor, que va
//! a su lado en el .zip. Sin la variable, el launcher usa el motor que tenga al lado, sea cual sea.

fn main() {
    println!("cargo:rerun-if-changed=assets/icono.ico");
    println!("cargo:rerun-if-env-changed=CUARENTENA_MOTOR");
    let huella = std::env::var_os("CUARENTENA_MOTOR").map_or_else(String::new, |ruta| {
        println!("cargo:rerun-if-changed={}", ruta.to_string_lossy());
        let motor = std::fs::read(&ruta).unwrap_or_else(|e| panic!("CUARENTENA_MOTOR {ruta:?}: {e}"));
        <sha2::Sha256 as sha2::Digest>::digest(motor).iter().map(|b| format!("{b:02x}")).collect()
    });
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
        recurso.set("FileDescription", "Cuarentena, launcher para Project Zomboid");
        recurso.set("ProductName", "Cuarentena");
        recurso.set("OriginalFilename", "Cuarentena.exe");
        recurso.set("LegalCopyright", "Licencia MIT");
        recurso.compile().expect("el icono del .exe");
    }
}
