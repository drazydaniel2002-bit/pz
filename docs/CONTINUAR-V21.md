# Continuar la versión 21 de Cuarentena

Para la IA que siga este trabajo. Punto de guardado del 27 de diciembre de 2026. Léelo entero antes de tocar nada; después,
`CLAUDE.md` y `docs/CUARENTENA.md`. Las herramientas de prueba están en [HERRAMIENTAS-V21.md](HERRAMIENTAS-V21.md).

## 0. En un minuto

- **Qué es:** `drazydaniel2002-bit/pz`, el motor de Project Zomboid (Build 42) reescrito en Rust a partir de
  `H4ZM47/pz-rs` (MIT), con launcher propio, «Cuarentena». El dueño habla español: respóndele en español.
- **Qué hay publicado:** la **19**. La compilación 20 falló (`unzip` no existe en el Windows de GitHub) y no se publicó.
- **Qué se está haciendo:** la **21**, con todo lo que falló en la 19 y un repaso completo del juego. **Sin publicar.**
- **Dónde está:** todo subido a la rama `rendimiento`. `main` sigue en `65b19c54`, lo mismo que la 20.
- **Lo siguiente:** apartado 5, en orden. Al final, una sola publicación (apartado 6).

## 1. Qué ha pedido el dueño

El encargo vigente: «ahí tienes todo el juego, sorpréndeme, que no te falte nada, revísalo de la A a la Z». Dio su copia
completa del juego (42.23) para arreglar y probar sin ir a ciegas.

Lo que falló al jugar la 19, que la 21 tiene que arreglar:

1. Una distorsión horrible en el sonido (aunque «avanzaste con el sonido»).
2. El personaje y los zombis no van a la velocidad normal del juego.
3. Desaparece el HUD y, desde ahí, no se puede hacer clic en nada.
4. Las casas no se cargan bien.
5. Quiere ver a todos los zombis y los 360 grados, también lo que tiene detrás; fuera el efecto de ceguera.
6. Al hacer clic derecho en un objeto del inventario se mueve la cámara.
7. Que el motor salga sin que le falte nada: «lo mejor de lo mejor».

Lo que ha dicho siempre:

- Tiene que ir fluido en el PC de su amigo: Intel i5-3470 (4 núcleos, 4 hilos), Intel HD 2500, 14 GB de DDR3 útiles. Con
  hordas enormes (habla de 20 000 zombis) y en ciudades como Louisville. Él tiene una RTX 4070 de portátil.
- **Una sola compilación con todo.** Nada de ir publicando a trozos.
- «Procura no romper nada».
- Nada de pasarse horas en pruebas: prueba lo justo, en paralelo, y cuéntale en una línea por dónde vas.
- DLSS lo prueba él.
- Este proyecto va en `pz`, no en su otro repositorio (`ss`).

## 2. Reglas

- **Nunca** subas material del juego: Lua, texturas, sonidos, mapas, código decompilado ni datos sacados de ahí. El
  repositorio es **público**. Lo local va en `local/`, que git ignora. Los `.lua` y `.png` también están ignorados a propósito.
- La copia del juego del dueño es **solo para probar aquí**: ni al repositorio ni al launcher. El enlace a su Drive no se
  escribe en ningún archivo; pídeselo a él.
- Hasta ahora no se ha decompilado nada: se mira cómo se comporta el original desde fuera, y los nombres y las firmas salen
  de los stubs públicos ([Umbrella](https://github.com/PZ-Umbrella/Umbrella) y
  [JavaDocs](https://github.com/demiurgequantified/ProjectZomboidJavaDocs)). Sigue igual.
- Del sonido, lo mismo: nuestros efectos se escribieron midiendo. Los guiones con los que se midió FMOD y lo que sacaron
  no se suben (`crates/pz-audio/FORMAT.md`).
- No copies código de Majestic/Horizon (`launch`, LGPL) ni de ffmpeg.
- Se pidió acceso al repositorio `Rbg4445/knoxide` y se denegó: no lo leas por ningún otro camino.
- **Sin subagentes**: es regla del dueño en su otro repositorio y se ha seguido aquí.
- Si manda capturas, mídelas (recorta, amplía, colores) antes de decir que algo está arreglado.
- No digas que algo funciona en el juego si solo pasa las pruebas.
- Una mejora de rendimiento se mide antes y después, sin nada más en marcha, y con el mismo resultado en pantalla.
- Windows Defender marcó la 19. No digas que es un falso positivo seguro, ni que desactive el antivirus, ni que la permita.
  No subas el `.exe` a VirusTotal ni lo mandes a Microsoft sin que él lo decida.
- Un pull request, solo si lo pide. Los commits, en español.

## 3. Qué está hecho en la 21

«En el juego» quiere decir probado con el juego de verdad en Linux, sin ventana o con pantalla virtual; **nadie lo ha
probado aún en Windows**.

| Qué | Dónde | Comprobado |
|---|---|---|
| Sonido: automatización, moduladores, transiciones, reverberación, eco, compresor, limitador, 5.1 a estéreo | `crates/pz-audio` | Contra el original y con sus pruebas (66 pasan) |
| Ver los 360 grados; ajuste «Ver todo alrededor» en el launcher (`--view all\|cone`) | `pz-lighting`, `pz-world-render/src/lighting.rs`, `game_window.rs`, `launcher/` | En el juego, con capturas. Falta mirar pisos altos |
| Velocidad real: escalas de `AnimSets/Defaults.xml` | `pz-anim/src/player.rs`, `pz-engine/src/ui_models.rs` | En el juego, el jugador: 2,18 / 4,2 / 5,2 casillas/s. **Zombis sin medir** |
| El HUD no muere: una llamada fallida de Lua ya no deja su marco puesto | `pz-kahlua/src/exec.rs`, `vm.rs` | Compila. Falta su prueba |
| Clic derecho sobre una ventana no mueve la cámara | `pz-engine/src/ingame.rs` | Compila. **Falta verlo** |
| Casas y vallas enteras | `world_render.rs`, `ingame.rs`, `bind_input.rs`, `pz-iso-render/src/cutaways.rs` | En el juego, con capturas. Falta asomarse a una ventana |
| Fabricar y construir: de 6 s y 1,7 s a 22 ms con la mochila llena | `component_gc.rs`, `bind_craft_recipe_manager*` | En el juego, medido |
| Guardar y cargar mapas y armas con accesorios (antes se perdía la partida guardada) | `crates/pz-inventory` | Sus pruebas. **Falta en el juego** |
| Mapa del mundo: se comía 13 GB y cerraba el juego | `pz-worldmap/src/{visited,draw}.rs` | En el juego: abre en 82 ms y se ve |
| Soltar cosas al suelo: fallaba con casi todo (3 380 fallos de tipo en un barrido de 5 000 objetos) | `pz-world/src/square_mutation/lifecycle.rs`, `pz-engine/src/floor_world.rs`, `everyday_squares.rs` | Compila y pasan las de `pz-world`. **Falta repetir el barrido `suelo`** |
| Tope de repeticiones en el registro del launcher | `launcher/src/motor.rs` | Sus pruebas (14 pasan) |
| Paquete en `.zip` con cada archivo a la vista | `cuarentena.yml`, `launcher/` | **Falta que pase la compilación de GitHub** |

### Pruebas en este punto

| Parte | Resultado |
|---|---|
| `pz-inventory`, `pz-world`, `pz-worldmap` | 743 pasan, 0 fallan |
| `pz-lua-api` | 913 pasan, **1 falla** |
| `pz-engine` | 208 pasan, **3 fallan** |

Las cuatro que fallan:

- `horde_tests::a_horde_gets_as_far_taking_turns`: **esta no es solo una prueba vieja.** Al verse los 360 grados, todos los
  zombis en pantalla cuentan como vistos y se actualizan más a menudo: 84 645 actualizaciones de 144 000, cuando se espera
  menos de la mitad. Es un coste real, que toca el rendimiento de las hordas. El cambio está en `zombie_turns.rs`
  (`turn.seen || full`). Mide con `caza.sh` y busca cómo abaratarlo antes de cambiar la prueba.
- `world_extras::tests::frame_extras_emits_fog_and_vision_polygon…`: espera el cono de visión, que con la vista completa ya
  no se dibuja. Tiene que pedir el cono con `set_full_view(false)`.
- `bind_world::power::tests::electricity_reports…`: la función contesta ahora que no hay luz si la casilla no está cargada,
  y la prueba espera un error. Es adrede (llenaba el registro); toca cambiar la prueba.
- `floor_world::tests::an_item_on_the_floor_is_called_what_it_is_in_the_bag`: la escribí yo y falla en la línea del objeto
  roto. Lo más probable es que, sin traductor, salga solo la clave del texto y no el nombre: compruébalo y corrige la prueba.

No se ha pasado `cargo test --workspace` entero desde los últimos cambios.

## 4. Montar el sitio de trabajo

1. Clona el repositorio y ponte en `rendimiento`. Haz ahí el trabajo; `main` solo al publicar.
2. Pide al dueño el `.zip` del juego y descomprímelo en `local/juego` (dentro tiene que quedar `local/juego/media`). Sin él
   no puedes probar nada de verdad. No hacen falta `jre64/`, `launcher/`, `Workshop/` ni `mods/`.
3. Saca las herramientas siguiendo `docs/HERRAMIENTAS-V21.md`. Abajo, `T` es su carpeta.
4. Para el censo de funciones, clona Umbrella en `$T/ref/umbrella`.

Compilar el motor (unos 3 minutos) y copiarlo. Espera a ver `exit 0` en el registro antes de copiar. El nombre tiene que
llevar `pz21` para que funcione el perfilador:

```bash
bash "$T/inc.sh" motor.log build --release -p pz-client --offline; tail -1 "$T/motor.log"; cp target/release/pz-client "$T/pz21g"
```

Un barrido, con su registro en `$T/run_bar_suelo.log` y su captura en `$T/bar_suelo.png`:

```bash
BIN="$T/pz21g" TO=200 bash "$T/bar/uno.sh" suelo suelo 260; grep -a "BARRIDO\|aun no esta hecho\|^exit" "$T/run_bar_suelo.log"
```

Lo que ya costó caro:

- **El disco se llena.** `target/` pasa de 20 GB. «No space left», o un `cc failed` sin explicación, es eso: borra
  `target/debug/incremental`.
- **Memoria:** con 16 GB, no más de dos partidas a la vez. Para medir, una y sin compilar.
- Un solo `cargo` por carpeta `target`. No cambies archivos mientras compila.
- `cargo fmt` de todo el repositorio, no: cambia medio árbol. Edición 2021, sin `let` encadenados.
- La guía de supervivencia deja el juego en pausa y `OnTick` no llega nunca: los guiones empiezan por
  `getCore():setOptionShowSurvivalGuide(false)`, y si se abre el mapa se usa `OnTickEvenPaused`.
- `PZ_HEADLESS_MS` solo admite enteros.
- En Linux las mayúsculas cuentan: `require("pzapi/ui/ui") failed` no pasa en Windows.
- **Las funciones que faltan no dan error.** `stand_ins.rs` responde algo neutro (`false`, 0, nada) y apunta en el registro
  «Lua ha llamado a X, que aun no esta hecho». Mira siempre esa línea. Por eso `censo2` dice que casi no falta nada: ve a
  los suplentes como si fueran de verdad. Para que sirva hay que distinguirlos.

## 5. Lo que falta, en orden

Cada paso termina cuando se cumple lo que pone en **Listo**.

0. **Las cuatro pruebas que fallan** (apartado 3). La de la horda, con cabeza: es rendimiento de verdad.
1. **Repetir los barridos con lo de ahora:** `suelo`, `objetos` (con `PARTE=0` y `PARTE=1` delante), `ventanas` y `mundo`.
   `mundo` no se ha pasado nunca: ponle en `SITIOS` una casa, una gasolinera, una granja, un taller, un parque y el centro
   de Louisville. Arregla cada `BARRIDO FALLO` y cada «aun no esta hecho» que salga.
   **Listo:** los cuatro acaban con `BARRIDO FIN` y sin fallos, o con cada uno explicado. En `suelo` son normales los
   204 `NullPointerException` de objetos ocultos (`ZedDmg_*`).
2. **Cadáveres.** `IsoDeadBody` casi no tiene funciones: falta `getItem`, con la que empieza «coger el cadáver»
   (`ISGrabCorpseAction`), además de `getWeight`, `isFemale`, `isAnimal`, `getHumanVisual`… y `pickUpCorpse(cuerpo, "BwdDrag")`,
   `pickUpCorpseItem`, `canThrowCorpseOver`, `throwGrappledOverFence`, `throwGrappledIntoInventory`,
   `throwGrappledTargetOutWindow` y `tryAddCorpseToWorld`. Arrastrar no existe en el motor; el agarre está en
   `crates/pz-characters/src/character/grapple.rs`. **Listo:** se arrastra un cuerpo, se suelta y se mete en un maletero.
3. **Imágenes del mapa del mundo.** `crates/pz-lua-api/src/worldmap/present.rs`, `lower`, se salta `RunTexture::Tile`. Hay
   que dibujarlas con la textura ya lista de `pz_worldmap::pyramid`. **Listo:** el bosque se ve en el mapa como en el original.
4. **Funciones que faltan** (anexo B).
5. **Código que nadie llama** (anexo C), empezando por `take_spawned_vehicles`: los coches que crea Lua no entran al mundo.
6. **`__classmetatables`.** Muchos mods la usan y aquí no existe. `Thread::class_metatables` ya es esa tabla y `X.class` ya
   es su clave: basta con ponerla entre los globales.
7. **Carga del mundo:** un fotograma de unos 6 s y otro de 1,1 s con la ventana congelada (en otra medida, 33 s y 2,6 s).
   **Listo:** la pantalla de carga se sigue moviendo.
8. **Velocidad de los zombis**, también la de los lejanos en modo ligero (`zombie_turns.rs`, `world_models.rs`,
   `stride.pace`). Sus animaciones, en casillas/s antes de la escala de 1,6: Walk 0,83, Walk2 0,63, Walk3 0,99, Walk4 1,49,
   Walk5 0,37, Sprint 2,84.
9. **Rendimiento con la vista completa y los zombis más rápidos:** `caza.sh`. Ya se sabe que ahora se actualizan
   más (paso 0). En la máquina de pruebas (4 núcleos, sin gráfica) la 19 daba unos 12,8 ms con
   5 000 persiguiendo y 20,8 ms con 18 180. **Listo:** igual o mejor.
10. **Mirar en el juego:** clic derecho en el inventario, asomarse a una ventana, los pisos altos, y guardar y volver a
    cargar una partida con un mapa y un arma con mira.
11. **Lo que puede perder una partida guardada:** repasa los `unsupported(...)` de `crates/pz-inventory/src/shared_save.rs`.
    Un solo fallo pierde el guardado entero.
12. **Limpieza de `process_items`:** soltar los objetos cuyo trozo de mapa ya no está cargado, y abaratar `drain_remove` y `add`.
13. **Pruebas por escribir:** que cien llamadas fallidas no dejan marcos puestos; `remove_chunk_items`; `DistToProper` con una
    casilla; la ayuda de un objeto exclusivo; `load_defaults`/`set_scales`; que el corte de vallas solo es cerca;
    `step_of` (parámetros por pasos); y que `getCoveredParts` da los objetos del enum.
14. **Documentar:** pasar el anexo A a `crates/pz-audio/FORMAT.md` y añadir la 21 a `docs/CUARENTENA.md`.
15. **Todas las pruebas:** `cargo test --workspace` (o `correr.py`), `cargo test` en `launcher/` y `win.sh`.
16. **Publicar** (apartado 6).

Para después de la 21: secaderos y preparación de cuero, los maniquíes, las transmisiones de FMOD, `teleportTo` de una punta
a otra, los zooms 2,5 y 0,25, `GAME_VERSION` (dice 42.21), historias al azar, animales y multijugador.

## 6. Publicar

1. Con todo lo anterior pasado, sube `rendimiento`. Puedes lanzar antes «Platform source checks» en esa rama (12 minutos).
2. Lleva `rendimiento` a `main` y sube **una sola vez**. Eso lanza «Cuarentena (Windows)» (unos 25 minutos), que compila, pasa
   Defender y publica la Release `cuarentena`. Otra subida a `main` mientras tanto la cancela.
3. El número de versión es el de la ejecución: la próxima es la **21**.
4. Comprueba que la Release tiene `Cuarentena.zip`, `Cuarentena.exe`, `version.json` y `LICENCIAS.txt` con la fecha nueva.
5. Dale este enlace (hoy no existe todavía, porque la 19 era solo el `.exe`):
   `https://github.com/drazydaniel2002-bit/pz/releases/download/cuarentena/Cuarentena.zip`
6. Dile en pocas líneas qué cambia, qué no has podido probar en Windows y que mande `registros\ultimo.log` si algo falla.
7. Dile que ya puede quitar el enlace de Drive, si no te hace falta más.

## Anexo A. Cómo mezcla el sonido el original

Medido desde fuera; falta pasarlo a `FORMAT.md`.

1. Curvas: p(t) = (e^(k·t) − 1)/(e^k − 1), k = 6,9522·forma. Forma 3, escalón. Forma 1, 2t² y luego 1 − 2(1 − t)².
2. Combinar: 1 máximo (en la escala de la interfaz), 2 suma tras convertir, 3 media y luego convertir, 4 producto. La
   automatización sustituye al valor base; los moduladores suman.
3. Propiedades: 0 volumen, 1 tono (±1 son ±24 semitonos), 2 valor de parámetro, 3 intensidad de snapshot, 4 fundido,
   5 a 7 dispersión, 8 probabilidad, 11 inicio en %, 22 frecuencia de aparición, 29 duración del silencio, 1000+i parámetro
   de efecto.
4. En las curvas sobre la línea de tiempo, la x es un fotograma u32 guardado en los bits del decimal.
5. MODB: 0 AHDSR, 1 azar, 3 LFO, 4 Seek (fracción del rango por segundo; 0, al momento; los parámetros discretos van a
   pasos enteros y el destino se redondea hacia abajo).
6. Un bus aplica la lista de efectos 1, el volumen y la lista 2.
7. El mezclador también se automatiza con parámetros globales; hay envíos, y las cadenas laterales van en SCEF.
8. El compresor detecta la suma de potencias de los canales; el limitador, el canal más alto. Máster: +5 dB, compresor
   −20/3,1/500/3000/+5, limitador 10 ms/−0,5/+10 enlazado.
9. Panorama 5.1: C 0°, FR 30°, SR 110°, SL 250°, FL 330°. Cada par toca la parte del arco que cubre, desde su centro, con
   VBAP 2D × (parte/ancho del par); se suma y se normaliza. Extensión: max(mínima, 360°·r²/(d² + r²)). En estéreo, cada canal
   es medio círculo encogido al arco. En 5.1: FL 290–345, FR 15–70, C 345–15, SL 180–290, SR 70–180, y LFE no se toca. A
   estéreo: L = FL + (C + SL)/√2.
10. Polifonía: `stealing` de 0 a 4, `cooldown` en segundos y silencios en milisegundos.
11. Los VCA traen volumen en el banco: `Mix_*` +3 dB; `Mix_Zombie_Thump` −6 dB.
12. TRTL: u32 longitud; u32 0x00010001; u16 marca 1; u32 salida; u32 entrada; dos listas de (pista, curva), origen y destino.
    El origen sigue durante la salida; el destino empieza en longitud − entrada; la posición se queda quieta mientras tanto y
    no hay otra transición hasta el final.

El transmisor (efecto 34) no está hecho.

## Anexo B. Funciones que faltan

Van en un módulo pequeño como `bind_loose_ends.rs`, registrado en `lib.rs`, con `expose_class` y `method`/`static_fn`.

- **Mover y construir:** `ItemContainer.chainContainsContainingItem(contenedor, id)`, estática: del contenedor al objeto que lo
  lleva, y de ahí al suyo (la usa `ISTransferAction`). `IsoUtils.DistanceTo2D`. `IsoGridSquare.isWithinReachOfCharacter`.
  `IsoCell.isBasementWallAdjacentToTheVoid_North/West`. `getWorldObjectIndex`. `getCell():getFreeTile(habitación)`.
- **Ropa:** `Clothing.getScratchDefenseFromItem/getBiteDefenseFromItem(personaje, tela)`, con `new_patch(nivel, tela, false)`
  de `bind_items/deeds.rs`. `ClothingPatchFabricType.fromIndex`.
- **Líquidos:** `FluidType.FromNameLower/getAllFluidName`. `FluidContainer.GetTransferReason(de, a)`: textos `Fluid_Reason_` y
  `Source_Null`, `Target_Null`, `Source_Empty`, `Target_Full`, `Equal`, `Target_Locked`, `Mixing_Locked`, `Target_Filter`,
  `Allowed`, `Transfer` (junto a `CanTransfer`, en `bind_fluid_container/moves.rs`).
- **Recetas:** `CraftRecipe.isFavourite`, `canResearch(jugador, sí/no)`.
- **Coches:** `BaseVehicle.getFakeSpeedModifier()`, estática, 1,0 en un jugador (la usa el salpicadero). `getSpriteDef()` da
  `nil` y tiene que dar algo con `isFinished()` (las puertas).
- **Personajes:** `stats:getSickness()`, `IsoPlayer.getAttackType`, `CharacterSoundEmitter.stopSound`, `ItemVisual.setDirt/setBlood`,
  `IsoZombie.getTarget/CanSee/getThumpTarget`, `PathFindBehavior2.isGoalSound`.
- **Mapa y radio:** `createCopy`, `DrawSymbol`, `DrawTextSdfRotated`; `RecordedMedia.toAscii`.
- **Animales:** `DesignationZone.isStillStreamed`, `setFeedAmount`, `createFluidContainer`.
- **Otras:** `IsoWorld.getWorldVersion()`, estática, 249. `GameEntity.getDefaultEntityDisplayName`. En `ISItemSlotPanel`,
  `getUniqueItems` y `getStoredItemsOfType`.
- **CraftLogic** (`getCraftLogic`, `getStartMode`, `tryInitialItem`…): solo cuenta para los secaderos y la preparación de cuero.

## Anexo C. Código sin conectar

Con `muertas.py` salen unas 900 funciones que nadie llama; estas parecen cosas del juego que no llegan a pasar. Compruébalas
antes de conectarlas.

`bind_spawn_debugger::take_spawned_vehicles`, `bind_world::drain_water_splashes`, `world_surfaces.rs` `start_fish_splash`,
`sound_manager.rs` `set_music_wake_state`, `vehicle.rs` `resume_running_after_load`, `world_fire.rs` `sync_object`,
`world_radio.rs` `unregister_world_object`, `cache.rs` `apply_surface_checks`, `world_markers.rs` `fbo_markers`, `markers.rs`
`render_frame_text`, `player/control.rs` `on_game_loading_state_enter` y `on_in_game_state_enter`, `aiming.rs`
`update_aiming_reticle`, `erosion_main.rs` (líneas 605 y 613), `device_sim` `generator_power_consumption`, `add_battery` y
`add_media_item`, `player.rs` `update_attached`, `items.rs` `hotbar_equipped_weight`, `ranged.rs` `release_ballistics_targets`,
`getSquareToExtinguish`, e `ingame.rs` `save_on_window_close`: comprueba que al cerrar la ventana se guarda.
