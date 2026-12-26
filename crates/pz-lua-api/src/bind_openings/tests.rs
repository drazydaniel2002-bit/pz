use super::*;
use crate::bind_character_sim::{character_value, LuaGameCharacter};
use crate::bind_world::{set_cell, set_meta_grid, with_world};
use pz_characters::character::CharacterKind;
use pz_kahlua::{stdlib, TableRef};
use pz_world::objects::{IsoDoor, IsoWindow};
use pz_world::sprite::{test_tables, IsoSpriteManager};
use pz_world::{IsoCell, IsoChunk, IsoGridSquare, IsoObject, ObjectSlot};
use std::cell::RefCell;
use std::rc::Rc;

/// Name and tile type.
const SPRITES: &[(&str, &str)] = &[
    ("window", "normal"),
    ("door_closed", "doorN"),
    ("door_open", "doorN"),
    ("fixtures_windows_curtains_01_16", "curtainW"),
    ("fixtures_windows_curtains_01_17", "curtainE"),
    ("fixtures_windows_curtains_01_18", "curtainN"),
    ("fixtures_windows_curtains_01_19", "curtainS"),
    ("fixtures_windows_curtains_01_20", "curtainW"),
    ("fixtures_windows_curtains_01_21", "curtainE"),
    ("fixtures_windows_curtains_01_22", "curtainN"),
    ("fixtures_windows_curtains_01_23", "curtainS"),
    ("carpentry_01_0", "normal"),
    ("carpentry_01_2", "normal"),
    ("carpentry_01_4", "normal"),
    ("carpentry_01_6", "normal"),
];

/// A window on the north edge of (2, 2) and a door on that of (4, 2), with a
/// player south of them.
struct Fixture {
    thread: Thread,
    player: LuaGameCharacterRef,
    old_sprites: Option<Rc<RefCell<IsoSpriteManager>>>,
    old_cell: Option<IsoCell>,
    observer: Option<pz_world::object_slot::ObjectObserver>,
}

impl Fixture {
    fn new() -> Self {
        let observer = pz_world::object_slot::install_object_observer(Some(crate::component_gc::observe_object));
        let old_sprites = crate::bind_sprites::manager().ok();
        let old_cell = with_world(|w| w.cell.take());
        let mut sprites = IsoSpriteManager::new(test_tables());
        let mut names = pz_world::sprite::PropertyValueMap::default();
        for name in ["WindowN", "WindowW", "DoorWallN", "DoorWallW", "WallSE", "tree", "lightR", "lightG", "lightB", "ItemHeight", "Surface", "doorTrans"] {
            names.entry(name).push(String::new());
        }
        sprites.generate_alias_map(names, &[]).unwrap();
        for (i, (name, ty)) in SPRITES.iter().enumerate() {
            let s = sprites.add_sprite(name, 900 + i as i32);
            let ty = sprites.tables.object_type_from_string(ty);
            sprites.sprites[s].name = Some(name.to_string());
            sprites.sprites[s].tile_type = ty;
            if *name == "door_closed" {
                let (tables, alias) = (sprites.tables.clone(), sprites.alias.clone());
                sprites.sprites[s].properties.set(&tables, &alias, "doorTrans", "", true);
            }
        }
        let named = |n: &str| Some(sprites.named_map[n]);
        let window = IsoWindow { north: true, health: 50, max_health: 50, closed_sprite: named("window"), ..Default::default() };
        let door = IsoDoor {
            north: true,
            health: 500,
            max_health: 500,
            closed_sprite: named("door_closed"),
            open_sprite: named("door_open"),
            ..Default::default()
        };
        let (pane, leaf) = (named("window"), named("door_closed"));
        crate::bind_sprites::install_sprite_manager(Some(Rc::new(RefCell::new(sprites))));
        let mut chunk = IsoChunk::new(0, 0);
        for x in 0..8 {
            for y in 0..8 {
                let mut sq = IsoGridSquare::new(x, y, 0);
                let kind = match (x, y) {
                    (2, 2) => Some((ObjectKind::Window(window.clone()), pane)),
                    (4, 2) => Some((ObjectKind::Door(door.clone()), leaf)),
                    _ => None,
                };
                if let Some((kind, sprite)) = kind {
                    let id = sq.new_object_id();
                    sq.objects.push(ObjectSlot::new(IsoObject::new(id, kind, sprite.map(Into::into))));
                    sq.special_objects.push(id);
                }
                chunk.set_square(x, y, 0, Some(sq.into()));
            }
        }
        let mut cell = IsoCell::default();
        cell.chunks.insert((0, 0), chunk);
        set_cell(Some(cell));
        set_meta_grid(Some(pz_world::IsoMetaGrid::blank(0, 0, 0, 0)));

        let mut thread = Thread::new(TableRef::new());
        stdlib::install(&mut thread, None).unwrap();
        crate::bind_java_util::register(&mut thread);
        crate::bind_misc_classes::register(&mut thread, None);
        crate::bind_world::register(&mut thread);
        crate::bind_world_object::register_classes(&mut thread);
        crate::bind_climb::register(&mut thread);
        let sm = crate::bind_registry::shared_script_manager();
        crate::bind_character_sim::register(&mut thread, sm.clone(), crate::bind_characters::shared_characters());
        crate::bind_item_container::register(&mut thread);
        crate::bind_fluid_barricade_regions::register(&mut thread);
        register(&mut thread);
        crate::expose::expose_enum(
            &mut thread,
            crate::bind_iso_enums::ISO_DIRECTIONS,
            &["N", "NW", "W", "SW", "S", "SE", "E", "NE"],
        );
        let player = Rc::new(RefCell::new(LuaGameCharacter::new(&sm, CharacterKind::Player)));
        {
            let mut p = player.borrow_mut();
            (p.vars.x, p.vars.y) = (2.5, 2.5);
            p.path.current_square = Some((2, 2, 0));
        }
        thread.globals().set_str("player", character_value(&player));
        let mut f = Fixture { thread, player, old_sprites, old_cell, observer };
        f.run(
            "function check(v, what) if not v then error('failed: ' .. tostring(what)) end end
             cell = IsoCell.getInstance()
             window = cell:getGridSquare(2, 2, 0):getObjects():get(0)
             door = cell:getGridSquare(4, 2, 0):getObjects():get(0)",
        );
        f
    }

    fn run(&mut self, source: &str) {
        let f = stdlib::load_string(source, Some("openings"), self.thread.globals().clone()).unwrap();
        self.thread.pcall(&f, &[]).unwrap_or_else(|e| panic!("{e:?}"));
    }

    /// Puts an item of the type in the player's inventory.
    fn carry(&self, ty: &str) {
        let template = pz_inventory::ItemTemplate::new(pz_inventory::ItemClass::Normal, "Base", ty);
        let mut item = pz_inventory::InventoryItem::create(Rc::new(template), 1);
        item.condition_max = 10;
        item.condition = 10;
        let item = pz_inventory::shared::try_new_item(item).unwrap();
        self.player.borrow().items.inventory.borrow_mut().items.push(item);
    }

    fn carried(&self) -> usize {
        self.player.borrow().items.inventory.borrow().items.len()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        crate::bind_players::reset();
        set_cell(self.old_cell.take());
        set_meta_grid(None);
        crate::bind_sprites::install_sprite_manager(self.old_sprites.take());
        pz_world::object_slot::install_object_observer(self.observer);
        pz_inventory::component_host::drain_retired_components();
        crate::component_gc::retry_pending();
        let _ = pz_kahlua::gc::collect_tables();
    }
}

#[test]
fn a_sheet_goes_from_the_pocket_to_the_window_and_opens() {
    let mut f = Fixture::new();
    f.carry("Sheet");
    f.run(
        "check(window:canAddCurtain(), 'can hang')
         check(window:HasCurtains() == nil, 'none yet')
         window:addSheet(player)
         curtain = window:HasCurtains()
         check(curtain ~= nil, 'hung')
         check(curtain:getSquare():getY() == 2, 'on the side of the player')
         check(curtain:getObjectAttachedTo() == window, 'attached')
         check(curtain:IsOpen(), 'open')
         window:openCloseCurtain(player)
         check(not curtain:IsOpen(), 'closed')
         curtain:ToggleDoor(player)
         check(curtain:IsOpen(), 'open again')
         check(curtain:canInteractWith(player), 'reachable')
         check(not window:canAddCurtain(), 'one is enough')",
    );
    assert_eq!(f.carried(), 0);
}

#[test]
fn a_door_opens_closes_and_keeps_a_sheet() {
    let mut f = Fixture::new();
    f.run(
        "check(not door:IsOpen(), 'closed')
         door:ToggleDoor(player)
         check(door:IsOpen(), 'open')
         door:ToggleDoorSilent()
         check(not door:IsOpen(), 'closed again')
         door:addSheet(true, nil)
         check(door:HasCurtains() == door, 'the door itself')
         check(door:getSheetSquare():getY() == 2, 'inside')
         local open = door:isCurtainOpen()
         door:toggleCurtain()
         check(door:isCurtainOpen() ~= open, 'toggled')
         door:setCurtainOpen(open)
         check(door:isCurtainOpen() == open, 'set')
         door:setHealth(3)
         check(door:getHealth() == 3 and door:getMaxHealth() == 500, 'health')
         door:setLockedByKey(true)
         check(door:isLockedByKey(), 'locked')
         check(door:getOppositeSquare():getY() == 1, 'the other side')
         check(IsoDoor.getDoubleDoorIndex(door) == -1 and IsoDoor.getGarageDoorIndex(door) == -1, 'plain')",
    );
}

#[test]
fn planks_and_metal_close_a_window_from_the_side_of_the_carpenter() {
    let mut f = Fixture::new();
    f.carry("Plank");
    f.run(
        "check(window:isBarricadeAllowed() and not window:isBarricaded(), 'bare')
         bar = IsoBarricade.AddBarricadeToObject(window, player)
         check(bar and bar:getObjectName() == 'Barricade', 'made ' .. tostring(bar))
         check(IsoBarricade.AddBarricadeToObject(window, false) == bar, 'the same one')
         check(bar:isDestroyed() and bar:canAddPlank(), 'empty')
         inv = player:getInventory()
         items = inv:getItems()
         plank = items:get(0)
         bar:addPlank(player, plank) bar:addPlank(player, plank) bar:addPlank(player, plank)
         check(bar:getNumPlanks() == 3 and bar:isBlockVision(), 'three')
         check(window:isBarricaded(), 'barricaded')
         check(window:getBarricadeForCharacter(player) == bar, 'on this side')
         check(window:getBarricadeOppositeCharacter(player) == nil, 'not on that one')
         check(IsoBarricade.GetBarricadeOnSquare(cell:getGridSquare(2, 2, 0), IsoDirections.N) == bar, 'by square')
         check(bar:getBarricadedObject() == window, 'of the window')
         bar:addMetal(player, nil)
         check(not bar:isMetal(), 'no metal over planks')
         bar:Damage(5000)
         check(bar:getNumPlanks() < 3, 'broken')",
    );
}

#[test]
fn a_square_says_what_stands_on_it() {
    let mut f = Fixture::new();
    crate::bind_players::set_player(0, Some(f.player.clone()));
    f.run(
        "south, west = cell:getGridSquare(2, 2, 0), cell:getGridSquare(1, 1, 0)
         north = cell:getGridSquare(2, 1, 0)
         check(south:getWindow() == window and south:getWindow(true) == window, 'window')
         check(south:getWindow(false) == nil and south:getDoor() == nil, 'nothing else')
         check(south:getWindowTo(north) == window and north:getWindowTo(south) == window, 'both ways')
         check(west:getWindowTo(south) == nil, 'not across the corner')
         check(cell:getGridSquare(4, 2, 0):getIsoDoor() == door, 'door')
         check(cell:getGridSquare(4, 2, 0):haveDoor() and not south:haveDoor(), 'have door')
         check(south:getObjectWithSprite('window') == window, 'by sprite')
         check(south:getPlayer() == player and north:getPlayer() == nil, 'player')
         check(south:isAdjacentTo(west) and south:DistTo(5, 2) == 3, 'near')
         check(south:getRadius(1):size() == 9, 'around')
         check(#south:getLuaTileObjectList() == 1, 'list')
         check(not south:hasModData(), 'no data')
         south:getModData().mark = 7
         check(south:hasModData() and south:getModData().mark == 7, 'kept')
         check(cell:getMaxX() == 7 and cell:getMinY() == 0, 'bounds')",
    );
    let saved = with_world(|w| {
        let sq = w.cell.as_ref().unwrap().get_grid_square(2, 2, 0).unwrap();
        let saved = sq.borrow().saved_mod_data().unwrap().unwrap().entries.len();
        saved
    });
    assert_eq!(saved, 1);
}

#[test]
fn an_object_answers_the_everyday_questions() {
    let mut f = Fixture::new();
    f.run(
        "check(window:getObjectName() == 'Window' and window:isExistInTheWorld(), 'there')
         window:setKeyId(31)
         check(window:getKeyId() == 31, 'key')
         check(not window:isHighlighted(), 'plain')
         window:setHighlighted(0, true, false)
         window:setHighlightColor(0, 1, 0, 0, 1)
         check(window:isHighlighted(0) and not window:isHighlighted(1), 'highlighted')
         window:setHighlighted(false)
         check(not window:isHighlighted(), 'plain again')
         check(window:getAlpha() == 1 and window:getTextureName() == 'window', 'looks')
         check(window:setOverlaySprite('door_open') and window:hasOverlaySprite(), 'overlay')
         check(not window:setOverlaySprite('door_open'), 'already')
         window:setCustomColor(0.5, 1, 1, 1)
         check(window:getCustomColor() ~= nil, 'colour')
         check(window:getSpecialObjectIndex() == 0, 'index')",
    );
}
