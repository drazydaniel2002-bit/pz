# Cuarentena

Nuestro launcher de Project Zomboid (build 42) con el motor del juego reescrito en Rust: sin Java, sin
Lua en C y con generación de fotogramas propia. Continúa [pz-rs](https://github.com/H4ZM47/pz-rs), de
H4ZM47 (licencia MIT); su historial completo está en este repositorio.

**Hace falta tu copia del juego.** Aquí no hay mapas, texturas, sonidos ni scripts del juego: el motor los
lee de tu instalación de Steam. Proyecto no oficial, sin relación con The Indie Stone.

## Descargar y jugar

1. Baja **[Cuarentena.zip](https://github.com/drazydaniel2002-bit/pz/releases/download/cuarentena/Cuarentena.zip)**. El
   enlace es siempre el de la última versión.
2. Descomprímelo entero (clic derecho, «Extraer todo») y abre `Cuarentena.exe`. Encuentra Project Zomboid en tus
   bibliotecas de Steam; si no, elige la carpeta tú.
3. «Jugar» abre el menú del juego. «Partidas» empieza una con un superviviente al azar o carga una guardada.

Las partidas van a `Zomboid-rs`, en tu carpeta de usuario. Las del juego original, en `Zomboid`, no se tocan.

Windows puede avisar de que no conoce el programa, porque no está firmado: «Más información» y «Ejecutar
de todas formas». Si lo que dice es que tiene un virus, no lo abras ni apagues el antivirus: avísanos con el nombre
que ponga en «Historial de protección».

## Qué funciona y qué falta

El motor todavía no es el juego completo. Lo que se sabe de cada parte está en
[docs/STATUS.md](docs/STATUS.md) y [docs/ENGINE-WIRING.md](docs/ENGINE-WIRING.md); lo que añadimos nosotros, en
[docs/CUARENTENA.md](docs/CUARENTENA.md).

| | |
| --- | --- |
| Crear un mundo, moverse, hacer una acción, guardar y volver a cargar | Comprobado por el autor en macOS con el juego instalado |
| Lo mismo en Windows y Linux | Compila y pasa las pruebas; **falta jugarlo con el juego instalado** |
| Generación de fotogramas ×2, ×3 y ×4 | Hecha, para cualquier tarjeta gráfica |
| Dibujar el mundo más pequeño y ampliarlo | Hecho, para cualquier tarjeta gráfica; los menús no pierden nitidez. Por defecto se ajusta solo |
| Gráficas integradas y antiguas | Vulkan, DirectX 12 u OpenGL. Medido con gráficos por software; **falta jugarlo en una** |
| Ciudades grandes y hordas | Medidas con una ciudad y hordas de prueba: ver «Rendimiento» en [docs/CUARENTENA.md](docs/CUARENTENA.md) |
| DLSS (superresolución), para NVIDIA RTX | Hecho; se enciende en una RTX 4070, **falta verlo en partida**. Apagado por defecto |
| Project Zomboid 42.23 (la última) | Entra al menú y deja crear la partida, confirmado por un jugador. La versión 15 arregla el cierre al entrar al mapa; **falta confirmarlo en partida** |
| Vídeos del menú, conducir y el resto de los menús | Hechos con pruebas propias; **falta jugarlos con el juego instalado** |
| Animales vivos | Hechos con pruebas propias; **falta verlos en partida** |
| Sonido y música | Arreglados en la versión 15 con pruebas propias; **falta oírlos con el juego instalado** |
| Multijugador | Falta |

## Compilar

Con [Rust](https://rustup.rs) estable. En Linux hacen falta además `libasound2-dev libudev-dev
libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libx11-dev libxcb1-dev`.

El motor solo:

```bash
cargo run --release -p pz-client -- --show-fps
```

El launcher con el motor dentro, como el que se publica:

```bash
cargo build --profile dist -p pz-client
```

```bash
cd launcher && CUARENTENA_MOTOR=../target/dist/pz-client cargo build --release
```

Con DLSS hace falta además el SDK de NVIDIA: ver «DLSS» en [docs/CUARENTENA.md](docs/CUARENTENA.md).

GitHub hace lo mismo con cada cambio en `main` (`.github/workflows/cuarentena.yml`) y deja el `.exe` en la Release
`cuarentena`, siempre con el mismo enlace.

## Licencias

El motor y el launcher son MIT ([LICENSE](LICENSE)). La DLL de DLSS que va en el `.zip` es de NVIDIA y tiene su
propia licencia. Las letras del launcher son Barlow y Barlow Condensed, esta con otro nombre (SIL Open
Font License, `launcher/assets/fuentes/OFL.txt`). Los avisos de lo que el motor adapta de otros están en cada módulo, y los
de todas las bibliotecas que van en el programa, en su `LICENCIAS.txt`.
