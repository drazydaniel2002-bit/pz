//! What the game's menus ask an animal: whether it can be milked, sheared,
//! picked up or petted, how it is doing and what it eats.
//!
//! The answers that need a rule of the game (age, seasons, milk, wool) are
//! `pz-animals`'; the rest is read off the animal's definition. Where the
//! original's rule is not known, the simplest one stands for it and the
//! comment says so.

use pz_characters::character::animal::CtxClock;
use pz_characters::pz_animals::{Animal, AnimalCharacter, AnimalCtx, AnimalDefinitions, AnimalStat};
use pz_inventory::item::{InventoryItem, ItemKind};
use pz_inventory::shared::{ContainerRef, ItemRef};

use super::*;
use crate::live_animals::{self, view, LiveAnimals};

/// The animal beside its character, with the clock, the sandbox options and
/// its definition. `None` for one the installed game does not define.
pub(super) fn ask<R>(
    chr: &LuaGameCharacterRef,
    f: impl FnOnce(&mut Animal, &mut LuaGameCharacter, AnimalCtx<'_>, &AnimalDefinitions) -> R,
) -> LuaResult<Option<R>> {
    let Some(live) = live_animals::current() else { return Ok(None) };
    let sim = crate::bind_character_sim::current_sim_context();
    let (clock, sandbox) = (CtxClock(&*sim), sim.animal_sandbox());
    let ctx = AnimalCtx { defs: &live.defs, clock: &clock, sandbox: &sandbox };
    let mut chr = chr.try_borrow_mut().map_err(|_| busy())?;
    let Some(adef) = chr.animal_fields().and_then(|f| f.def.as_ref()).map(|d| d.adef.clone()) else {
        return Ok(None);
    };
    Ok(chr.with_animal(|a, me| f(a, me, ctx, &adef)))
}

/// `Translator.getText(key)`, or our own words when the game has no such
/// text.
fn text(key: &str, spanish: &str, english: &str) -> String {
    let found = crate::item_tooltip::tr(key);
    if found != key {
        return found;
    }
    let es = crate::bind_text::with_translator(|t| t.get_language().name.starts_with("ES")).unwrap_or(false);
    (if es { spanish } else { english }).to_string()
}

fn filled(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|s| !s.is_empty())
}

/// How hungry or thirsty it is.
fn need(me: &LuaGameCharacter, stat: AnimalStat) -> f32 {
    AnimalCharacter::stat(me, stat)
}

fn strings(list: Option<&Vec<String>>) -> Value {
    list_value(list.into_iter().flatten().map(|s| Value::str(s)).collect())
}

/// Whether the animal takes `item` out of a hand.
pub(super) fn takes_from_hand(d: &AnimalDefinitions, item: &InventoryItem) -> bool {
    let Some(types) = d.feed_by_hand_type.as_ref() else { return false };
    if matches!(item.kind, ItemKind::Food(_)) && item.is_rotten() {
        return false;
    }
    let has = |s: Option<&str>| s.is_some_and(|s| types.iter().any(|t| t == s));
    let food_type = || match view::AnimalView::feed_kind(item) {
        pz_characters::pz_animals::env::FeedItemKind::Food { food_type, .. } => food_type,
        _ => None,
    };
    has(Some("All"))
        || has(Some(&item.get_full_type()))
        || has(Some(item.get_type()))
        || has(live_animals::farm::animal_feed_type(item).as_deref())
        || has(food_type().as_deref())
}

/// The items in `container` and its bags that `f` wants.
fn collect(container: &ContainerRef, f: &dyn Fn(&InventoryItem) -> bool, out: &mut Vec<ItemRef>) {
    let Ok(items) = container.try_borrow().map(|c| c.items.clone()) else { return };
    for item in items {
        let bag = {
            let Ok(i) = item.try_borrow() else { continue };
            if f(&i) {
                out.push(item.clone());
            }
            pz_inventory::shared::inventory_of(&i)
        };
        if let Some(bag) = bag {
            collect(&bag, f, out);
        }
    }
}

/// What `chr` carries that the animal eats from a hand.
pub(super) fn food_of(animal: &LuaGameCharacterRef, chr: &LuaGameCharacterRef) -> LuaResult<Vec<ItemRef>> {
    let Some(d) = animal.try_borrow().map_err(|_| busy())?.animal_fields().and_then(|f| f.def.as_ref()).map(|d| d.adef.clone())
    else {
        return Ok(Vec::new());
    };
    let bag = chr.try_borrow().map_err(|_| busy())?.items.inventory.clone();
    let mut out = Vec::new();
    collect(&bag, &|i| takes_from_hand(&d, i), &mut out);
    Ok(out)
}

/// The age in words. With enough husbandry, or cheating, the days too.
fn age_text(a: &Animal, me: &LuaGameCharacter, cx: AnimalCtx<'_>, cheat: bool, skill: i32) -> String {
    let stage = if a.is_baby().unwrap_or(false) {
        text("IGUI_Animal_Baby", "Cría", "Baby")
    } else if a.is_geriatric(me, cx) {
        text("IGUI_Animal_Geriatric", "Viejo", "Old")
    } else {
        text("IGUI_Animal_Adult", "Adulto", "Adult")
    };
    if !cheat && skill < 5 {
        return stage;
    }
    format!("{stage} ({} {})", a.age(), text("IGUI_Gametime_days", "días", "days"))
}

fn health_text(health: f32, cheat: bool, skill: i32) -> String {
    let words = match health {
        h if h >= 0.8 => text("IGUI_Animal_Healthy", "Sano", "Healthy"),
        h if h >= 0.5 => text("IGUI_Animal_Weak", "Débil", "Weak"),
        h if h >= 0.25 => text("IGUI_Animal_Sick", "Enfermo", "Sick"),
        h if h > 0.0 => text("IGUI_Animal_Dying", "Moribundo", "Dying"),
        _ => text("IGUI_health_Deceased", "Muerto", "Dead"),
    };
    if cheat || skill >= 7 {
        format!("{words} ({}%)", (health * 100.0).round() as i32)
    } else {
        words
    }
}

/// How fed it looks.
fn appearance_text(hunger: f32, thirst: f32, cheat: bool) -> String {
    let words = match hunger.max(thirst) {
        n if n < 0.3 => text("IGUI_Animal_WellFed", "Bien alimentado", "Well fed"),
        n if n < 0.6 => text("IGUI_Animal_Hungry", "Con hambre o sed", "Hungry or thirsty"),
        n if n < 0.9 => text("IGUI_Animal_VeryHungry", "Con mucha hambre o sed", "Very hungry or thirsty"),
        _ => text("IGUI_Animal_Starving", "Desnutrido", "Starving"),
    };
    if cheat {
        format!("{words} ({:.0}% / {:.0}%)", hunger * 100.0, thirst * 100.0)
    } else {
        words
    }
}

fn stress_text(stress: f32, cheat: bool, skill: i32) -> String {
    let words = match stress {
        s if s < 20.0 => text("IGUI_Animal_Calm", "Tranquilo", "Calm"),
        s if s < 40.0 => text("IGUI_Animal_Unnerved", "Inquieto", "Uneasy"),
        s if s < 70.0 => text("IGUI_Animal_Stressed", "Estresado", "Stressed"),
        _ => text("IGUI_Animal_Panicked", "Aterrado", "Terrified"),
    };
    if cheat || skill >= 7 {
        format!("{words} ({}%)", stress.round() as i32)
    } else {
        words
    }
}

/// Half of the fleece, which is when it starts to be seen.
fn fleece_is_grown(a: &Animal, cx: AnimalCtx<'_>) -> bool {
    a.can_be_sheared(cx) && a.data.wool_qty >= a.max_wool(cx) / 2.0
}

fn gives_milk(a: &Animal, d: &AnimalDefinitions) -> bool {
    d.can_be_milked && a.data.can_have_milk
}

fn icon(a: &Animal, me: &LuaGameCharacter) -> Option<String> {
    a.data_inventory_icon_texture_name(me).ok().flatten()
}

/// Registers the questions on `IsoAnimal` (`b`) and `AnimalData` (`data`).
pub(super) fn register(b: &crate::expose::ClassBuilder, data: &crate::expose::ClassBuilder) {
    /// `|animal, character, clock and options, definition, call| value`.
    macro_rules! ask {
        ($class:ident, $($name:literal)|+, |$a:pat_param, $me:pat_param, $cx:pat_param, $d:pat_param, $c:ident| $body:expr) => {
            $($class.method($name, |$c| {
                let chr = animal_of($c)?;
                let v: Option<Value> = ask(&chr, |$a, $me, $cx, $d| Lua::lua($body))?;
                Ok($c.push(v.unwrap_or(Value::Nil)))
            });)+
        };
    }

    // ---- what can be done with it ----
    ask!(b, "canBeFeedByHand", |_, _, _, d, _c| d.can_be_feed_by_hand);
    ask!(b, "canBeKilledWithoutWeapon", |_, _, _, d, _c| d.can_be_killed_without_weapon);
    ask!(b, "canBeMilked", |a, _, _, d, _c| gives_milk(a, d));
    // A tenth of a litre is what is worth sitting down for: our number.
    ask!(b, "readyToBeMilked", |a, _, _, d, _c| gives_milk(a, d) && a.data.milk_qty >= 0.1);
    ask!(b, "canBeSheared", |a, _, cx, _, _c| a.can_be_sheared(cx));
    ask!(b, "readyToBeSheared", |a, _, cx, _, _c| fleece_is_grown(a, cx));
    ask!(b, "canBePet", |_, _, _, d, _c| d.can_be_pet);
    ask!(b, "canBePicked", |a, me, _, d, _c| d.can_be_picked && !me.is_dead() && !a.on_hook);
    ask!(b, "canClimbStairs", |_, _, _, d, _c| d.can_climb_stairs);
    ask!(b, "canClimbFences", |_, _, _, d, _c| d.can_climb_fences);
    ask!(b, "canHaveEggs", |_, me, _, d, _c| d.eggs_per_day > 0 && AnimalCharacter::is_female(me));
    ask!(b, "canPoop", |_, _, _, d, _c| filled(&d.dung));
    ask!(b, "hasUdder", |_, _, _, d, _c| d.udder);
    ask!(b, "needMom", |_, _, _, d, _c| d.need_mom);
    ask!(b, "needHutch", |_, _, _, d, _c| d.hutches.as_ref().is_some_and(|h| !h.is_empty()));
    ask!(b, "attackOtherMales", |_, me, _, d, _c| !d.dont_attack_other_male && !AnimalCharacter::is_female(me));
    ask!(b, "haveHappyAnim", |_, _, _, d, _c| d.happy_anim > 0);
    ask!(b, "canDoAction", |a, me, _, _, _c| !me.animal_is_sitting() && !me.animal_is_moving() && !a.behavior.block_movement);
    ask!(b, "canBePutInHutch", |a, _, _, d, c| {
        let hutch = crate::bind_world_object::object_from_value(&c.arg(1)).map(|o| o.object.clone());
        let kind = hutch.as_ref().and_then(crate::bind_world_object::hutch::kind);
        let _ = a;
        kind.is_some_and(|k| d.hutches.as_ref().is_some_and(|h| h.contains(&k)))
    });

    // ---- who it is ----
    ask!(b, "getAdef", |_, _, _, d, _c| crate::bind_animals::def_value(d.clone()));
    for class in [b, data] {
        ask!(class, "getBreed", |a, _, _, _, _c| a.breed().cloned().map_or(Value::Nil, crate::bind_animals::breed_value));
        ask!(class, "getInventoryIconTextureName", |a, me, _, _, _c| opt_str(&icon(a, me)));
    }
    b.method("getInventoryIconTexture", |c| {
        let chr = animal_of(c)?;
        let name = ask(&chr, |a, me, _, _| icon(a, me))?.flatten();
        let v = match name {
            Some(name) => call_global(c.thread, "getTexture", &[Value::str(&name)])?,
            None => Value::Nil,
        };
        Ok(c.push(v))
    });
    ask!(b, "GetAnimSetName", |_, _, _, d, _c| opt_str(&d.animset));
    ask!(b, "getMate", |_, _, _, d, _c| opt_str(&d.mate));
    ask!(b, "getBabyType", |_, _, _, d, _c| opt_str(&d.baby_type));
    ask!(b, "getNextStageAnimalType", |a, _, _, _, _c| opt_str(
        &a.data.current_stage.as_ref().and_then(|s| s.next_stage.clone())
    ));
    ask!(b, "getMilkType", |a, _, _, _, _c| opt_str(&a.breed().and_then(|b| b.milk_type.clone())));
    ask!(b, "getMilkAnimPreset", |_, _, _, d, _c| opt_str(&d.milk_anim_preset));
    ask!(b, "getFeedByHandAnim", |_, _, _, d, _c| opt_str(&d.feed_by_hand_anim));
    ask!(b, "getFeatherItem", |a, _, _, _, _c| opt_str(&a.breed().and_then(|b| b.feather_item.clone())));
    ask!(b, "getFeatherNumber", |a, _, _, _, _c| a.breed().map_or(0, |b| b.max_feather));
    ask!(b, "getEatTypePossibleFromHand", |_, _, _, d, _c| strings(d.feed_by_hand_type.as_ref()));
    ask!(b, "getMinAgeForBaby", |a, _, cx, _, _c| a.min_age_for_baby(cx));
    ask!(b, "getEggsPerDay", |_, _, _, d, _c| d.eggs_per_day);
    ask!(b, "getMinClutchSize", |_, _, _, d, _c| d.min_clutch_size);
    ask!(b, "getMaxClutchSize", |_, _, _, d, _c| d.max_clutch_size);
    ask!(b, "getFertilizedTimeMax", |_, _, _, d, _c| d.fertilized_time_max);
    ask!(b, "getHungerBoost", |_, _, _, d, _c| d.hunger_boost);
    ask!(b, "getThirstBoost", |_, _, _, d, _c| d.thirst_boost);
    ask!(b, "getThumpDelay", |a, _, _, _, _c| a.thump_delay);
    ask!(b, "calcDamage", |_, me, _, _, _c| me.animal_calc_damage().unwrap_or(0.0));
    ask!(b, "getLastCellSavedToX", |a, _, _, _, _c| a.last_cell_saved_to_x);
    ask!(b, "getLastCellSavedToY", |a, _, _, _, _c| a.last_cell_saved_to_y);
    // The room it takes grows with it, as its corpse does.
    ask!(b, "getAnimalTrailerSize", |a, _, _, d, _c| trailer_size(a, d));
    ask!(b, "getCorpseSize", |a, _, _, d, _c| d.corpse_size * a.data.size);
    ask!(b, "getCorpseLength", |a, _, _, d, _c| d.corpse_length * a.data.size);
    ask!(b, "getBloodQuantity", |a, _, _, d, _c| d.min_blood + (d.max_blood - d.min_blood) * a.data.size.clamp(0.0, 1.0));

    // ---- how it is ----
    ask!(b, "haveMatingSeason", |a, _, cx, _, _c| a.have_mating_season(cx));
    ask!(b, "isInMatingSeason", |a, _, cx, _, _c| a.is_in_mating_season(cx));
    ask!(b, "isGeriatric", |a, me, cx, _, _c| a.is_geriatric(me, cx));
    ask!(b, "isHappy", |a, me, _, _, _c| {
        a.stress_level < 10.0 && need(me, AnimalStat::Hunger) < 0.3 && need(me, AnimalStat::Thirst) < 0.3
    });
    ask!(b, "isHeld", |a, _, _, _, _c| a.held_by.is_some());
    ask!(b, "isAnimalAttacking", |_, me, _, _, _c| me.animal_fields().is_some_and(|f| f.atk_target.is_some() || f.thump_target.is_some()));
    ask!(b, "isSkinRemoved", |a, _, _, _, _c| matches!(
        a.mod_data.rawget(&pz_world::save::lua_table::LuaKey::Str("skinned".into())),
        Some(pz_world::save::lua_table::LuaValue::Bool(true))
    ));
    ask!(b, "shouldBeSkeleton", |a, _, _, _, _c| a.should_be_skeleton);
    ask!(b, "shouldFollowWall", |a, _, _, _, _c| a.should_follow_wall);
    ask!(b, "getAgeText", |a, me, cx, _, c| Value::str(&age_text(a, me, cx, bool_arg(c, 1), int_arg(c, 2))));
    ask!(b, "getHealthText", |_, me, _, _, c| Value::str(&health_text(me.health, bool_arg(c, 1), int_arg(c, 2))));
    ask!(b, "getAppearanceText", |_, me, _, _, c| {
        Value::str(&appearance_text(need(me, AnimalStat::Hunger), need(me, AnimalStat::Thirst), bool_arg(c, 1)))
    });
    ask!(b, "getStressTxt", |a, _, _, _, c| Value::str(&stress_text(a.stress_level, bool_arg(c, 1), int_arg(c, 2))));
    for never in ["canRagdoll", "allowsTwist", "shouldBecomeZombieAfterDeath", "isLocalPlayer", "isAnimalRunningToDeathPosition"] {
        b.method(never, |c| Ok(c.push(false)));
    }

    // ---- what it eats ----
    for name in ["getPossibleLuringItems", "getAllPossibleFoodFromInv"] {
        b.method(name, |c| {
            let animal = animal_of(c)?;
            let food = match other(c, 1) {
                Some(chr) => food_of(&animal, &chr)?,
                None => Vec::new(),
            };
            Ok(c.push(list_value(food.iter().map(crate::bind_items::item_value).collect())))
        });
    }
    b.method("canEatFromTrough", |c| {
        let animal = animal_of(c)?;
        let trough = crate::bind_world_object::object_from_value(&c.arg(1)).map(|o| o.object.clone());
        let mut found = None;
        if let (Some(live), Some(trough)) = (live_animals::current(), trough) {
            let handle = live.object_handle(&trough);
            found = with_animal(&live, &animal, |a, _, env| {
                let ctx = env.ctx;
                a.data_can_eat_from_trough(handle, ctx, env)
            })?
            .flatten()
            .and_then(|i| live.item(i));
        }
        Ok(c.push(found.as_ref().map_or(Value::Nil, crate::bind_items::item_value)))
    });

    // ---- its family and where it is ----
    b.method("getMother", |c| {
        let animal = animal_of(c)?;
        let found = with_live(|live| {
            let a = animal.try_borrow().ok()?;
            let f = a.animal_fields()?;
            f.animal
                .mother
                .and_then(view::character_id)
                .and_then(|id| live.by_id(id))
                .or_else(|| (f.animal.mother_id > 0).then(|| live.by_animal_id(f.animal.mother_id)).flatten())
        });
        Ok(c.push(found.as_ref().map_or(Value::Nil, character_value)))
    });
    b.method("getBabies", |c| {
        let animal = animal_of(c)?;
        let babies: Vec<Value> = with_live(|live| {
            let id = animal.try_borrow().ok()?.animal_fields()?.animal.animal_id;
            let is_his = |a: &LuaGameCharacterRef| {
                a.try_borrow().is_ok_and(|a| {
                    a.animal_fields().is_some_and(|f| f.animal.mother_id == id && f.animal.is_baby().unwrap_or(false))
                })
            };
            Some(live.list().iter().filter(|a| is_his(a)).map(character_value).collect())
        })
        .unwrap_or_default();
        Ok(c.push(list_value(babies)))
    });
    b.method("getDZone", |c| {
        let zone = zone_of(&animal_of(c)?)?;
        Ok(c.push(zone.as_ref().map(crate::bind_designation::zone_value).transpose()?.unwrap_or(Value::Nil)))
    });
    b.method("getConnectedDZone", |c| {
        let zone = zone_of(&animal_of(c)?)?;
        let zones: Vec<Value> = zone
            .iter()
            .flat_map(live_animals::farm::connected)
            .map(|z| crate::bind_designation::zone_value(&z))
            .collect::<LuaResult<_>>()?;
        Ok(c.push(list_value(zones)))
    });
    for (class, name) in [(b, "getHutch"), (data, "getRegionHutch")] {
        class.method(name, |c| {
            let animal = animal_of(c)?;
            let hutch = with_live(|live| {
                let handle = animal.try_borrow().ok()?.animal_fields()?.animal.hutch;
                handle.and_then(|h| live.object(h))
            });
            Ok(c.push(hutch.as_ref().map(crate::bind_world_object::object_value).transpose()?.unwrap_or(Value::Nil)))
        });
    }
    b.method("getHook", |c| {
        let at = animal_of(c)?.try_borrow().map_err(|_| busy())?.animal_fields().and_then(|f| f.animal.hook);
        let hook = at.and_then(crate::live_animals::settle::hook_at);
        Ok(c.push(hook.as_ref().map(crate::bind_world_object::object_value).transpose()?.unwrap_or(Value::Nil)))
    });
    b.method("getRandomSquareInZone", |c| {
        let animal = animal_of(c)?;
        let mut square = None;
        if let Some(live) = live_animals::current() {
            square = with_animal(&live, &animal, |a, _, env| a.random_square_in_zone(env))?.flatten();
        }
        let at = square.and_then(pz_characters::pz_animals::square_ref_xyz);
        Ok(c.push(at.map_or(Value::Nil, |(x, y, z)| crate::bind_world::square_value(x, y, z))))
    });

    // ---- its growth ----
    ask!(data, "canHaveBaby", |a, me, cx, _, _c| a.data_can_have_baby(me, cx));
    ask!(data, "canBePregnant", |a, me, cx, _, _c| a.data_can_be_pregnant(me, cx));
    ask!(data, "getPregnantPeriod", |a, _, cx, _, _c| a.data_pregnant_period(cx));
    ask!(data, "getTimeBeforeNextPregnancy", |a, _, cx, _, _c| a.data_time_before_next_pregnancy(cx));
    ask!(data, "getLastPregnancyPeriod", |a, _, cx, _, _c| opt_str(&a.data_last_pregnancy_period(cx)));
    ask!(data, "getClutchSize", |a, _, _, _, _c| a.data.clutch_size);
    ask!(data, "haveLayingEggPeriod", |a, _, cx, _, _c| a.data_have_laying_egg_period(cx));
    ask!(data, "isInLayingEggPeriod", |a, _, cx, _, _c| a.data_is_in_laying_egg_period(cx.clock.calendar_millis(), cx));
    ask!(data, "getGeriatricPercentage", |a, _, cx, _, _c| a.geriatric_percentage(cx));
    ask!(data, "getMaxAgeGeriatric", |a, _, cx, _, _c| a.max_age_geriatric(cx));
    ask!(data, "getAgeGrowModifier", |a, _, cx, _, _c| a.data_age_grow_modifier(cx));
    ask!(data, "getHealthLoss", |a, _, cx, _, c| a.data_health_loss((!c.arg(1).is_nil()).then(|| num_arg(c, 1) as f32), cx));
    ask!(data, "reduceHealthDueToMilk", |a, _, cx, _, _c| a.data_reduce_health_due_to_milk(cx));
    ask!(data, "getMinSize", |a, _, cx, _, _c| a.min_size(cx).unwrap_or(0.0));
    ask!(data, "getMaxSize", |a, _, cx, _, _c| a.max_size(cx).unwrap_or(1.0));
    ask!(data, "getMinWeight", |a, _, cx, _, _c| a.min_weight(cx));
    ask!(data, "getMaxWeight", |a, _, cx, _, _c| a.max_weight(cx));
    ask!(data, "getMinMilk", |a, _, cx, _, _c| a.min_milk(cx));
    ask!(data, "getMaxMilk", |a, _, cx, _, _c| a.max_milk(cx));
    ask!(data, "getMilkInc", |a, _, cx, _, _c| a.data_milk_inc(cx));
    ask!(data, "getMaxWool", |a, _, cx, _, _c| a.max_wool(cx));
    ask!(data, "getWoolInc", |a, _, cx, _, _c| a.data_wool_inc(cx));
    ask!(data, "getLastTimeMilkedInHour", |a, _, cx, _, _c| a.data_last_time_milked_in_hour(cx));
    ask!(data, "getLastImpregnatePeriod", |a, _, _, _, _c| a.data.last_impregnate_time);
    ask!(data, "getGrowStage", |_, _, _, d, _c| list_value(
        d.stages.iter().cloned().map(crate::bind_animals::stage_value).collect()
    ));
    data.method("getAttachedPlayer", |c| {
        let id = animal_of(c)?.try_borrow().map_err(|_| busy())?.animal_fields().and_then(|f| f.animal.data.attached_player);
        let player = id.and_then(view::character_id).and_then(player_by_id);
        Ok(c.push(player.as_ref().map_or(Value::Nil, character_value)))
    });
    data.method("getAttachedTree", |c| {
        let at = animal_of(c)?.try_borrow().map_err(|_| busy())?.animal_fields().and_then(|f| f.animal.data.attached_tree);
        let tree = with_live(|live| at.and_then(|t| live.object(t)));
        Ok(c.push(tree.as_ref().map(crate::bind_world_object::object_value).transpose()?.unwrap_or(Value::Nil)))
    });
}

/// How much of a trailer it fills.
pub(crate) fn trailer_size(a: &Animal, d: &AnimalDefinitions) -> f32 {
    d.trailer_base_size * a.data.size
}

fn zone_of(animal: &LuaGameCharacterRef) -> LuaResult<Option<pz_world::designation::DesignationZoneRef>> {
    let (known, (x, y, z)) = {
        let a = animal.try_borrow().map_err(|_| busy())?;
        let known = a.animal_fields().and_then(|f| f.animal.d_zone);
        (known, (a.vars.x.floor() as i32, a.vars.y.floor() as i32, a.vars.z.floor() as i32))
    };
    match with_live(|live| known.and_then(|h| live.zone(h))) {
        Some(zone) => Ok(Some(zone)),
        None => crate::bind_designation::animal_zone_at((x, y, z)),
    }
}

pub(super) fn with_live<R>(f: impl FnOnce(&LiveAnimals) -> Option<R>) -> Option<R> {
    live_animals::current().and_then(|live| f(&live))
}
