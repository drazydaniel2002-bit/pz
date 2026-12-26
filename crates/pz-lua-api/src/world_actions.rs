//! The map as an action of a character changes it from Lua: the same rules
//! as the character states ([`pz_world_states::StatesWorldAdapter`]), with
//! what they set off (sounds, items on the floor, removed objects, alarms)
//! done once nothing of the world is borrowed.

use pz_characters::character::SimEvent;
use pz_kahlua::{LuaResult, Thread, Value};
use pz_pathfind::mover::ObjectRef;
use pz_world::{IsoCell, IsoMetaGrid, IsoSpriteManager};
use pz_world_states::{ClosingWindow, StatesEngine, StatesWorldAdapter, Thumper, ThumpSettings};

use crate::bind_character_sim::{fire_event, LuaGameCharacterRef};
use crate::bind_world_object::borrowed;

/// The game's random numbers.
struct GameDraws;

impl pz_world::java::GameRand for GameDraws {
    fn next(&mut self, max: i32) -> i32 {
        pz_core::random::next(max)
    }
}

enum Then {
    Event(SimEvent),
    /// An item for the floor of a square.
    Item { square: (i32, i32, i32), item: pz_inventory::shared::ItemRef, x: f32, y: f32, height: f32 },
    NewItem { square: (i32, i32, i32), item: String, x: f32, y: f32, key_id: Option<i32> },
}

struct Recorder<'a> {
    draws: GameDraws,
    geometry: &'a crate::bind_world::GeometryChanges,
    closing: Vec<ClosingWindow>,
    then: Vec<Then>,
}

impl Recorder<'_> {
    fn raise(&mut self, event: SimEvent) {
        self.then.push(Then::Event(event));
    }
}

impl StatesEngine for Recorder<'_> {
    fn rand(&mut self) -> &mut dyn pz_world::java::GameRand {
        &mut self.draws
    }
    fn closing_windows(&self) -> &[ClosingWindow] {
        &self.closing
    }
    fn geometry_changed(&mut self, cell: &IsoCell, meta: &IsoMetaGrid, sprites: &IsoSpriteManager, pos: (i32, i32, i32)) {
        self.geometry.notify(cell, meta, sprites, pos);
    }
    fn door_sprite_effects_enabled(&self) -> bool {
        false
    }
    fn add_world_sound(&mut self, sound: pz_world_states::WorldSoundRequest) {
        self.raise(SimEvent::InteractionNoise(sound));
    }
    fn play_sound(&mut self, chr: i32, name: &str, _object: Option<ObjectRef>) {
        self.raise(SimEvent::CharacterSound { chr, name: name.into() });
    }
    fn play_world_sound(&mut self, name: &str, square: (i32, i32, i32)) {
        self.raise(SimEvent::PositionedSound { name: name.into(), square });
    }
    fn add_world_inventory_item(
        &mut self,
        _cell: &mut IsoCell,
        _meta: &IsoMetaGrid,
        _sprites: &mut IsoSpriteManager,
        square: (i32, i32, i32),
        item: &pz_inventory::shared::ItemRef,
        x: f32,
        y: f32,
        height: f32,
    ) -> pz_inventory::floor_drop::HostResult<()> {
        self.then.push(Then::Item { square, item: item.clone(), x, y, height });
        Ok(())
    }
    fn add_world_item(
        &mut self,
        _cell: &mut IsoCell,
        _meta: &IsoMetaGrid,
        _sprites: &mut IsoSpriteManager,
        square: (i32, i32, i32),
        item: &str,
        x: f32,
        y: f32,
        key_id: Option<i32>,
    ) {
        self.then.push(Then::NewItem { square, item: item.into(), x, y, key_id });
    }
    fn object_removed(&mut self, square: (i32, i32, i32), object: &pz_world::IsoObjectRef, destroyed: bool) {
        self.raise(SimEvent::ObjectRemoved { square, object: object.clone(), destroyed });
    }
    fn on_container_update(&mut self) {
        self.raise(SimEvent::ContainerUpdate);
    }
    fn do_room_alarm(&mut self, room: i64, _building: pz_world::BuildingIdx) {
        self.raise(SimEvent::RoomAlarm(room));
    }
    fn zombie_triggers_house_alarm(&self) -> bool {
        crate::bind_sandbox::current_bool("ZombieLore.TriggerHouseAlarm").unwrap_or(false)
    }
    fn broken_fences(&self) -> Option<std::rc::Rc<std::cell::RefCell<pz_world_states::BrokenFences>>> {
        Some(crate::bind_broken_fences::shared_broken_fences())
    }
    fn is_breakable_fence(&self, sprite_name: &str) -> bool {
        crate::bind_broken_fences::shared_broken_fences().borrow().is_breakable_sprite(Some(sprite_name))
    }
    fn spawn_broken_fence_item(
        &mut self,
        _cell: &mut IsoCell,
        _meta: &IsoMetaGrid,
        _sprites: &mut IsoSpriteManager,
        square: (i32, i32, i32),
        item: &str,
        x: f32,
        y: f32,
    ) {
        self.then.push(Then::NewItem { square, item: item.into(), x, y, key_id: None });
    }
}

/// Runs `f` on the loaded map, then what it set off. `None` without a map.
pub(crate) fn act<T>(
    thread: &mut Thread,
    actor: Option<&LuaGameCharacterRef>,
    f: impl FnOnce(&mut StatesWorldAdapter<'_>) -> T,
) -> LuaResult<Option<T>> {
    let sprites = crate::bind_sprites::manager()?;
    let done = {
        let mut sprites = sprites.try_borrow_mut().map_err(|_| borrowed("IsoSpriteManager"))?;
        crate::bind_world::with_world_state_cell(|w| -> LuaResult<_> {
            let mut w = w.try_borrow_mut().map_err(|_| borrowed("IsoWorld"))?;
            let state = &mut *w;
            let (Some(cell), Some(meta)) = (state.cell.as_mut(), state.meta_grid.as_ref()) else {
                return Ok(None);
            };
            let mut runtime = pz_world_states::StatesRuntime::default();
            let mut engine = Recorder {
                draws: GameDraws,
                geometry: &state.geometry,
                closing: crate::bind_players::closing_windows(),
                then: Vec::new(),
            };
            let out = f(&mut StatesWorldAdapter::new(
                cell,
                meta,
                &mut sprites,
                ThumpSettings::default(),
                &mut runtime,
                &mut engine,
            ));
            Ok(Some((out, engine.then)))
        })?
    };
    let Some((out, then)) = done else { return Ok(None) };
    for t in then {
        settle(thread, actor, t)?;
    }
    Ok(Some(out))
}

/// The thumper view of an actor.
pub(crate) fn thumper_of(actor: &LuaGameCharacterRef) -> LuaResult<Thumper> {
    Ok(Thumper::of(&*actor.try_borrow().map_err(|_| borrowed("acting character"))?))
}

pub(crate) fn place(square: (i32, i32, i32), item: &pz_inventory::shared::ItemRef, x: f32, y: f32, height: f32) -> LuaResult<()> {
    use pz_inventory::floor_drop::FloorWorld;
    crate::bind_character_sim::FloorAccess::capture()
        .and_then(|mut floor| floor.add_world_inventory_item(square, item, x, y, height))
        .map_err(crate::bind_world_object::host_error)
}

fn settle(thread: &mut Thread, actor: Option<&LuaGameCharacterRef>, then: Then) -> LuaResult<()> {
    match then {
        Then::Item { square, item, x, y, height } => place(square, &item, x, y, height)?,
        Then::NewItem { square, item, x, y, key_id } => {
            let Some(item) = crate::bind_items::try_create_item(&item, 1.0)? else { return Ok(()) };
            crate::bind_items::initialise_item(thread, &item);
            if let Some(key) = key_id {
                item.borrow_mut().key_id = key;
            }
            place(square, &item, x, y, 0.0)?;
        }
        Then::Event(event) => match event {
            SimEvent::CharacterSound { name, .. } => {
                if let Some(actor) = actor {
                    crate::bind_eat::apply_audio_event(actor, &SimEvent::PlaySound(name))?;
                }
            }
            SimEvent::PositionedSound { name, square: (x, y, z) } => {
                crate::bind_audio::sound_system().borrow_mut().play_world_clip(
                    &name,
                    [x as f32 + 0.5, y as f32 + 0.5, z as f32],
                    true,
                );
            }
            SimEvent::InteractionNoise(request) => {
                let source = actor
                    .and_then(|a| a.try_borrow().ok().filter(|a| Some(a.id) == request.source).map(|a| a.sound_source()));
                let value = match (&source, actor) {
                    (Some(_), Some(a)) => crate::bind_character_sim::try_character_value(a).unwrap_or(Value::Nil),
                    _ => Value::Nil,
                };
                crate::bind_zombie::emit_world_sound(
                    thread,
                    request.with_source(source),
                    value,
                    crate::bind_zombie::NoiseKind::Once,
                )?;
            }
            SimEvent::ObjectRemoved { square, object, destroyed } => object_left_square(square, &object, destroyed, |name, args| {
                fire_event(thread, name, args);
            })?,
            SimEvent::ContainerUpdate => crate::bind_character_sim::fire_container_update(thread),
            SimEvent::RoomAlarm(room) => crate::bind_world::power::trigger_room_alarm(room)?,
            // The rest is for the character's own update.
            other => {
                if let Some(actor) = actor {
                    if let Ok(actor) = actor.try_borrow() {
                        let _ = &actor;
                        crate::bind_character_sim::current_sim_context().event(other);
                    }
                }
            }
        },
    }
    Ok(())
}

/// What Lua hears of a thing that left its square: `fire(event, args)` for
/// each event, in the game's order.
pub fn object_left_square(
    square: (i32, i32, i32),
    object: &pz_world::IsoObjectRef,
    destroyed: bool,
    mut fire: impl FnMut(&str, &[Value]),
) -> LuaResult<()> {
    crate::bind_world::with_world(|w| w.hutches.retain(|h| !std::rc::Rc::ptr_eq(h, object)));
    let built = object
        .try_borrow()
        .is_ok_and(|o| matches!(o.kind, pz_world::ObjectKind::Thumpable(_)));
    let value = crate::bind_world::square_queries::square_object_value(object, square)?;
    if destroyed && built {
        fire("OnDestroyIsoThumpable", &[value.clone(), Value::Nil]);
    }
    fire("OnObjectAboutToBeRemoved", std::slice::from_ref(&value));
    fire("OnTileRemoved", &[value]);
    Ok(())
}
