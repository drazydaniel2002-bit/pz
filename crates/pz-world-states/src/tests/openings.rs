//! Double, garage and built doors, sheets, barricades and sheet ropes.

use pz_characters::character::player::context::DoorActor;

use super::*;
use crate::door::door_state;
use crate::openings::BarricadePiece;

type Pos = (i32, i32, i32);

fn toggle(w: &mut World, r: ObjectRef, square: Pos, keys: &[i32]) {
    let have_key = |id: i32| keys.contains(&id);
    w.adapter().toggle_player_door(r, 1, &DoorActor { square, have_key: &have_key }).unwrap();
}

fn built_door(w: &mut World, x: i32, y: i32, closed: &str, open: &str, north: bool) -> ObjectRef {
    let t = IsoThumpable {
        north,
        is_door: true,
        closed_sprite: Some(w.m.named_map[closed]),
        open_sprite: Some(w.m.named_map[open]),
        can_barricade: true,
        ..Default::default()
    };
    w.add(x, y, closed, ObjectKind::Thumpable(Box::new(t)), true)
}

fn is_open(w: &World, r: ObjectRef) -> bool {
    door_state(&w.object(r).unwrap().borrow()).unwrap().open
}

/// The squares with an object of the double door, by the number of its
/// sprite.
fn gate_parts(w: &World) -> Vec<(String, Pos)> {
    let mut out = Vec::new();
    for x in 8..24 {
        for y in 8..16 {
            let sq = w.cell.get_grid_square(x, y, 0).unwrap();
            for o in &sq.borrow().objects {
                let o = o.borrow();
                let name = o.sprite.tile_projection().and_then(|s| w.m.sprites[s].name.clone()).unwrap_or_default();
                if name.starts_with("gate_n_01") {
                    out.push((name, (x, y, 0)));
                }
            }
        }
    }
    out.sort();
    out
}

fn gate(w: &mut World, x: i32, y: i32) -> Vec<ObjectRef> {
    (0..4)
        .map(|i| {
            let (closed, open) = (format!("gate_n_01_{i}"), ["gate_n_01_5", "gate_n_01_4", "gate_n_01_6", "gate_n_01_7"][i as usize]);
            let r = built_door(w, x + i, y, &closed, open, true);
            w.adapter().square_refreshed((x + i, y, 0));
            r
        })
        .collect()
}

#[test]
fn the_four_parts_of_a_gate_swing_together_and_come_back() {
    let mut w = World::new();
    let parts = gate(&mut w, 10, 10);
    assert_eq!(w.adapter().door_parts(parts[2]).len(), 4);
    let before = gate_parts(&w);
    toggle(&mut w, parts[1], (11, 11, 0), &[]);
    // The inner two are one square south, against the outer two.
    let open = gate_parts(&w);
    let on = |name: &str| open.iter().find(|p| p.0 == name).unwrap_or_else(|| panic!("{name}: {open:?}")).1;
    assert_eq!(on("gate_n_01_5"), (10, 10, 0));
    assert_eq!(on("gate_n_01_4"), (10, 11, 0));
    assert_eq!(on("gate_n_01_6"), (13, 11, 0));
    assert_eq!(on("gate_n_01_7"), (13, 10, 0));
    assert!(w.engine.played.last().unwrap().ends_with("Open"));
    // The middle is free to walk through.
    let middle = w.cell.get_grid_square(11, 10, 0).unwrap();
    assert!(!middle.borrow().has(w.m.tables.flag.collideN));
    let again = {
        let sq = w.cell.get_grid_square(10, 11, 0).unwrap();
        let sq = sq.borrow();
        let id = *sq.special_objects.last().unwrap();
        ObjectRef { x: 10, y: 11, z: 0, id }
    };
    toggle(&mut w, again, (11, 12, 0), &[]);
    assert_eq!(gate_parts(&w), before);
    assert!(w.engine.played.last().unwrap().ends_with("Close"));
}

#[test]
fn a_gate_with_something_in_its_way_stays() {
    let mut w = World::new();
    let parts = gate(&mut w, 10, 10);
    w.add(13, 11, "solid_block", ObjectKind::Object, false);
    let before = gate_parts(&w);
    toggle(&mut w, parts[0], (10, 11, 0), &[]);
    assert_eq!(gate_parts(&w), before);
}

#[test]
fn the_parts_of_a_garage_door_roll_up_together() {
    let mut w = World::new();
    let parts: Vec<_> = (0..3)
        .map(|i| {
            let mut k = super::door(true, 500);
            if let ObjectKind::Door(d) = &mut k {
                d.closed_sprite = Some(w.m.named_map[format!("garage_01_{i}").as_str()]);
                d.open_sprite = Some(w.m.named_map[format!("garage_01_{}", i + 3).as_str()]);
            }
            w.add(10 + i, 10, &format!("garage_01_{i}"), k, true)
        })
        .collect();
    assert_eq!(w.adapter().door_parts(parts[1]).len(), 3);
    toggle(&mut w, parts[1], (11, 11, 0), &[]);
    assert!(parts.iter().all(|&p| is_open(&w, p)));
    toggle(&mut w, parts[0], (11, 11, 0), &[]);
    assert!(parts.iter().all(|&p| !is_open(&w, p)));
}

#[test]
fn a_built_door_opens_and_its_lock_needs_the_key_from_outside() {
    let mut w = World::new();
    let d = built_door(&mut w, 10, 10, "door_n", "door_n_open", true);
    toggle(&mut w, d, (10, 10, 0), &[]);
    assert!(is_open(&w, d));
    toggle(&mut w, d, (10, 10, 0), &[]);
    assert!(!is_open(&w, d));
    w.object(d).unwrap().borrow_mut().key_id = 9;
    w.adapter().set_door_locked_by_key(d, true);
    // The squares of the test world are outside.
    toggle(&mut w, d, (10, 10, 0), &[]);
    assert!(!is_open(&w, d));
    assert!(w.engine.played.last().unwrap().ends_with("Locked"));
    toggle(&mut w, d, (10, 10, 0), &[9]);
    assert!(is_open(&w, d));
    // Without a sound and without keys.
    let heard = w.engine.played.len();
    w.adapter().toggle_door_silent(d);
    assert!(!is_open(&w, d));
    assert_eq!(w.engine.played.len(), heard);
}

fn window(w: &mut World, x: i32, y: i32) -> ObjectRef {
    let k = ObjectKind::Window(IsoWindow { north: false, health: 100, max_health: 100, ..Default::default() });
    w.add(x, y, "window_w", k, true)
}

#[test]
fn a_sheet_hangs_on_the_side_of_who_puts_it_up() {
    let mut w = World::new();
    let r = window(&mut w, 12, 10);
    assert!(w.adapter().curtains_of(r).is_none());
    assert!(w.adapter().add_sheet(r, (11, 10, 0)));
    let c = w.adapter().curtains_of(r).unwrap();
    assert_eq!((c.x, c.y), (11, 10), "on the west side");
    assert_eq!(w.adapter().curtain_target(c), Some(r));
    assert_eq!(w.adapter().curtain_is_open(r), Some(true));
    // A second one does not fit.
    assert!(!w.adapter().add_sheet(r, (12, 10, 0)));
    assert!(w.adapter().toggle_curtain(r, Some(1)));
    assert_eq!(w.adapter().curtain_is_open(c), Some(false));
    assert_eq!(w.engine.played.last().unwrap(), "CurtainShortClose");
    assert_eq!(w.object(c).unwrap().borrow().sprite, Some(w.m.named_map["fixtures_windows_curtains_01_17"]));
    assert!(w.adapter().can_reach_curtain(c, (11, 10, 0)));
    assert!(!w.adapter().can_reach_curtain(c, (9, 10, 0)));
    assert!(w.adapter().remove_sheet(r));
    assert!(w.adapter().curtains_of(r).is_none());
    assert!(w.object(c).is_none());
}

#[test]
fn a_door_with_a_pane_takes_a_sheet() {
    let mut w = World::new();
    let mut k = super::door(true, 500);
    if let ObjectKind::Door(d) = &mut k {
        d.closed_sprite = Some(w.m.named_map["door_glass"]);
    }
    let d = w.add(10, 10, "door_glass", k, true);
    assert!(w.adapter().can_add_sheet(d));
    assert!(w.adapter().add_sheet(d, (10, 10, 0)));
    assert_eq!(w.adapter().curtains_of(d), Some(d));
    assert_eq!(w.adapter().curtain_is_open(d), Some(true));
    w.adapter().toggle_curtain(d, None);
    assert_eq!(w.adapter().curtain_is_open(d), Some(false));
    assert!(w.adapter().remove_sheet(d));
    assert_eq!(w.adapter().curtain_is_open(d), None);
}

#[test]
fn planks_go_on_one_at_a_time_and_come_off_as_whole_as_they_were() {
    let mut w = World::new();
    let r = window(&mut w, 12, 10);
    assert!(w.adapter().barricade_allowed(r));
    // Someone to the west nails it on the far side.
    assert!(w.adapter().is_beyond(r, (11.5, 10.5)));
    let b = w.adapter().add_barricade(r, true).unwrap();
    assert_eq!((b.x, b.y), (11, 10));
    assert_eq!(w.adapter().add_barricade(r, true), Some(b), "one a side");
    assert_eq!(w.adapter().barricaded_object(b), Some(r));
    for _ in 0..4 {
        assert!(w.adapter().barricade_add(b, BarricadePiece::Plank, 1.0));
    }
    assert!(!w.adapter().barricade_add(b, BarricadePiece::Plank, 1.0));
    assert!(!w.adapter().barricade_add(b, BarricadePiece::MetalSheet, 1.0));
    w.adapter().barricade_damage(b, 250.0);
    assert_eq!(w.adapter().barricade_remove(b, BarricadePiece::Plank), Some(0.75));
    for left in [1.0, 1.0, 1.0] {
        assert_eq!(w.adapter().barricade_remove(b, BarricadePiece::Plank), Some(left));
    }
    assert!(w.object(b).is_none(), "it went with its last plank");
    assert!(w.adapter().barricade_of(r, true).is_none());
    let b = w.adapter().add_barricade(r, false).unwrap();
    assert!(w.adapter().barricade_add(b, BarricadePiece::MetalBar, 1.0));
    assert_eq!(w.adapter().barricade_remove(b, BarricadePiece::MetalSheet), None);
    assert_eq!(w.adapter().barricade_remove(b, BarricadePiece::MetalBar), Some(1.0));
}

/// Puts a square on `z`, with a floor or without.
fn storey(w: &mut World, x: i32, y: i32, z: i32, floor: bool) {
    let mut sq = IsoGridSquare::new(x, y, z);
    if floor {
        let id = sq.new_object_id();
        sq.objects.push(pz_world::ObjectSlot::new(IsoObject::new(id, ObjectKind::Object, Some(w.m.named_map["floor"]))));
    }
    sq.recalc_properties(&w.m);
    let ch = w.cell.chunks.get_mut(&(x.div_euclid(8), y.div_euclid(8))).unwrap();
    ch.set_square(x.rem_euclid(8), y.rem_euclid(8), z, Some(sq.into()));
}

#[test]
fn a_sheet_rope_goes_down_to_the_ground_and_is_taken_in_again() {
    let mut w = World::new();
    for z in 1..=2 {
        storey(&mut w, 12, 10, z, true);
        storey(&mut w, 11, 10, z, false);
    }
    let frame = {
        let sq = w.cell.get_grid_square(12, 10, 2).unwrap();
        let mut sq = sq.borrow_mut();
        let id = sq.new_object_id();
        sq.objects.push(pz_world::ObjectSlot::new(IsoObject::new(id, ObjectKind::WindowFrame { north: false }, None)));
        sq.special_objects.push(id);
        ObjectRef { x: 12, y: 10, z: 2, id }
    };
    // On the ground floor there is nowhere to hang it from.
    let low = window(&mut w, 14, 10);
    assert!(!w.adapter().can_add_sheet_rope(low));
    assert!(w.adapter().can_add_sheet_rope(frame));
    assert_eq!(w.adapter().count_add_sheet_rope(frame), 3);
    assert_eq!(w.adapter().add_sheet_rope(frame, "Rope"), 3);
    assert!(w.adapter().have_sheet_rope(frame));
    assert!(!w.adapter().can_add_sheet_rope(frame));
    for z in 0..=2 {
        let sq = w.cell.get_grid_square(11, 10, z).unwrap();
        assert!(sq.borrow().objects.iter().any(|o| o.borrow().sheet_rope), "level {z}");
    }
    assert_eq!(w.adapter().remove_sheet_rope(frame), vec!["Rope"; 3]);
    assert!(!w.adapter().have_sheet_rope(frame));
    assert!(w.adapter().can_add_sheet_rope(frame));
}
