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
| Cargar la ciudad | 119 s | 1,0 s |
| Un fotograma parado | 247 ms | 1,9 ms |
| Un fotograma corriendo | 278 ms | 2,6 ms |
| Un fotograma conduciendo | 525 ms | 4,9 ms |
| El peor tirón conduciendo | 717 ms | 12 ms |

Qué se cambió:

- **Nada recorre ya la ciudad entera en cada fotograma.** La luz, los edificios que se abren al acercarse, las
  chimeneas, los cadáveres, el agua y la memoria de Lua miraban todas las casillas cargadas. Ahora cada parte sabe en
  qué trozos hay algo suyo o qué ha cambiado.
- **El mapa se carga a ratos**: 3 ms por fotograma como mucho, trozo a trozo.
- **Lo que viene se prepara antes de llegar** (`pz-world/src/streamer/ahead.rs`). Otro hilo lee del disco las celdas y los
  trozos guardados de alrededor, y los trozos nuevos hacia donde va el jugador se montan en los fotogramas libres. Quieto
  no se prepara nada.
- **Guardar no para el juego**: lo que se deja atrás, los coches y el jugador los escribe otro hilo. Al guardar a mano y al
  salir se espera a que esté en el disco.
- **La luz va en su propio hilo y solo calcula lo que cambia.** Una pasada: quieto, de 21 ms a 0,01; andando, de 25 a 2,7;
  en coche, de 31 a 5,9. Un cambio de luz puede verse un par de fotogramas más tarde.
- Cada pasada de dibujo (agua, charcos, transparencias, niebla) mira solo las casillas que le tocan.
- **Lo que se dibuja por primera vez ya no para el juego**: cada clase de dibujo (el primer coche, el primer fuego) se
  compilaba en ese momento. Ahora las 38 habituales van en una lista dentro del programa y están listas antes del primer
  fotograma; las demás se apuntan en `pipelines.txt` y se compilan en segundo plano al arrancar.
- **La memoria la reparte [mimalloc](https://github.com/microsoft/mimalloc)** (Microsoft, MIT), no el sistema: el juego la pide
  miles de veces por fotograma. En Linux, alrededor de un 20 % menos por fotograma; en Windows no está medido.
- **Las tablas de Lua con cada casilla y objeto crecen por partes.** Con más de 200.000 anotados, cada vez que se llenaban se
  recolocaban enteras y el juego se paraba hasta 7 ms.
- **Sin electricidad ya no se repasan todos los interruptores por cada habitación** en cada fotograma: cada una tiene los suyos.
- De paso se arreglaron dos fallos: al entrar o salir de un edificio, algunos tejados no se volvían a dibujar; y lejos de
  donde se empezó la partida todo quedaba a oscuras, porque la luz no seguía al jugador.

`city_fingerprint` compara, orden a orden, lo que se dibuja en 140 fotogramas antes y después: solo cambia el trozo del
fallo de los tejados. La luz se comparó aparte, casilla a casilla, con la biblioteca de antes: 140 paseos al azar por una
ciudad inventada, todos iguales.

### Hordas

Zombis de prueba alrededor del jugador, con su inteligencia, su animación y su ropa. Se preparan para dibujar todos, los
vea el jugador o no:

| Zombis | Antes | Ahora |
| --- | --- | --- |
| 100 | 2,2 ms | 0,5 ms |
| 500 | 46 ms | 2,1 ms |
| 1.000 | 298 ms | 4,8 ms |
| 2.000 | 2.306 ms | 11,1 ms |

Aparte, dar las órdenes a la tarjeta cuesta unos 3 ms más por cada mil.

Las dos cosas a la vez, con solo dos núcleos: la ciudad de antes llena, y un disparo cada tres segundos que hace venir a
cientos por las calles:

| Zombis reales alrededor | Media | Peor fotograma |
| --- | --- | --- |
| 1.208 | 4,0 ms | 6 ms |
| 3.020 | 7,7 ms | 11 ms |

(Estos van sin ropa: la ciudad de prueba no tiene.) Conduciendo por ella con 8 zombis por trozo de mapa: 6,0 ms de media y
13 el peor; cuando los de cada calle nueva se creaban todos a la vez, 7,8 y 21.

- Los zombis que nadie ve, o que están lejos, se calculan por turnos (de 30 a 8 veces por segundo) y en su turno avanzan
  todo el tiempo que esperaron, como el juego original. Se apaga con la opción del juego de actualizar por niveles.
- **Buscar el camino va en su propio hilo**, 20 veces por segundo, como en el juego original: un zombi que no tiene por dónde
  llegar lo mira todo antes de rendirse. Y cuesta menos de la mitad: el peor caso, de 9,5 ms a 2,7, con los mismos caminos.
- **La población que aún no se ve, también** (los miles de zombis de una ciudad que andan más allá del mapa cargado). Su
  pasada, 10 veces por segundo, paraba el juego:

  | Zombis sin ver | Antes, de media | Antes, al oír un disparo | Ahora espera el juego |
  | --- | --- | --- | --- |
  | 5.000 | 0,8 ms | 14 ms | 0,1 ms |
  | 20.000 | 3,5 ms | 76 ms | 0,02 ms |
  | 60.000 | 9,0 ms | 180 ms | 0,01 ms |

  En su hilo, la pasada del disparo cuesta un tercio que antes. Con hilo o sin él, cada zombi acaba en el mismo sitio.
- **Los zombis de una calle que entra en el mapa se crean a ratos**, 1 ms por fotograma, y no todos en el mismo. Y cada uno
  cuesta una quinta parte: casi todo era montarle los iconos de estado del jugador, que ahora se copian ya hechos.
  En ese milisegundo entra también vestirlos: el motor mide lo que tarda en tu equipo y con la ropa del juego, y crea
  menos a la vez si hace falta.
- **Un zombi que anda ya no copia la ficha entera de cada objeto de su casilla**, dos veces por paso, para ver si pisa un
  arbusto: la lee donde está. Cuantas más cosas haya en el suelo, más ahorra.
- La horda ya no se repasa ocho veces por fotograma buscando quién está cerrando una ventana (solo pueden los
  jugadores), y la pared entre dos casillas pegadas se pregunta una vez.
- La lista de zombis que se le pasa a la población cada 5 segundos ya no se hace en cada fotograma.
- Se dibujan juntos en pocas órdenes si la tarjeta lo permite (casi cualquiera con Vulkan o DirectX 12). Si no, uno a uno.
- Los huesos de los que se van a ver se colocan entre todos los núcleos.
- La ropa se monta solo para los que están en pantalla, unos pocos por fotograma.

### La partida de verdad (versión 16)

Las medidas de arriba son con ciudades y hordas inventadas. Con el mapa y el Lua del juego (Louisville, 349 zombis
alrededor) salió un gasto que ahí no se veía, y casi la mitad del fotograma era copiar cosas:

- Cada zombi copiaba en cada fotograma la tabla entera de vallas dobladas (`bind_bent_fences.rs`): 3,4 ms.
- Los coches copiaban en cada fotograma la lista de todos los archivos del juego, y leían del disco otra vez la forma de
  cada uno (`world_vehicles.rs`, `ModelCache`): 4 ms y un tirón por coche.
- El contorno de cada coche se calculaba otra vez por cada zombi, y la ropa de cada zombi se comparaba prenda a prenda en
  todos los fotogramas; ahora, solo los coches que están cerca y uno de cada tres fotogramas.

De 21,4 a 12,4 ms por fotograma en la máquina de prueba (4 hilos, con la gráfica hecha por el procesador).

Para la versión siguiente: las animaciones de las personas y de los zombis (1538) se leen detrás de la pantalla de carga
(`WorldModels::read_ahead`). En la 16 el juego se para al cerrar la guía mientras las lee, 0,7 s aquí y más con un disco
lento.

### Veinte mil zombis juntos (versión 17)

La prueba de fuego: una horda entera alrededor del jugador (de 6 a 58 casillas) en Louisville, con el Lua del juego y sin
tarjeta gráfica (dibuja el procesador, 4 núcleos). El reloj del juego va a 60 FPS:

| Zombis | Versión 16 | Ahora |
| --- | --- | --- |
| 1 049 | 20,2 ms, 49 FPS | unos 14 ms, 70 FPS |
| 5 044 | 40,8 ms, 25 FPS | unos 18 ms, 54 FPS |
| 18 180 | 102 ms, 10 FPS | unos 33 ms, 30 FPS |

De una pasada a otra cambian hasta 2 ms. En la última fila, casi 5 son del guion de la prueba, que cuenta la horda desde
Lua cada 20 fotogramas; el del juego no lo hace.

En la versión 16 era una espiral: los turnos se reparten por tiempo, así que cuanto más lento va el juego, más zombis tocan en cada
fotograma y más lento va. De los 159 ms de un fotograma medio, unos 140 son turnos (pensar, moverse y animarse, unos 11 µs
cada uno), 7 la vista del jugador, 7 quitar trozos de mapa y 3 separar a los que se pisan. Dibujarlos casi no cuenta: en
pantalla caben unos cien.

Lo que cambia:

- `zombie_turns.rs`: la horda tiene un tiempo por fotograma (4 ms; `PZ_HORDE_MS` pone otro y 0 lo quita). Si no cabe, esperan
  más, por este orden, los que nadie ve (sobre todo los que están quietos) y luego los que se ven de lejos. Los que
  están a menos de 6 casillas no esperan nunca. Nadie pierde tiempo: en su turno avanzan todo lo esperado.
- `world_ragdolls.rs`, `world_models.rs`, `state/vars.rs`: el turno de un zombi que no hace nada especial es más corto
  (sin pasar por la física de muñecos, sin comparar su ropa cada vez, sin buscar cada variable por su nombre).
- `player/los.rs`: la vista del jugador solo mira a los que están en casillas que ve o podría ver.
- `zombie/places.rs`: cuando una fila de mapa queda atrás, sus zombis se buscan de una vez. Antes era la lista entera por
  cada trozo y otra vez por cada zombi: con la horda, un parón de hasta 0,9 s.
- `pz-jobs::boxes`: recorrer la horda entera es sobre todo esperar a la memoria de cada zombi. Se pide unos cuantos antes
  de que le toque (`GameCharacter::WHERE`, `UPDATE`…), y el índice por número se guarda de una fase a la siguiente
  (`character_index.rs`). El resultado es el mismo: de 37 a 33 ms.
- Memoria que no se devolvía: cada turno de cada zombi apuntaba una petición de chat que nadie leía (con 3 000 zombis, 11 MB
  por segundo), y las animaciones acabadas se quedaban en una lista. Ahora, tras 40 s con esos 3 000, la memoria no sube.

De paso, al repasar las peticiones del que camina solo (`path_mover.rs`): abre las puertas cerradas de su camino si no
están con llave, y se gira hacia la ventana o el coche; antes se pedía y nadie lo hacía.

### Repartir la horda y no pintar de más (versión 18)

La misma prueba, con los 18 180 zombis persiguiendo al jugador. Milisegundos de juego por fotograma, sin contar lo que tarda
el procesador en hacer de tarjeta gráfica (en un equipo de verdad lo hace la gráfica):

| Caso | Versión 17 | Versión 18 |
| --- | --- | --- |
| 18 180 persiguiendo | 33,2 ms | 13,8 ms |
| 18 180 quietos | unos 30 ms | 9,4 ms |
| Cruzar mapa nuevo sin parar, sin horda | 13,4 ms | 7,5 ms |
| Memoria del proceso, con la horda | 7,9 GB | 3,0 GB |

**Procesador**

- `pz-jobs` (`gather`, `change`, `gather_some`): lo que se hace con cada zombi de la lista (a quién le toca, quién se ve,
  quién roza a quién) va repartido entre los núcleos, siempre con el mismo resultado que uno por uno.
- `sight.rs`, `spot.rs`: lo que ve cada jugador se apunta una vez por fotograma en bits, y no se pregunta casilla a casilla.
- `zombie_turns.rs`: el que solo piensa (quieto y sin nadie a la vista) no pasa por la animación, y el que camina donde
  nadie lo ve sigue andando sin ella hasta 0,9 o 1,8 s.
- `effort.rs`: si el equipo no llega a su ritmo durante un rato, los menús se repintan menos y la horda espera algo más. En
  cuanto le sobra tiempo, vuelve a lo normal.
- Los menús se dibujan de nuevo solo si algo cambió (`KeptUi`).
- Quitar un trozo de mapa con la horda encima buscaba a cada zombi por toda la lista: ahora van todos de una vez
  (`remove_zombies`). El guardado automático reparte el mapa y lo demás en momentos distintos.

**Gráfica**. Se midió qué se pintaba en cada pasada, y en una pantalla de 0,92 millones de píxeles se tocaban unos 16,5:

- `drawn.rs`: cada trozo de mapa es una imagen de 1024 × 1024 casi vacía, y se ponen unas treinta por fotograma. Se
  apunta dónde hay algo y solo se pinta eso: de 6,7 a 1,5 millones de píxeles.
- `Wipe`: los siete borrados de pantalla entera los hace la gráfica al empezar la pasada, sin pintar nada.
- `vispoly.wgsl`: el oscurecido de lo que no se ve leía 25 texeles por píxel de una textura sin transparencia, y la suma
  siempre daba 1. Fuera.
- `screen.wgsl`: el grano de la imagen (un tercio de un nivel de color, de 256) pide un seno por píxel en vez de doce. Con las
  gafas de visión nocturna, donde sí se ve, es el de siempre.
- Las copias pequeñas de cada trozo se hacen cuando la cámara está lo bastante lejos para usarlas; antes, diez por trozo
  siempre.

Cruzando mapa nuevo, un fotograma con todo (dibujado por el procesador) pasa de 135 a 76 ms.

**Memoria**

- Los mapas de profundidad van en un canal en vez de cuatro, y lo que casi todos los zombis tienen igual se guarda una vez
  (`Alike`).
- Las texturas destruidas (el mapa del mundo, los vídeos) no se borraban de la tarjeta. Un coche cuya textura llegaba tarde
  se quedaba sin ella.
- Cuatro listas de la parte de Lua crecían sin fin (los mensajes del chat, los marcadores del mundo, los ejes del editor y
  los golpes).
- Comprobado con dos partidas de unos diez minutos, una yendo y viniendo por el mapa y otra con 34 oleadas de 1500 zombis:
  la memoria, los archivos abiertos y los hilos se quedan donde estaban.

**Auditoría**

- La [sonda](SONDA.md) llama a todos los métodos de lectura (`get…`, `is…`, `has…`, `can…`) de un objeto de cada clase que
  hay en una partida, y de lo que esos devuelven: 264 clases. Encuentra los métodos que no aceptan a su propio objeto.
- Así salieron: `getOwner` de los recipientes (barriles, fregaderos, botellas), roto desde la 16 por los bancos de trabajo; las
  listas de habitaciones, zonas y edificios del mapa, que no se podían ni contar; y las posiciones de los asientos de los
  coches leídas desde su guion. Cuando una clase tiene dos clases de objeto, el segundo registro va con `method_unless`.
- Los charcos en calidad baja leían los píxeles de una textura que ya solo estaba en la tarjeta.

### Equipos con poca memoria

- **Texturas**: van comprimidas (DXT5, como en el juego original): 5,3 MB por hoja en vez de 21,3. Se preparan en otros
  hilos cuando el trozo de mapa entra en memoria; antes el juego se paraba unos 100 ms por hoja.
- **Animaciones**: se guardan una vez para todos los cuerpos y sin repetir lo que no cambia. Con 400 de prueba, de 121 MB
  por cuerpo a 24 MB en total.
- **Gráficas antiguas**: sin Vulkan ni DirectX 12, el mundo se dibuja con OpenGL. DLSS no va ahí.
  Con un OpenGL anterior al 4.2 (el de los Intel de 2012, HD 2500 y HD 4000) wgpu reserva mal las texturas comprimidas y el
  mundo salía negro sin ningún error: las reserva `old_gl.rs`. Para probar ese caso en Linux:

```bash
export VK_ICD_FILENAMES=/nada.json VK_DRIVER_FILES=/nada.json MESA_GL_VERSION_OVERRIDE=4.0 MESA_GLSL_VERSION_OVERRIDE=400
```

  Las pruebas de `pz-gpu` pasan así, menos las siete de DLSS.
- La memoria máxima usada se apunta en el registro al salir.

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

La ciudad llena (`CITY_ZOMBIES`, zombis por trozo de mapa), paseando y a tiros:

```bash
CITY_ZOMBIES=8 cargo test --release -p pz-engine --lib city_measure -- --ignored --nocapture
```

```bash
CITY_ZOMBIES=8 cargo test --release -p pz-engine --lib city_shot -- --ignored --nocapture
```

Los caminos y la población que no se ve:

```bash
cargo test --release -p pz-engine --lib city_paths -- --ignored --nocapture
```

```bash
cargo test --release -p pz-popman --test manager a_city -- --ignored --nocapture
```

Jugando: `--show-fps` pone en el título los fotogramas vistos, los dibujados y los peores, y al cerrar el motor escribe
el resumen (`frame rate: …`). El launcher lo enseña abajo.

## Generación de fotogramas

`--frame-gen auto` (por defecto) enseña dos imágenes por cada una dibujada si la tarjeta es dedicada, y ninguna de más si es
integrada: ahí generarlas quita más de lo que da. `--frame-gen N` (1 a 4) lo fija. Es nuestra (`pz-gpu/src/frame_gen.rs`) y va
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

`--dynamic-scale on` (por defecto) lo hace solo: baja la resolución del mundo cuando la tarjeta no llega a los fotogramas
pedidos y la devuelve cuando sobra. Lo decide lo que tarda la propia tarjeta; `--world-scale` es entonces el máximo.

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
- **Animales vivos** (`animal-population`, `animal-host-behavior`): grandes y sin dibujar. Se hicieron aparte en la
  versión 15.

Al juntarlas, unas pisaban funciones de otras en Lua: las opciones del juego perdían su nombre y las estaciones dejaban
de responder. `pz-lua-api/src/expose_clash_tests.rs` lo vigila.

## La versión del juego

El motor nació con las 42.21 y 42.22 y **lee del juego instalado** todo lo que puede, también lo que el juego lleva escrito
en su código (`projectzomboid.jar`): opciones de partida, teclas, trucos, listas de nombres. La 42.23 cambió la forma de
varias de esas clases y con la versión 12 el menú se quedaba en negro. Ahora:

- **Las opciones de partida** se leen siguiendo el código del constructor, no buscando una forma fija
  (`pz-sandbox/src/defs.rs`). La que aun así no se entienda sale en el registro y se completa con lo que dice
  `Sandbox/Apocalypse.lua` (`complete.rs`): sus límites son entonces aproximados.
- **Las teclas, los trucos y las constantes nuevas** de cada lista salen de la versión instalada
  (`bind_core/keybind_ids.rs`, `bind_cheat_type.rs`, `stand_ins.rs`).
- **`GameFile` y `ModStorage`**, los ficheros para Lua que estrena la 42.23, están en `bind_game_file.rs`. La carpeta de
  `ModStorage` es nuestra (`Zomboid-rs/Lua/ModStorage/<mod>`): la del juego no está documentada.
- **La versión** que ven los mods y el menú es la instalada. Antes el motor cargaba los mods como si fuera la 42.0.
- **`iter(lista)`**, la función nueva con la que el Lua de la 42.23 recorre listas de Java (`loadKeys` la usa para leer las
  teclas, y sin ella la versión 13 no llegaba al menú), está en `bind_java_util/walk.rs`. No sale en las listas públicas
  de la API; que cuente desde 1, como `ipairs`, es suposición nuestra.
- **Un fallo no tira la pantalla entera** (`pz-kahlua/src/forgive.rs`). En los menús y mientras se carga la partida, llamar a
  algo que no existe no devuelve nada y una función de Lua que falla devuelve el control a quien la llamó. Lo que va dentro
  de un `pcall` falla como siempre, y jugando también: ahí seguir a medias podría estropear la partida.
- **El registro dice por su nombre lo que falta**: cada función a la que Lua llama y no está
  (`Cuarentena: Lua llama a X, que no existe (Fichero.lua:línea)`) y, al llegar al menú, la lista de todo lo que usa el Lua
  instalado y el motor no tiene (`Cuarentena: falta (...)`, `lua_census.rs`). Es una lista para mirar, no de errores.
- **Si aun así el menú no se puede abrir, lo dice en pantalla**, con el error y la línea de Lua.

Las pruebas usan `tests/juego-falso`: clases propias compiladas con `javac` que imitan esas formas. **Con la 42.23 de verdad
no se ha comprobado aquí**, porque no tenemos sus ficheros. Lo que la 42.23 añade al juego en sí (por ejemplo, las
escaleras de mano) todavía no está.

## Entrar al mapa, el personaje y el sonido (versión 15)

El primer registro de una partida empezada con la 42.23 traía tres fallos:

- **Se cerraba al entrar al mapa** (`RefCell already borrowed`). Lua preguntaba por el mundo desde dentro de otra pregunta
  y la segunda lo pedía para escribir. Ahora `bind_world.rs` tiene `look_at_world` para leer, que se puede anidar, y
  `with_world` queda para cambiar cosas. Además, **un fallo del motor dentro de una función de Lua ya no cierra el
  juego**: `exec.rs` lo convierte en un error de esa llamada y el registro lo cuenta (`Cuarentena: fallo del motor en X`).
- **El personaje parpadeaba** en los menús: cada cambio de ropa o de pose tiraba el modelo y se quedaba sin dibujar hasta
  tener el nuevo. `ui_models.rs` guarda el que se ve hasta que el siguiente está listo.
- **No sonaba nada**: nadie avisaba de que los guiones de sonido ya estaban leídos, así que ningún nombre llevaba a un
  sonido (`sound.rs::scripts_loaded`). De paso, los volúmenes de las opciones llegan a cada canal y el registro dice
  cuántos sonidos nombran algo que los bancos instalados no traen.

Y lo que se añadió en la misma versión:

- **Animales vivos**: población del mapa, comportamiento, dibujo, correa, corral, gallinero, comedero y guardado
  (`pz-lua-api/src/live_animals`, `pz-engine/src/world_animals`). Los animales que no se ven, cuánto comen y cuánto
  crecen son aproximaciones nuestras.
- **Golpes a las cosas** (`pz-world-states/src/swing.rs`): puertas, ventanas, barricadas, lo construido y los árboles.
  Antes un hacha los atravesaba y talar no hacía nada. Cuántas ramas deja un árbol es aproximado.
- **Experiencia de combate y avisos de Lua**: `OnWeaponHitCharacter`, `OnWeaponHitXp`, `OnWeaponHitTree`, `OnZombieDead` y
  `OnCharacterDeath`. Los zombis no viven como objetos de Lua: `zombies_at_hand.rs` les presta uno mientras dura el aviso.
- **Una red de seguridad por fotograma** (`pz-engine/src/guard.rs`): jugando en ventana, si una parte falla (un zombi, los
  coches, el sonido, el dibujo), se corta esa parte, se apunta las tres primeras veces y el juego sigue. Quien estuviera
  prestado a otra lista vuelve a su sitio (`IsoWorld::call_back_lent`). Un dibujo que la gráfica no acepta pierde su
  fotograma en vez de cerrar el programa. En las pruebas y sin ventana todo se para al primer fallo, como siempre. Los
  fallos al cargar la partida o al guardar siguen siendo graves a propósito.
- **Más de 300 funciones de Lua que faltaban**, de objetos, casillas, personaje, cadáveres, sprites y vehículos. De cada una
  se sabe la forma por las listas públicas de la API; lo que hacen por dentro lo hemos escrito nosotros.

## El mapa, la cámara, el sonido y las cosas del mundo (versión 16)

Con la 15 se entraba al mapa, pero no se podía jugar. Lo que había detrás de cada queja:

- **Se cerraba al entrar en un mundo normal**: la población del mapa pedía el mundo mientras otro lo tenía (`population.rs`).
  También se cerraba al soltar un objeto con el mundo prestado y cuando un coche pasaba de un trozo del mapa a otro.
- **El mapa era un bosque**: el tutorial cargaba los mapas normales y rellenaba lo demás con terreno generado. Ahora carga
  los suyos (`doTutorial`). Los árboles salían de otoño en julio porque la partida no empezaba en la fecha de las opciones
  (`iso_world.rs::apply_start`).
- **Todo se movía al girar la cámara**: los modelos y los árboles se dibujaban alrededor del personaje y las casillas
  desde la cámara desplazada. Ahora salen del mismo sitio (`pz-iso-render`, `ModelCamera`), y las marcas de movimiento que
  usan DLSS y las imágenes generadas también.
- **Al personaje le faltaban trozos**: su dibujo se comparaba en profundidad con el de antes (`ui_model.rs` la limpia).
- **Andaba a saltos o no llegaba**: a quien sigue un camino, jugador o zombi, nadie le decía cuánto avanza su animación
  (`do_deferred_movement`), y varios estados del jugador no existían (`states/everyday.rs`: tropezar, saltar una valla,
  abrir una ventana, sentarse…).
- **Solo sonaba distorsión**: la mezcla se cortaba a tope de volumen. Ahora hay compresor, limitador y ecualizador
  (`pz-audio/src/dsp`, hechos por nosotros a partir de los parámetros públicos) y la mezcla va en su propio hilo con un
  colchón, para que un tirón del juego no la corte. El registro dice qué música suena (`music:`) y cada tanto cuántas
  voces hay y a qué volumen (`audio:`).
- **La pantalla de carga se quedaba quieta**: quitar los comentarios de un guion costaba el cuadrado de su tamaño, y
  `tileGeometry.txt` tiene 22 080. De 43 segundos a unos 10 desde que se abre el programa hasta estar en el mundo, con la
  barra y las frases moviéndose (`pz-script-parser`, `pz-gpu/src/loading.rs`, `IsoWorld::prepare_renderer`).

Y lo que antes no hacía nada:

- **Menús del mundo** (`world_menu_logic/`), clic izquierdo sobre puertas, ventanas, luces y cajas, y los menús de los
  objetos.
- **Fabricar** (`bind_craft_recipe_manager/`) y **construir**: la ventana, el cursor con la pieza transparente
  (`ghost_tiles.rs`), las piezas de varias casillas (`master_object.rs`) y los bancos de trabajo
  (`bind_loose_ends/benches.rs`).
- **Colocar, recoger, girar y desmontar muebles**: las cocinas, lavadoras, barbacoas y lámparas de pie se creaban sin
  dibujo ni cajón, y puertas, ventanas, neveras o fregaderos no se podían quitar (`bind_world_object/making.rs`,
  `floor_world/tile_hooks.rs`). Lo que llevan dentro va con ellos (`map_entity.rs`).
- **Los pozos y los dispensadores del mapa tienen agua**, y sus bancos de trabajo funcionan: al cargar cada trozo se les da
  lo que dice su guion. Los suelos y paredes, que solo dicen cómo se construyen, se saltan para no gastar memoria.
- **Los muebles que tapan al personaje se transparentan** (`obscuring` en `world_render.rs`), y el retrato de la ventana de
  información sale vestido (`bind_ui3d.rs`).
- **Un clic o una tecla más corta que un fotograma** ya no se pierde (`pz-input`): con pocos fps los botones no hacían caso.
- **Forrajear, el mapa con notas y calles** (las notas se guardan en `cuarentena_mapa.txt`, dentro de la partida),
  cargadores de batería, lámparas, barriles y generadores.
- **Más nombres de Lua**. A lo que sigue sin estar, `stand_ins.rs` contesta algo neutro y lo apunta una vez en el registro
  (`Cuarentena: Lua ha llamado a X.y, que aun no esta hecho`): esa lista dice qué falta por hacer.

## El sonido, la guía y los menús (versión 17)

El registro de la 16 en un equipo con el juego instalado explicaba casi todo con un solo fallo:

- **Sin sonidos, sin poder andar ni pulsar los menús, y corriendo a trompicones**: el hilo que mezcla se rompía al entrar
  al mundo (`studio.rs`: buscaba un sonido que acababa de terminar) y dejaba el candado del sonido inservible. Desde ahí,
  cada paso, cada clic y cada ventana que quería sonar fallaba, y con ella lo que estuviera haciendo. Ya no se rompe, y
  si algún día lo hace, el candado se recupera (`recover`), el hilo sigue y nadie más se entera.
- **La música sigue sus órdenes**: los eventos de FMOD mandan sobre otros (empezar, parar, cambiar un parámetro), saltan de
  un punto a otro de la canción al compás, esperan en un punto y eligen de una lista. Antes se ignoraba, y la música de
  la carga quedaba en silencio. El formato está en `crates/pz-audio/FORMAT.md`. Faltan los moduladores y las
  instantáneas de mezcla.
- **Cerrar la guía paraba el juego unos 20 segundos**: es el primer momento sin pausa, y ahí se abrían unos 11 000 archivos
  pequeños de animaciones, alguno 313 veces. En Windows, con el antivirus mirando cada uno, son segundos. Ahora se leen
  una vez, entre todos los núcleos, detrás de la pantalla de carga (`pz-anim/src/xml.rs::at_hand`,
  `world_update.rs::read_characters_ahead`). Las cabeceras del mapa y la ropa se leen igual, y los `.pack` se abren una
  vez.
- **Con DLSS, los programas de la gráfica se tiraban y se hacían otra vez al entrar al mundo.** Ahora se preparan en el
  menú con la nitidez y las marcas que van a tener (`pz-gpu/src/warm.rs`), y si falta uno, ese dibujo espera y el juego
  no.
- **El registro** pone los segundos delante de cada línea, dice qué fotogramas pasan de 200 ms y en qué se fueron
  (`a frame took`), y qué evento suena, por dónde va y con qué volumen (`audio:`).

## Los sonidos de la partida, los golpes y el zoom (versión 19)

El registro de la 18 decía que la música del menú seguía en el mundo, que no sonaba nada más, que no se podía empujar ni
golpear y que la rueda no movía la cámara.

- **La música.** Los bancos del juego llevan toda la música en un solo evento y eligen con el parámetro `MusicState`.
  Nadie lo cambiaba. Ahora sigue al juego: menú, carga y partida (`pz-sound`).
- **Los zombis** no tenían voz, ni pasos, ni golpes en las puertas. `pz-engine/src/zombie_sounds.rs` reparte 20 voces
  entre los más cercanos (12 en equipos de 4 hilos o menos), con preferencia para el que persigue a alguien, y como mucho
  12 pasos, 10 golpes y 12 ruidos más a la vez. Con 18 000 zombis cuesta lo mismo que con 50.
- **Las cosas del mundo** tampoco sonaban. `pz-engine/src/object_sounds.rs` hace lo que `ObjectAmbientEmitters`: neveras,
  farolas, letreros, máquinas, relojes, goteras, árboles, tiendas de campaña, y puertas y ventanas entre dentro y fuera. Se mira un trozo del mapa por
  fotograma y suenan como mucho 10 a la vez (6 con 4 hilos o menos).
- **Golpear y empujar.** Faltaban el arma de las manos vacías (`Base.BareHands`), el silbido del arma, el golpe en la
  cabeza o el cuerpo, el de las armaduras, y el tiempo que un zombi tarda en reponerse.
- **Pisar y rematar en el suelo.** El golpe empieza después de moverse, y en ese momento el motor no le enseñaba los
  zombis al jugador: con uno caído a los pies la animación era la del pisotón, pero el golpe se quedaba en un empujón al
  aire. Lo mismo con el bate. Lo vigila `a_player_stomps_on_who_is_on_the_floor` (`pz-engine/src/horde_tests.rs`).
- **Las puertas.** Un zombi que va hacia un ruido se paraba delante de una puerta cerrada, porque al chocar con ella no
  sabía adónde iba. Ahora la golpea, igual que el que persigue a alguien. Lo vigila
  `a_zombie_after_a_noise_hits_the_door_in_its_way`.
- **Los zombis que guarda Lua.** Un guion que se quedaba con un zombi de un fotograma para otro (el tutorial y muchos
  mods) lo encontraba muerto al siguiente. Ahora, al usarlo, vuelve a ser él (`pz-lua-api/src/zombies_at_hand.rs`).
- **Correr.** Las medias vueltas daban vuelta y media: al esqueleto de las personas le faltaban los huesos que giran el
  tronco y los que cambian de padre. Un paso dicho a la vez por dos animaciones mezcladas sonaba dos veces.
- **El zoom** iba a su destino de golpe o no iba. Ahora la rueda pide un nivel y la cámara llega en una quinta de segundo.
- **Mezclar cuesta la mitad.** Lo que nadie oye, por lejos o a volumen cero, no se mezcla, y los filtros llevan los dos
  oídos y varias bandas a la vez: 40 sonidos con sus cuatro capas, de 4,5 a 2,3 ms por bloque de 21 ms.
- **OpenGL 4.0** (Intel HD 2500 y 4000 en Windows). El mundo salía casi negro, porque allí las texturas
  comprimidas se quedaban vacías (`pz-gpu/src/old_gl.rs`). Y preguntar a la gráfica cuánto tardó paraba al procesador hasta que terminaba, en cada fotograma; ahora
  se le pregunta cuatro fotogramas después (`pz-gpu/src/dynamic.rs`).

### Probarlo sin el juego

El servidor dedicado oficial de Project Zomboid se baja gratis y trae los mapas, los guiones y el Lua, pero no el arte ni
el sonido. Con él en `local/` (que git no mira), `tools/arte_de_prueba.py` inventa el arte que falta: cuadros de color con
el tamaño correcto. No es bonito, pero se juega entero.

- `pz-client --headless-frames N --png x.png --new-game a1 --game-mode Apocalypse` juega sin ventana. `PZ_HEADLESS_MS` es
  lo que dura cada fotograma, `PZ_HEADLESS_LUA` un guion que hace de jugador, `PZ_HEADLESS_INPUT` teclas y ratón, y
  `PZ_HEADLESS_TRACE` apunta la posición. `PZ_HEADLESS_UPSCALE` y `PZ_HEADLESS_IMAGES` dibujan como con DLSS y con imágenes
  generadas.
- `PZ_HEADLESS_TIMES=60` cuenta desde el fotograma 60 lo que tarda cada parte y lo escribe al final (`frame parts:`). La
  ventana de verdad lo apunta siempre al cerrar: en `registros\ultimo.log` se ve qué le cuesta a cada equipo.
- Con `Xvfb` y `xdotool` se prueba la ventana de verdad, desde el menú hasta el mundo.
- El sonido real no se puede oír así: faltan los bancos. Sus reglas se prueban con bancos inventados (`pz-audio`).
  `PZ_SOUND_TRACE=archivo.txt` escribe qué sonaría: qué evento empieza, a qué distancia, con qué parámetros y cuándo para
  (`pz-sound/src/trace_backend.rs`).
- En `PZ_HEADLESS_INPUT`, cada línea es un fotograma y una acción: `40 mouse 640 100`, `60 button 1 down`, `90 57 down`
  (una tecla por su número), `208 wheel -1` o `300 png x.png`.

## El launcher

Vive en `launcher/`, con su propio `Cargo.toml`, y usa GPUI. No comparte código con el motor: lo arranca como otro
programa con sus opciones (`pz-client --help`).

- `steam.rs` busca el juego; `partidas.rs`, las partidas; `ajustes.rs` guarda lo elegido y monta los argumentos.
- `motor.rs` busca el motor: al lado del launcher, como viene en el `.zip`, o en `%LOCALAPPDATA%\Cuarentena\motor`. Solo
  arranca el que tenga la huella (SHA-256) del que se compiló con él. Lo que dice queda en `registros\ultimo.log`.
- `novedades.rs` mira `version.json` en la Release `cuarentena`, baja el `.zip` nuevo, lo comprueba con su SHA-256 y cambia
  el launcher y el motor. Si al launcher le falta su motor, ofrece bajarlo igual. Solo funciona con el repositorio público:
  GitHub no deja bajar de una Release privada sin cuenta.
- El fondo y el icono se dibujan con `launcher/herramientas/*.py`; no son del juego.

Para probarlo sin tocar nada tuyo: `CUARENTENA_CASA` y `CUARENTENA_DATOS` cambian sus carpetas, `CUARENTENA_MOTOR_RUTA`
usa otro motor y `CUARENTENA_PAGINA` abre en otra página.

### Windows marcó la 19 como virus (versión 20)

El Defender de un jugador cortó la descarga de `Cuarentena.exe` de la 19: «Caballo de Troya», sin decir el nombre. Lo que
se comprobó:

- La 17, la 18 y la 19, con su motor y la DLL de NVIDIA, analizadas con un Defender con las firmas del mismo día
  (1.467.203.0) y con ClamAV: nada. La 19, además, pasada por Defender como la baja un navegador: tampoco.
- La DLL de dentro es, byte a byte, la del SDK oficial. Entre la 18 y la 19 no cambió nada del launcher ni entró ninguna
  biblioteca nueva.

No se sabe qué le molestó. Sí se quitó lo que más se parece a un virus: hasta la 19 el `.exe` llevaba dentro otro
programa y una DLL comprimidos, los sacaba al disco y los abría. Desde la 20 son un `.zip` con cada archivo a la vista, y
el motor lleva su nombre y su versión. La compilación pasa Defender por todo antes de publicar
(`launcher/herramientas/defender.ps1`), y antes comprueba que detecta el archivo de prueba EICAR; si marca algo, no se
publica. El flujo «Antivirus» hace lo mismo con una compilación ya hecha. Eso no garantiza que no vuelva a pasar: lo único que lo
evita del todo es firmar el programa, que se paga.

Los launchers hasta la 19 solo saben cambiarse por otro `.exe`: por eso la Release sigue llevando `Cuarentena.exe`, el
launcher solo, que al abrirse ofrece bajar el motor.

## Lo siguiente

1. **Jugarlo en Windows con el juego instalado** y mandar `registros\ultimo.log` entero: el arte y el sonido de verdad solo
   están ahí.
2. Arreglar lo que salga, empezando por lo que impida jugar.
3. Arrastrar cadáveres, trampas y bombas, los secaderos (se construyen, pero no secan), los maniquíes vestidos, las
   revistas a mano que ayudan con una receta de un nivel más y las funciones que apunte `stand_ins.rs`.
4. El multijugador, las escaleras de mano de la 42.23, las historias al azar, los refugios, el editor de escenas y las
   herramientas de depuración.

El equipo de referencia es uno de 4 núcleos y 4 hilos, 16 GB de DDR3 y gráficos integrados: ahí tiene que ir fluido.
