//! Who is around: hordes at a door, contents that spill, zombies that know
//! doors.

use pz_characters::character::state::{StateWorld, ThumpTarget};

use super::*;

type Chr = GameCharacter<pz_inventory::shared::ItemRef>;

fn zombie(id: i32, x: f32, y: f32) -> Box<Chr> {
    let sm = ScriptManager::default();
    let mut z = Chr::new(&sm, CharacterKind::Zombie);
    z.id = id;
    (z.vars.x, z.vars.y) = (x, y);
    z.path.current_square = Some((x as i32, y as i32, 0));
    z.zombie.strength = 5;
    Box::new(z)
}

fn thump(w: &mut World, list: &mut CharacterList<pz_inventory::shared::ItemRef>, id: i32, target: ObjectRef) {
    let mut a = w.adapter().with_characters(list);
    let mut z = StateWorld::<pz_inventory::shared::ItemRef>::take_character(&mut a, id).unwrap();
    z.zombie.thump_target = Some(ThumpTarget::Object(target));
    a.thump(ThumpTarget::Object(target), &mut z);
    StateWorld::<pz_inventory::shared::ItemRef>::put_character(&mut a, z);
}

fn door_health(w: &World, r: ObjectRef) -> i32 {
    match &w.object(r).unwrap().borrow().kind {
        ObjectKind::Door(d) => d.health,
        _ => panic!("no door"),
    }
}

#[test]
fn a_door_only_gives_when_several_push_it() {
    let mut w = World::new();
    let d = w.add(10, 10, "door_n", door(true, 500), true);
    let mut alone: CharacterList<_> = vec![zombie(1, 10.5, 10.4), zombie(2, 15.5, 10.4)];
    thump(&mut w, &mut alone, 1, d);
    assert_eq!(door_health(&w, d), 500);
    let mut horde: CharacterList<_> = (0..5).map(|i| zombie(i, 10.2 + i as f32 * 0.15, 10.4)).collect();
    thump(&mut w, &mut horde, 1, d);
    assert!(door_health(&w, d) < 500);
}

#[test]
fn a_zombie_that_knows_doors_opens_the_unlocked_one() {
    let mut w = World::new();
    let mut k = door(true, 500);
    if let ObjectKind::Door(d) = &mut k {
        d.closed_sprite = Some(w.m.named_map["door_n"]);
        d.open_sprite = Some(w.m.named_map["door_n_open"]);
    }
    let d = w.add(10, 10, "door_n", k, true);
    let mut list: CharacterList<_> = vec![zombie(1, 10.5, 10.4)];
    list[0].zombie.cognition = 1;
    thump(&mut w, &mut list, 1, d);
    assert!(crate::door::door_state(&w.object(d).unwrap().borrow()).unwrap().open);
}

#[test]
fn who_stands_on_a_square_is_told_by_kind() {
    let mut w = World::new();
    let mut list: CharacterList<_> = vec![zombie(1, 10.5, 10.4), zombie(2, 10.1, 10.9), zombie(3, 11.0, 10.5)];
    let a = w.adapter().with_characters(&mut list);
    let on = |sq| StateWorld::<pz_inventory::shared::ItemRef>::zombies_on_square(&a, sq);
    assert_eq!(on((10, 10, 0)), vec![1, 2]);
    assert_eq!(on((11, 10, 0)), vec![3]);
    assert!(StateWorld::<pz_inventory::shared::ItemRef>::players_on_square(&a, (10, 10, 0)).is_empty());
}
