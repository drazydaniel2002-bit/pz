# Project status and remaining work

A contributor-oriented summary of where pz-rs stands and what is left. It is
derived from [ENGINE-WIRING.md](ENGINE-WIRING.md), [WORKSTREAMS.md](WORKSTREAMS.md)
and [../PROGRESS.md](../PROGRESS.md) as of 2026-11-10 (commit `94e0a27`). Those
files remain the detailed record; this one is the map. Boot entries were
rechecked against source and GPU fault handling added on 2026-11-13. Where they disagree with
this file, `ENGINE-WIRING.md` is the more current source.

## What the project replaces

pz-rs replaces the **executable code** of Project Zomboid Build 42, not its
content. The parity target is Build 42.22, the current Steam build (changed
from 42.21 on 2026-11-23). Where this file names Build 42.21, the result was
checked against that build and has not been re-checked against 42.22.
Build 42.23 is what players now have: how the port reads it is in
[CUARENTENA.md](CUARENTENA.md) (Spanish), and it has not been checked against
that install here.

| Replaced by Rust | Not replaced (read from your install at runtime) |
| --- | --- |
| The Java engine in `projectzomboid.jar` (`zombie.*`) | `media/`: Lua scripts, item/recipe scripts, textures, maps, sounds, translations |
| The embedded Lua runtime (`se.krka.kahlua`, `org.luaj.kahluafork`) | FMOD Studio bank files (decoded in Rust by `pz-audio`) |
| The native libraries the jar calls: `PZPopMan`, `PZClipper`, `PZPathFind`, Bullet physics | Built-in constants still read out of the installed `projectzomboid.jar` by `pz-classfile` (parsed as data; no JVM is run) |

So yes, the goal is to replace everything `projectzomboid.jar` *does*, plus
its native helpers, while the game's own Lua and assets run unmodified on top.
The stated target is 1:1 behaviour on macOS, Windows and Linux with no JVM,
Java bridge or C Lua at runtime ([README](../README.md)). You still need a
legally installed copy of the game, and the jar must remain on disk because
`pz-classfile` reads constants from it.

## Where it stands in one paragraph

Most subsystems exist as **ported libraries with their own tests**; the
remaining work is dominated by **wiring those libraries into the running game
loop** and by **filling in the Lua-facing API** that the game's shipped Lua
calls. The workspace has 50 crates. The client boots, runs the real main-menu Lua, and can create
or load a single-player world (`pz-client --new-game NAME` /
`--load-game MODE/NAME`, optionally `--headless-frames N`). It is not yet
playable: sessions still encounter unbound API methods, and many world systems
are not yet connected to the frame loop. An earlier inventory-drawing stop was
`isFavouriteRecipeInput` at `ISInventoryPane.renderdetails:2338`.

On November 22, 2026, the macOS installed-session regression passed with Steam
Build 42.22 assets. It created a fresh world, exercised keyboard movement,
animation and a timed action, saved on window close, and reloaded the world
in a fresh engine. It checked player position, nested inventory and mod data,
global systems, every expected chunk, and the pose, skin, worn membership and
item visuals of three mannequins. The first tests reached the main menu while
logging a failed chunk rewrite. The regression now puts the first-close files
aside and checks that quitting to menu recreates every resident chunk.
This run used the port's version 249 save format, which is Build 42.21's.
Build 42.22, the parity target, writes version 251, so writing and reading
version 251 is open work. Native-save interchange and installed Windows/Linux
sessions still need separate tests.

The installed engine regression also covers the transition from household
mains water to a local reserve, a rooftop fixture switching between two
collectors, and persistence of the collector's construction and material
tables. It checks a placed pump's fuel after shutdown and restart. The
installed hen-hutch definition creates six linked tiles in four squares.
The test opens the front door and egg hatch, then checks the door sprites,
the linked master, the two dirt values and the definition limits after restart.
The installed hutch run passed all 100 engine checks at `556c2f9c`.
Animal behavior inside the hutch and native save interchange remain open.

Both the development and release builds on Apple Silicon exercised the ordinary
windowed `--new-game` and `--load-game` paths in separate processes.
Each ran twelve gameplay ticks, saved,
returned to the menu, and exited. The second process recovered the first
process's player mod-data marker and position. On both loads a Lua mod
received the live tile-definition manager and retrieved the same tile by name
and by numeric ID.

The x64 Windows and Linux client binaries linked locally. The Intel macOS
binary ran under Rosetta, rendered the installed menu, and passed the same
two-process, windowed save and reload check. The macOS menu
opens the installed audio banks. Menu and guide videos are Bink 1 files:
`pz-video` decodes them in Rust (`bink1`), in a thread of its own. Five public
sample files (1,197 frames of revision `i`) decode to the same planes as
ffmpeg, value for value; the game's own files have not been played here. The
sound tracks inside a video and Bink 2 are open.

The loader supports both tile-definition directory layouts. Core uses the
installed getter signature to select Build 42.21's string game modes or
42.22's registry objects. The option schema, Lua bindings and save-mode
checks follow that selection. The component serializer writes to inventory
compression's bounded buffer, and live mannequin saves serialize actual item
references and map the worn items to their saved indices.

The November 22 combined integration branch has these entries in `ENGINE-WIRING.md`.

| Section | Done | Open |
| --- | ---: | ---: |
| Boot (`GameWindow.init`) | 16 | 9 |
| Per frame (`GameWindow.logic` / `render`) | 16 | 1 |
| World (`GameLoadingState` / `IngameState`) | 43 | 91 |
| World render pass | 5 | 26 |
| World map | 4 | 3 |
| Cleanups | 1 | 1 |
| **Total** | **85** | **131** |

A checked box means the connection is implemented, not that runtime parity
with the original has been verified.

## Status by workstream

Numbering follows [WORKSTREAMS.md](WORKSTREAMS.md).

| # | Workstream | Crates | Status |
| --- | --- | --- | --- |
| 1 | Kahlua compiler, VM, stdlib | `pz-kahlua` | **Largely done.** All 1,395 shipped Lua files compile to bytecode byte-identical to the original compiler; VM, coroutines and the standard libraries are ported. Ongoing work is GC/ownership behaviour at host boundaries. |
| 2 | Lua API bindings | `pz-lua-api` | **In progress; the largest open area.** The biggest crate (~120k lines) and still the usual place a session stops. The port registers all 58 public Build 42.21 item-creation callback names. Installed-session tests cover stock and dressed moveable mannequin payloads. |
| 3 | File system and mods | `pz-fs` | Boot loads the selected mods when Core enables mods. Lua map groups use the active game filesystem. |
| 4 | Textures, packs, draw list | `pz-render`, `pz-gpu` | **Done for UI and chunk rendering.** GPU readback tests are part of the four-platform CI run (they may skip where a runner has no suitable graphics adapter). |
| 5 | Fonts and translations | `pz-text` | **Done.** |
| 6 | UI layer | `pz-ui` | **Working** (main menu and HUD run); HUD inputs partly wired. |
| 7 | Game loop, Core, game states | `pz-engine`, `pz-client` | **In progress; the integration bottleneck.** State machine, loading and in-game states exist; most open checklist items land here. |
| 8 | Script parser | `pz-scripts`, `pz-script-parser` | **Done as a library** and loaded at boot. |
| 9 | Maps, chunks, world | `pz-world`, `pz-worldgen`, `pz-erosion`, `pz-lighting`, `pz-worldmap` | **Libraries ported**, chunk load/save works. Square mutations, erosion, fire, regions and the world map are only partly wired. |
| 10 | Characters, animation, models | `pz-characters`, `pz-anim`, `pz-model`, `pz-character-model`, `pz-ragdoll`, `pz-animals`, `pz-vehicles`, `pz-pathfind`, `pz-popman` | **Libraries ported**, several checked bit-for-bit against the original in isolation (e.g. zombie chase, body damage). Players and zombies update in the loop; pathfinding runs its thread and main updates. Live animals (population, behaviour, drawing, hutches, saving) and vehicles are wired with our own approximations; ragdoll and ballistics integration remains incomplete. |
| 11 | Audio | `pz-audio`, `pz-sound`, `pz-world-sound`, `pz-radio` | **Decoding done** (FSB5/Vorbis from FMOD banks). Script sounds are registered at boot and per session, volumes follow the options, positioned world sounds play. Fire sounds and radio are not wired. |
| 12 | Saves | in `pz-world::save`, `pz-core`, `pz-sqlite`, `pz-inventory` (no separate `pz-save` crate) | **Partial.** Chunk files, `map_t.bin`, player load and quit-save exist. Saved worlds load sandbox settings and basement placements. Vehicle persistence, reanimated players and hot saves still have open work. |
| 13 | Multiplayer | `pz-network` | Offline server and account data, packet types and RakNet transport code exist. The gameplay client and server remain unfinished. |

## What remains

Grouped from the open items in `ENGINE-WIRING.md`. Each bullet names the
section to search there for exact hook names and call order.

### 1. Lua API coverage (workstream 2)
- [ ] Bind the methods the shipped client Lua hits next, starting from the
      recorded stop in the inventory pane (`isFavouriteRecipeInput`).
- [x] `ItemCodeOnCreate.onCreateScarecrow` and `onCreateSkeletonDisplay` create a detached mannequin and save it into the moveable item. Installed tests read both stock payloads back and verify a costume override including its inventory, worn indices and added weight.
- [ ] Wire the new actual-reference `ArrayList` foundation to script,
      literature and character recipe-list fields.
- [x] Event and hook names load from the installed jar through `pz-classfile`.
- [x] Vehicles use the shared inventory-item and radio device bindings.

### 2. Boot
- [x] Boot loads enabled mods and installs the filesystem-backed `MapGroupsHost`.
- [x] `PerkFactory::init` before Lua initialization; `BodyLocations.lua`
      through the shared-Lua load before client Lua.
- [ ] Character simulation context, world sounds and states world installed
      at boot.
- [x] `ScriptManager` loading through `boot::load_scripts` in windowed
      and headless engine startup.
- [ ] HUD hosts for local/current player.

### 3. World simulation
- [ ] Pathfinding service: world bounds, thread/main updates, square-edit and
      vehicle hooks.
- [ ] Vehicles: chunk load/save, `VehiclesDB2`, virtual vehicle manager,
      physics world ownership (Bullet), models and lights.
- [ ] Fire: per-frame `IsoFireManager`, mutations, heat sources, sounds,
      fire fighting.
- [ ] Erosion and `ClimateManager` snow after cell load; climate values into
      the character simulation.
- [x] Animals: definitions, live animals, behaviour (approximated); animal paths of the original remain open.
- [ ] Ragdolls and ballistics: boot scripts, per-character controllers,
      shots, corpses.
- [ ] Square mutations and floor items routed through one path (objects
      added/removed, `AddWorldInventoryItem`, item drops), with the
      pathfinding, render and Lua hooks that depend on it.
- [ ] Tile overlays, broken/bent fences, key naming, story clutter,
      `MapObjects` callbacks.
- [ ] Climbs, stairs, fences, windows, sheet ropes and player death.
      Done: the interact key climbs a low fence and, held, an open window
      (`Hook.ContextualAction` → `ISClimbOverFence`/`ISClimbThroughWindow` →
      `ClimbOverFenceState`/`ClimbThroughWindowState`), and `IsoWindow.ToggleWindow`.
      Open: stairs, sheet ropes, death, the open/close window action's
      `faceThisObject`, `canClimbThrough` of thumpables and window frames.
- [ ] Radio: one `ZomboidRadio` per world, devices, Lua binding.
- [ ] Corpse rot, the live corpse registry, flies and reanimation.
- [ ] Building regions updates.

### 4. Inventory, HUD and interaction
- [ ] Character inventories, item owners, worn items and world-container
      parents for characters created outside the load path.
- [ ] Object picking (world and render side), HUD camera, shared tooltip.
- [ ] Health panel, moodles per character, alarm clocks, debug console.
- [ ] Chat (single player), world markers, gizmos.
- [ ] Timed-action and action-context phase timing; character visibility
      fading.

### 5. Saves
- [ ] Full game save (`GameWindow.save(true)`: sleep, menu save, quit) and
      hot save.
- [ ] Session save, characters side; reanimated players.
- [x] `IsoWorld::load_sandbox` reads `map_sand.bin` during world initialization.
- [x] World initialization reads or writes `map_basements.bin` for procedural placements.
- [ ] `WorldDictionary`: string/script register population and version
      hashing.
- [ ] Route the older value-container floor save through the
      actual-reference serializer.

### 6. Rendering
- [ ] Single `world_frame_full` call per frame, with sky, water and weather
      effects.
- [ ] Lighting from `ClimateManager::render_values`; screen (weather)
      shader inputs.
- [ ] Vehicles, corpses, world items, mannequins and animal corpses in the
      frame.
- [ ] Character lights, outlines, held/attached item textures.
- [ ] Frame extras: highlights, markers, area highlights, vision cone, fog.
- [ ] Split screen.
- [x] GPU faults stop the frame and report the cause through the engine's
      error exit. Actual device-loss testing remains open.
- [x] VSync updates on the active render surface. Core supplies the frame dimensions.

### 7. World map
- [ ] Map host inputs, live `MapFilesInfo`, image frame hooks, visited
      areas, symbols, streets and overlays.

### 8. Multiplayer
- [x] Packet type table (`PacketTypes`: wire ids, send settings, handling
      sides, anti-cheat lists) and role `Capability` in `pz-network`.
- [ ] Integrate the RakNet transport into `GameClient` and `GameServer` and implement network character states. Global-object command delivery currently runs in single player.

### 9. Verification
- [ ] Parity runs for subsystems only unit-tested so far (ragdolls, vehicles,
      stairs and slopes are called out in `PROGRESS.md`).
- [ ] CI builds and tests on Linux, Windows and both macOS architectures but
      has no game assets, so a green run does not establish gameplay parity.
      Installed-asset session checks are run locally and are opt-in.

## How to pick something up

1. Read the contribution rules in the [README](../README.md): no decompiled
   source, game scripts, assets or data derived from them may be committed.
   Keep that material under the git-ignored `local/` folder.
2. Set up the reference material listed in
   [WORKSTREAMS.md](WORKSTREAMS.md#reference-material): the installed game and
   a local decompile of `projectzomboid.jar` to port from. Point the client at
   the install with `--game-dir` or `PZ_GAME_DIR`.
3. Choose a scope:
   - **Smallest:** run a headless session
     (`pz-client --new-game test --headless-frames 120`), take the first Lua
     error naming a missing method, and bind it in `pz-lua-api` with tests.
   - **Medium:** take one open checkbox in `ENGINE-WIRING.md` whose library
     side already exists (most of them) and connect it in `pz-engine`.
   - **Large:** an unstarted area such as multiplayer.
4. Search `ENGINE-WIRING.md` for the item; each entry gives the functions to
   call and where in the original's order they belong.

## Known problems with the existing status files

- `PROGRESS.md` contains many duplicated entries from merges and its "In
  progress" / "Next" sections describe the long-passed main-menu milestone.
  Treat it as history.
- `ENGINE-WIRING.md` opens with roughly 600 lines of per-commit narrative
  before the checklist begins at "Boot".
- `WORKSTREAMS.md` names crates that were never created under those names
  (`pz-save`, `pz-net`) and a `tools/` directory that does not exist yet.
