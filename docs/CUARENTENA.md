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

Además: se pide la tarjeta gráfica dedicada, lo que queda fuera de la pantalla (cadáveres, objetos del suelo) no se
dibuja, y la versión publicada se compila con el perfil `dist`.

### Ciudades grandes

Una ciudad inventada, sin archivos del juego: 361 trozos de mapa cargados, 101.106 casillas y 140.208 objetos, con
edificios de tres a seis plantas. Es lo que tarda el **procesador** en cada fotograma; dibujarlo en la tarjeta va aparte.

| Qué | Antes | Ahora |
| --- | --- | --- |
| Cargar la ciudad | 119 s | 1,8 s |
| Un fotograma parado | 247 ms | 2,6 ms |
| Un fotograma corriendo | 278 ms | 3,4 ms |
| Un fotograma conduciendo | 525 ms | 6,8 ms |
| El peor tirón conduciendo | 717 ms | 31 ms |

Qué se cambió:

- **Nada recorre ya la ciudad entera en cada fotograma.** La luz, los edificios que se abren al acercarse, las
  chimeneas, los cadáveres, el agua y la memoria de Lua miraban todas las casillas cargadas. Ahora cada parte sabe en
  qué trozos hay algo suyo o qué ha cambiado.
- **El mapa se carga a ratos**: 3 ms por fotograma como mucho, y los cuatro trozos de cada bloque se montan de una vez.
- **La luz va en su propio hilo.** Un cambio de luz puede verse un par de fotogramas más tarde.
- Cada pasada de dibujo (agua, charcos, transparencias, niebla) mira solo las casillas que le tocan.
- **Lo que se dibuja por primera vez ya no para el juego**: cada clase de dibujo (el primer coche, el primer fuego) se
  compilaba en ese momento. Ahora las ya vistas se apuntan en `pipelines.txt` y se compilan en segundo plano al arrancar.
- De paso se arregló un fallo: al entrar o salir de un edificio, algunos tejados no se volvían a dibujar.

`city_fingerprint` compara, orden a orden, lo que se dibuja en 140 fotogramas antes y después: solo cambia el trozo del
fallo de los tejados. Con la luz en su hilo no hay comparación posible, porque depende de cuándo termina.

### Hordas

Zombis de prueba alrededor del jugador, con su inteligencia, su animación y su ropa. Se preparan para dibujar todos, los
vea el jugador o no:

| Zombis | Antes | Ahora |
| --- | --- | --- |
| 100 | 2,2 ms | 0,9 ms |
| 500 | 46 ms | 4,6 ms |
| 1.000 | 298 ms | 10,4 ms |
| 2.000 | 2.306 ms | 25,1 ms |

Aparte, dar las órdenes a la tarjeta cuesta unos 3 ms más por cada mil.

- Los zombis que nadie ve, o que están lejos, se calculan por turnos (de 30 a 8 veces por segundo) y en su turno avanzan
  todo el tiempo que esperaron, como el juego original. Se apaga con la opción del juego de actualizar por niveles.
- Se dibujan juntos en pocas órdenes si la tarjeta lo permite (casi cualquiera con Vulkan o DirectX 12). Si no, uno a uno.

### Medir

```bash
cargo run --release -p pz-kahlua --example speed
```

```bash
cargo run --release -p pz-gpu --example frame_cost
```

La ciudad y las hordas:

```bash
cargo test --release -p pz-engine --lib city_measure -- --ignored --nocapture
```

```bash
cargo test --release -p pz-engine --lib horde_cost_per_phase -- --ignored --nocapture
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

La superresolución de NVIDIA: el mundo se dibuja con menos píxeles y la tarjeta pone los demás a partir de las imágenes
anteriores. Va en `--dlss quality|balanced|performance|ultra|native` (`off` por defecto) y en «Gráficos» del launcher.
Si no se puede encender, el juego arranca igual y la consola dice por qué (`DLSS: off, …`).

- **Hace falta una NVIDIA RTX** y Vulkan. **Nadie lo ha visto funcionar todavía**: ni el contenedor ni GitHub Actions
  tienen una. Lo comprobado: compila y enlaza con el SDK de NVIDIA, y todo lo demás del camino (dibujar pequeño, mover la
  cámara menos de un píxel, vectores de movimiento, ampliar) pasa las pruebas con un ampliador nuestro en su lugar.
- Libera la tarjeta, no el procesador.
- Cada zombi y cada coche le dice a DLSS cuánto se ha movido entero, no cada brazo o rueda: ahí puede dejar algo de
  estela.
- La generación de fotogramas de NVIDIA (DLSS-G) no está: pide Streamline y una RTX 40. La nuestra va con DLSS.

El código está en `pz-gpu/src/temporal.rs` y `dlss.rs`, detrás de la opción `dlss` de Cargo. Para compilarlo hacen falta
el [SDK de DLSS](https://github.com/NVIDIA/DLSS) y las
[cabeceras de Vulkan](https://github.com/KhronosGroup/Vulkan-Headers), fuera del repositorio:

```bash
DLSS_SDK=/ruta/DLSS VULKAN_SDK=/ruta/Vulkan-Headers cargo build --profile dist -p pz-client --features dlss
```

**Licencia.** El SDK es de NVIDIA, no MIT ([su licencia](https://github.com/NVIDIA/DLSS/blob/main/LICENSE.txt)). Su DLL solo
puede repartirse dentro del programa: nunca se sube suelta, ni al repositorio ni a la Release. Sus avisos van en
`LICENCIAS.txt`. Antes de vender algo con DLSS hay que avisar a NVIDIA.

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
   de verdad, cuántos fotogramas da y si DLSS se enciende.
2. Arreglar lo que salga ahí, empezando por lo que impida jugar.
3. Los animales vivos y el multijugador.
