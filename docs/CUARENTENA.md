# Lo que añade Cuarentena a pz-rs

Partimos de `main` de [H4ZM47/pz-rs](https://github.com/H4ZM47/pz-rs) en `1049195d`. Aquí está lo hecho encima, lo que
es aproximado y lo que falta. El estado de cada parte del motor original sigue en [STATUS.md](STATUS.md) y
[ENGINE-WIRING.md](ENGINE-WIRING.md) (en inglés, del autor); esos dos solo
cuentan una parte de lo que se fusionó después de `1049195d`.

## Rendimiento

| Qué | Antes | Después | Con qué se midió |
| --- | --- | --- | --- |
| Lua: llamadas a métodos | 201 ms | 117 ms | ejemplo `speed` de `pz-kahlua` |
| Lua: cuentas | 242 ms | 99 ms | ídem |
| Lua: listas | 278 ms | 185 ms | ídem |
| Lua: registros | 193 ms | 81 ms | ídem |
| Un fotograma de 20.000 piezas | 5,2–6,8 ms | 3,5 ms | ejemplo `frame_cost` de `pz-gpu` |
| Un fotograma de 2.000 piezas | 2,3 ms | 0,8 ms | ídem |

Son medidas en un contenedor de 4 núcleos con Vulkan por software. No dicen cuántos fotogramas da el juego en un PC:
eso hay que medirlo jugando.

Además: se pide la tarjeta gráfica dedicada, los cadáveres se actualizan una vez por minuto del juego y no en cada
fotograma, lo que queda fuera de la pantalla (cadáveres, objetos del suelo) no se dibuja, y la versión publicada se
compila con el perfil `dist`.

### Medir

```bash
cargo run --release -p pz-kahlua --example speed
```

```bash
cargo run --release -p pz-gpu --example frame_cost
```

Jugando: `--show-fps` pone en el título los fotogramas vistos, los dibujados y los peores, y al cerrar el motor escribe
el resumen (`frame rate: …`). El launcher lo enseña abajo.

## Generación de fotogramas

`--frame-gen N` (1 a 4) enseña N imágenes por cada una que dibuja el motor. Es nuestra (`pz-gpu/src/frame_gen.rs`) y va
en cualquier tarjeta. El motor sabe cómo se movió la cámara; lo que se mueve solo (zombis, personajes, coches) se busca
en la GPU por bloques de 8 píxeles. La interfaz se dibuja aparte en cada imagen, así que no se deforma.

Comparada con las imágenes intermedias de verdad de una escena de prueba: 29,5 dB en una calle y 30,5 dB en una horda de
90, en las zonas que se mueven. Mezclar las dos imágenes sin más da 19 dB.

Enseña la imagen un fotograma más tarde. Con menos de 30 dibujados por segundo, ese retraso se nota: mejor bajar
gráficos que subir el multiplicador.

## Resolución del mundo

`--world-scale N` (50 a 100) dibuja el mundo con el N % de los píxeles de cada lado y lo amplía; al 67 % son menos de la
mitad de los píxeles. La interfaz se dibuja encima, a la resolución de la pantalla. Va en cualquier tarjeta
(`Gpu::set_world_scale`, filtro en `pz-gpu/src/screen.wgsl`).

Solo ayuda si el límite es la tarjeta gráfica. Un fotograma de prueba de 1920×1080, con Vulkan
por software: 52 ms completo, 45 ms al 83 %, 39 ms al 67 % y 32 ms al 50 %. En una tarjeta de verdad las cifras serán
otras: hay que medirlo.

Lo mismo en tu tarjeta:

```bash
cargo run --release -p pz-gpu --example world_scale -- 2560 1440
```

## DLSS

**No está hecho.** Lo que falta, por orden:

1. Reescalado (DLSS Super Resolution). El mundo ya se dibuja pequeño aparte de la interfaz («Resolución del mundo»), que
   es la mitad del camino. Falta ampliar con DLSS en vez de con nuestro filtro: la biblioteca `dlss_wgpu` 6 va con
   nuestro wgpu 30 (solo en Vulkan). Pide el SDK de NVIDIA, con su propia licencia: la tiene que aceptar el dueño del
   proyecto, y no permite subirlo suelto al repositorio. Y hay que darle profundidad, vectores de movimiento y mover la
   cámara menos de un píxel en cada fotograma.
2. Generación de fotogramas de NVIDIA (DLSS-G). Pide Streamline y una RTX 40 o posterior.

Para saber si compensa hay que medir primero en un PC. Este juego es casi todo 2D y suele ir limitado por el procesador:
reescalar solo ayuda si el límite es la tarjeta gráfica. Hay que probarlo en un Windows con una RTX; ni el contenedor ni
GitHub Actions tienen una.

## Lo que se recuperó de las ramas del autor

De las ramas sin fusionar del autor revisamos unas 70. Entraron 55. Compilan juntas y pasan las pruebas, pero **nadie las ha jugado
con el juego instalado**: cajas y mapas de alijos, reparación de objetos, comida que se pudre y se cocina, ensaladas,
guisos y demás platos con ingredientes a elegir, generadores,
compost y hornos, fuego, bancos y sillas, caídas, reaparición del botín, marcadores del mundo, contornos, cadáveres que
se pudren y reviven, objetos dibujados en el suelo, dormir, moscas, sonidos, la cámara al apuntar, y muchas funciones de
Lua que los menús del juego llaman.

Son aproximaciones, no copias fieles, y hay que compararlas con el original antes de fiarse:

- **Peces**: la fórmula de los bancos.
- **Cadáveres**: a qué horas cambian de aspecto.
- **Generadores**: el desgaste y el gasto de gasolina.
- **Compost**: la velocidad.
- **Platos**: cuánto mejora la comida el nivel de cocina.

No entraron:

- Las repetidas o casi vacías (`object-outlines`, `stash-system`, `loot-respawn-engine` y otras seis): `main` u otra rama
  ya lo hacía mejor.
- **Animales vivos** (`animal-population`, `animal-host-behavior`): grandes, sin dibujar todavía y sin forma de probarlas
  aquí.

Al juntarlas, unas pisaban funciones de otras en Lua: las opciones del juego perdían su nombre y las estaciones dejaban
de responder. `pz-lua-api/src/expose_clash_tests.rs` lo vigila.

## El launcher

Vive en `launcher/`, con su propio `Cargo.toml`, y usa GPUI. No comparte código con el motor: lo arranca como otro
programa con sus opciones (`pz-client --help`).

- `steam.rs` busca el juego; `partidas.rs`, las partidas; `ajustes.rs` guarda lo elegido y monta los argumentos.
- `motor.rs` saca el motor de dentro del `.exe` a `%LOCALAPPDATA%\Cuarentena\motor`, comprueba su huella y lo arranca. Lo
  que dice queda en `registros\ultimo.log`.
- `novedades.rs` mira `version.json` en la Release `cuarentena`, baja la versión nueva y la comprueba con su SHA-256. Solo
  funciona con el repositorio público: GitHub no deja bajar de una Release privada sin cuenta.
- El fondo y el icono se dibujan con `launcher/herramientas/*.py`; no son del juego.

Para probarlo sin tocar nada tuyo: `CUARENTENA_CASA` y `CUARENTENA_DATOS` cambian sus carpetas, `CUARENTENA_MOTOR_RUTA`
usa otro motor y `CUARENTENA_PAGINA` abre en otra página.

## Lo siguiente

1. **Jugarlo en Windows con el juego instalado** y mandar `registros\ultimo.log`. Es lo que más falta: dirá qué se rompe
   de verdad y cuántos fotogramas da.
2. Arreglar lo que salga ahí, empezando por lo que impida jugar.
3. Con esos números, decidir entre bajar el gasto del procesador o ponerse con DLSS.
4. Los animales vivos y el multijugador.
