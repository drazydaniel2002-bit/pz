//! The options of the world context menu for the things a player finds in
//! the world: doors, windows, curtains, items on the ground, generators,
//! sinks, stoves, padlocks and graves.
//!
//! The callbacks are the ones `ISWorldObjectContextMenu.lua` defines for
//! these options, with the arguments each of them takes. What decides
//! whether an option shows is written for this port from what the callbacks
//! and their timed actions need; it is not a copy of the original's code.

use pz_kahlua::{LuaResult, TableRef, Value};

use super::entries::Args;
use super::helpers::{is_empty_menu, joypad_state, set_not_available, set_tool_tip, sub_menu};
use super::{append, contains_value, null_pointer, table_at, Cx};
use crate::bind_globals::instance_of;

/// What every option needs: the menu, who opened it and on what.
pub(super) struct Menu<'a> {
    pub a: &'a Args,
    pub context: Value,
    pub player_obj: Value,
    pub inventory: Value,
    pub worldobjects: Value,
    pub has_hammer: bool,
    pub has_remove_barricade: bool,
}

impl Menu<'_> {
    fn fetch(&self, key: &str) -> Value {
        self.a.fetch.get_str(key)
    }

    fn player(&self) -> Value {
        Value::Num(self.a.player)
    }

    /// An option that makes the character stand up first, with the text
    /// `ContextMenu_<key>` and the callback `ISWorldObjectContextMenu.<on>`.
    fn add(&self, cx: &mut Cx<'_>, menu: &Value, key: &str, target: &Value, on: &str, args: &[Value]) -> LuaResult<Value> {
        let text = cx.text(&format!("ContextMenu_{key}"))?;
        self.add_named(cx, menu, text, target, on, args)
    }

    fn add_named(&self, cx: &mut Cx<'_>, menu: &Value, text: Value, target: &Value, on: &str, args: &[Value]) -> LuaResult<Value> {
        let f = cx.func(&format!("ISWorldObjectContextMenu.{on}"));
        cx.option(menu, "addGetUpOption", text, target.clone(), f, args)
    }

    /// An option that only opens a submenu.
    fn folder(&self, cx: &mut Cx<'_>, menu: &Value, text: Value) -> LuaResult<(Value, Value)> {
        let option = cx.option(menu, "addOption", text, Value::Nil, Value::Nil, &[])?;
        let sub = sub_menu(cx, menu, &option)?;
        Ok((option, sub))
    }

    fn folder_of(&self, cx: &mut Cx<'_>, menu: &Value, object: &Value, fallback: &str) -> LuaResult<(Value, Value)> {
        let name = object_name(cx, object, fallback)?;
        let (option, sub) = self.folder(cx, menu, name)?;
        icon_of_sprite(cx, &option, object);
        Ok((option, sub))
    }

    fn has_item(&self, cx: &mut Cx<'_>, kind: &str) -> LuaResult<bool> {
        cx.is(&self.inventory, "containsTypeRecurse", &[Value::str(kind)])
    }

    fn count(&self, cx: &mut Cx<'_>, kind: &str) -> LuaResult<f64> {
        cx.num(&self.inventory, "getItemCountRecurse", &[Value::str(kind)])
    }

    /// The first unbroken item with the tag.
    fn tool(&self, cx: &mut Cx<'_>, tag: &'static str) -> LuaResult<Value> {
        cx.first_recurse(&self.inventory, move |cx, i| cx.not_broken_with_tag(i, tag))
    }

    /// The items a predicate picks from the inventory and its bags.
    fn items(&self, cx: &mut Cx<'_>, pred: impl Fn(&mut Cx<'_>, &Value) -> LuaResult<bool> + 'static) -> LuaResult<Vec<Value>> {
        let f = pz_kahlua::NativeFunction::new("predicate", move |c| {
            let item = c.arg(0);
            let r = pred(&mut Cx { t: c.thread }, &item)?;
            Ok(c.push(r))
        });
        let list = cx.call(&self.inventory, "getAllEvalRecurse", &[Value::Native(f)])?;
        java_list(cx, &list)
    }

    fn in_vehicle(&self, cx: &mut Cx<'_>) -> LuaResult<bool> {
        Ok(!cx.call(&self.player_obj, "getVehicle", &[])?.is_nil())
    }

    fn knows(&self, cx: &mut Cx<'_>, recipe: &str) -> LuaResult<bool> {
        cx.is(&self.player_obj, "isRecipeActuallyKnown", &[Value::str(recipe)])
    }

    fn perk(&self, cx: &mut Cx<'_>, perk: &str) -> LuaResult<f64> {
        let perk = cx.static_field("Perks", perk);
        cx.num(&self.player_obj, "getPerkLevel", &[perk])
    }

    /// `playerInv:haveThisKeyId(id)`.
    fn has_key(&self, cx: &mut Cx<'_>, id: &Value) -> LuaResult<bool> {
        if id.as_num().is_none_or(|n| n < 0.0) {
            return Ok(false);
        }
        Ok(cx.call(&self.inventory, "haveThisKeyId", &[id.clone()])?.truthy())
    }

    /// Barricading and taking barricades off a door, a window or a frame.
    fn barricades(&self, cx: &mut Cx<'_>, menu: &Value, object: &Value) -> LuaResult<()> {
        let barricade = cx.call(object, "getBarricadeForCharacter", &[self.player_obj.clone()])?;
        let (mut planks, mut metal) = (0.0, false);
        if !barricade.is_nil() {
            planks = cx.num(&barricade, "getNumPlanks", &[])?;
            let bars = cx.is(&barricade, "isMetalBar", &[])?;
            metal = bars || cx.is(&barricade, "isMetal", &[])?;
            let torch = !cx
                .first_recurse(&self.inventory, |cx, i| {
                    Ok(cx.call(i, "getType", &[])?.as_str() == Some("BlowTorch") && cx.num(i, "getCurrentUses", &[])? >= 1.0)
                })?
                .is_nil();
            if metal && torch {
                let on = if bars { "onUnbarricadeMetalBar" } else { "onUnbarricadeMetal" };
                self.add(cx, menu, "Unbarricade", &self.worldobjects, on, &[object.clone(), self.player()])?;
            } else if planks > 0.0 && self.has_remove_barricade {
                self.add(cx, menu, "Unbarricade", &self.worldobjects, "onUnbarricade", &[object.clone(), self.player()])?;
            }
        }
        if metal || !cx.is(object, "isBarricadeAllowed", &[])? {
            return Ok(());
        }
        // The entities of scripts/.../barricades: the west face of each.
        let more_planks = barricade.is_nil() || cx.is(&barricade, "canAddPlank", &[])?;
        if more_planks && self.has_hammer && self.has_item(cx, "Plank")? && self.count(cx, "Nails")? >= 2.0 {
            self.barricade_with(cx, menu, "Barricade", "carpentry_01_8", "Item_Plank")?;
        }
        if planks > 0.0 || self.perk(cx, "MetalWelding")? < 3.0 {
            return Ok(());
        }
        if self.has_item(cx, "BlowTorch")? && self.has_item(cx, "WeldingRods")? {
            if self.has_item(cx, "SheetMetal")? {
                self.barricade_with(cx, menu, "MetalBarricade", "constructedobjects_01_24", "Item_SheetMetal")?;
            }
            let bars = self.count(cx, "IronBar")? + self.count(cx, "MetalBar")? + self.count(cx, "SteelBar")?;
            if bars >= 3.0 {
                self.barricade_with(cx, menu, "MetalBarBarricade", "constructedobjects_01_55", "Item_MetalBar")?;
            }
        }
        Ok(())
    }

    fn barricade_with(&self, cx: &mut Cx<'_>, menu: &Value, key: &str, sprite: &str, icon: &str) -> LuaResult<()> {
        let option = self.add(cx, menu, key, &Value::str(sprite), "onBarricade", &[self.player_obj.clone()])?;
        set_icon(cx, &option, icon);
        Ok(())
    }

    /// Opening a locked door or window with a crowbar.
    fn force_open(&self, cx: &mut Cx<'_>, menu: &Value, object: &Value) -> LuaResult<()> {
        if cx.is(object, "IsOpen", &[])? || !cx.is(object, "isLocked", &[])? || self.tool(cx, "CROWBAR")?.is_nil() {
            return Ok(());
        }
        let option = self.add(cx, menu, "Force", &self.worldobjects, "onForceOpen", &[object.clone(), self.player()])?;
        let why = if cx.is(object, "isBarricaded", &[])? {
            "ContextMenu_Force_isBarricaded"
        } else if cx.is(object, "isNotValidForForcing", &[])? {
            "ContextMenu_Force_cannotBeForced"
        } else {
            return Ok(());
        };
        set_not_available(&option)?;
        let description = cx.text(why)?;
        set_tool_tip(cx, &option, None, description)
    }

    /// Opening, closing and taking down curtains; `curtain` is the door
    /// itself for the ones a door has.
    fn curtains(&self, cx: &mut Cx<'_>, menu: &Value, curtain: &Value, open: bool) -> LuaResult<()> {
        let key = if open { "Close_curtains" } else { "Open_curtains" };
        self.add(cx, menu, key, &self.worldobjects, "onOpenCloseCurtain", &[curtain.clone(), self.player()])?;
        let f = cx.func("ISWorldObjectContextMenu.addRemoveCurtainOption");
        cx.t.call1(&f, &[menu.clone(), self.worldobjects.clone(), curtain.clone(), self.player()])?;
        Ok(())
    }

    fn add_sheet(&self, cx: &mut Cx<'_>, menu: &Value, object: &Value) -> LuaResult<()> {
        if self.has_item(cx, "Sheet")? && cx.is(object, "canAddCurtain", &[])? {
            let option = self.add(cx, menu, "Add_sheet", &self.worldobjects, "onAddSheet", &[object.clone(), self.player()])?;
            set_icon(cx, &option, "Item_Sheet");
        }
        Ok(())
    }

    /// `doDoorMenu`: what a player does with a door.
    pub fn door(&self, cx: &mut Cx<'_>, sub: &Value) -> LuaResult<()> {
        let door = self.fetch("door");
        if door.is_nil() || self.in_vehicle(cx)? {
            return Ok(());
        }
        let args = [door.clone(), self.player()];
        let open = cx.is(&door, "IsOpen", &[])?;
        cx.part("door", |cx| {
            if !cx.is(&door, "isBarricaded", &[])? {
                let key = if open { "Close_door" } else { "Open_door" };
                self.add(cx, sub, key, &self.worldobjects, "onOpenCloseDoor", &args)?;
            }
            Ok(())
        });
        cx.part("door lock", |cx| {
            let key = self.fetch("doorKeyId");
            let square = cx.call(&self.player_obj, "getCurrentSquare", &[])?;
            if square.is_nil() || key.is_nil() || open {
                return Ok(());
            }
            let props = cx.call(&square, "getProperties", &[])?;
            // From inside no key is needed.
            if !cx.has_flag(&props, "exterior")? || self.has_key(cx, &key)? {
                if cx.is(&door, "isLockedByKey", &[])? {
                    self.add(cx, sub, "UnlockDoor", &self.worldobjects, "onUnLockDoor", &[self.player(), door.clone(), key])?;
                } else {
                    self.add(cx, sub, "LockDoor", &self.worldobjects, "onLockDoor", &[self.player(), door.clone()])?;
                }
            }
            Ok(())
        });
        cx.part("door curtains", |cx| {
            if !instance_of(&door, "IsoDoor") {
                return Ok(());
            }
            if cx.call(&door, "HasCurtains", &[])?.truthy() {
                let open = cx.is(&door, "isCurtainOpen", &[])?;
                self.curtains(cx, sub, &door, open)
            } else {
                self.add_sheet(cx, sub, &door)
            }
        });
        cx.part("door barricades", |cx| self.barricades(cx, sub, &door));
        cx.part("force door", |cx| self.force_open(cx, sub, &door));
        Ok(())
    }

    /// The options of a window, of its frame and of its curtains.
    pub fn window(&self, cx: &mut Cx<'_>, sub: &Value) -> LuaResult<()> {
        let window = self.fetch("window");
        let invincible = matches!(self.fetch("invincibleWindow"), Value::Bool(true));
        if self.in_vehicle(cx)? {
            return Ok(());
        }
        if !window.is_nil() && !invincible {
            cx.part("window", |cx| self.pane(cx, sub, &window));
            cx.part("window barricades", |cx| self.barricades(cx, sub, &window));
            cx.part("force window", |cx| self.force_open(cx, sub, &window));
        }
        for key in [
            "window",
            "windowFrame",
            "hoppableN",
            "hoppableN_2",
            "hoppableW",
            "hoppableW_2",
            "thumpableWindowN",
            "thumpableWindowN_2",
            "thumpableWindowW",
            "thumpableWindowW_2",
        ] {
            let object = self.fetch(key);
            if object.is_nil() || cx.sprite_has(&object, "makeWindowInvincible").unwrap_or(false) {
                continue;
            }
            cx.part("escape rope", |cx| {
                let f = cx.func("ISWorldObjectContextMenu.doSheetRopeOptions");
                cx.t.call1(
                    &f,
                    &[
                        sub.clone(),
                        object.clone(),
                        self.worldobjects.clone(),
                        self.player(),
                        self.player_obj.clone(),
                        self.inventory.clone(),
                        Value::Bool(self.has_hammer),
                        Value::Bool(false),
                    ],
                )?;
                Ok(())
            });
        }
        let frame = self.fetch("windowFrame");
        let built = self.fetch("thumpableWindow");
        let mut curtain = self.fetch("curtain");
        for holder in [&window, &frame, &built] {
            if curtain.is_nil() && !holder.is_nil() {
                curtain = cx.call(holder, "HasCurtains", &[])?;
            }
        }
        if !curtain.is_nil() && !invincible {
            cx.part("curtains", |cx| {
                let open = cx.is(&curtain, "IsOpen", &[])?;
                self.curtains(cx, sub, &curtain, open)
            });
        }
        let opening = if window.is_nil() && built.is_nil() { &frame } else { &built };
        if !opening.is_nil() && window.is_nil() && !invincible {
            cx.part("window frame", |cx| {
                self.climb_through(cx, sub, opening)?;
                if curtain.is_nil() {
                    self.add_sheet(cx, sub, opening)?;
                }
                self.barricades(cx, sub, opening)
            });
        }
        Ok(())
    }

    fn climb_through(&self, cx: &mut Cx<'_>, sub: &Value, object: &Value) -> LuaResult<()> {
        if !cx.is(object, "canClimbThrough", &[self.player_obj.clone()])? {
            return Ok(());
        }
        if cx.is(&self.player_obj, "isDraggingCorpse", &[])? {
            self.add(cx, sub, "ThrowCorpseThroughWindow", &self.player_obj, "onThrowCorpseThroughWindow", &[object.clone()])?;
        } else {
            self.add(cx, sub, "Climb_through", &self.worldobjects, "onClimbThroughWindow", &[object.clone(), self.player()])?;
        }
        Ok(())
    }

    fn pane(&self, cx: &mut Cx<'_>, sub: &Value, window: &Value) -> LuaResult<()> {
        let args = [window.clone(), self.player()];
        let smashed = cx.is(window, "isSmashed", &[])?;
        let barricaded = cx.is(window, "isBarricaded", &[])?;
        if !smashed && !barricaded {
            let open = cx.is(window, "IsOpen", &[])?;
            if open || !cx.is(window, "isPermaLocked", &[])? {
                let key = if open { "Close_window" } else { "Open_window" };
                self.add(cx, sub, key, &self.worldobjects, "onOpenCloseWindow", &args)?;
            }
            if !open {
                self.add(cx, sub, "Smash_window", &self.worldobjects, "onSmashWindow", &args)?;
            }
        }
        if smashed && !barricaded && !cx.is(window, "isGlassRemoved", &[])? {
            let option = self.add(cx, sub, "RemoveBrokenGlass", &self.worldobjects, "onRemoveBrokenGlass", &args)?;
            if cx.call(&self.player_obj, "getPrimaryHandItem", &[])?.is_nil() {
                set_not_available(&option)?;
                let description = cx.text("Tooltip_RemoveBrokenGlassNoItem")?;
                set_tool_tip(cx, &option, None, description)?;
            }
        }
        self.climb_through(cx, sub, window)?;
        if cx.call(window, "HasCurtains", &[])?.is_nil() {
            self.add_sheet(cx, sub, window)?;
        }
        Ok(())
    }

    /// `doThumpableMenu`: climbing over what the players built.
    pub fn built(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let thump = self.fetch("thump");
        if self.in_vehicle(cx)? || !cx.is(&thump, "isHoppable", &[])? {
            return Ok(());
        }
        if cx.is(&thump, "canClimbOver", &[self.player_obj.clone()])? {
            let args = [thump, Value::Nil, self.player()];
            self.add(cx, &self.context, "Climb_over", &self.worldobjects, "onClimbOverFence", &args)?;
        }
        Ok(())
    }

    /// `doHoppableMenu`: a corpse over a fence.
    pub fn throw_over(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let fence = self.fetch("throwCorpseOver");
        let dir = {
            let north = cx.static_field("IsoFlagType", "HoppableN");
            let north = cx.is(&fence, "hasProperty", &[north])?;
            let (axis, before, after) = if north { ("getY", "S", "N") } else { ("getX", "E", "W") };
            let mine = cx.num(&self.player_obj, axis, &[])?;
            let theirs = cx.num(&fence, axis, &[])?;
            cx.static_field("IsoDirections", if mine < theirs { before } else { after })
        };
        self.add(cx, &self.context, "ThrowCorpseOverFence", &self.player_obj, "onThrowCorpseOverFence", &[fence, dir])?;
        Ok(())
    }

    pub fn put_out_fire(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let args = [self.fetch("firetile"), self.fetch("extinguisher"), self.player_obj.clone()];
        self.add(cx, &self.context, "ExtinguishFire", &self.worldobjects, "onRemoveFire", &args)?;
        Ok(())
    }

    pub fn burn_body(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let petrol = cx.static_field("Fluid", "Petrol");
        let fuel = !cx
            .first_recurse(&self.inventory, move |cx, i| {
                let held = cx.call(i, "getFluidContainer", &[])?;
                Ok(!held.is_nil()
                    && cx.is(&held, "contains", &[petrol.clone()])?
                    && cx.num(&held, "getAmount", &[])? >= 0.099)
            })?
            .is_nil();
        if !fuel {
            return Ok(());
        }
        let tag = cx.item_tag("START_FIRE");
        let fire = cx.is(&self.inventory, "containsTagRecurse", &[tag])?
            || self.has_item(cx, "Lighter")?
            || self.has_item(cx, "Matches")?;
        if fire {
            self.add(cx, &self.context, "Burn_Corpse", &self.worldobjects, "onBurnCorpse", &[self.player(), self.fetch("body")])?;
        }
        Ok(())
    }

    pub fn generator(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let generator = self.fetch("generator");
        let args = [generator.clone(), self.player()];
        let text = cx.text("ContextMenu_Generator")?;
        let (option, sub) = self.folder(cx, &self.context, text)?;
        icon_of_sprite(cx, &option, &generator);
        let on = cx.is(&generator, "isActivated", &[])?;
        let plugged = cx.is(&generator, "isConnected", &[])?;
        let fuel = cx.num(&generator, "getFuelPercentage", &[])?;
        let condition = cx.num(&generator, "getCondition", &[])?;
        self.add(cx, &sub, "GeneratorInfo", &self.worldobjects, "onInfoGenerator", &args)?;
        let skilled = self.knows(cx, "Generator")? || self.perk(cx, "Electricity")? >= 3.0;
        if !on {
            let key = if plugged { "GeneratorUnplug" } else { "GeneratorPlug" };
            let args = [generator.clone(), self.player(), Value::Bool(!plugged)];
            let option = self.add(cx, &sub, key, &self.worldobjects, "onPlugGenerator", &args)?;
            if !plugged && !skilled {
                set_not_available(&option)?;
                let description = cx.text("ContextMenu_GeneratorPlugTT")?;
                set_tool_tip(cx, &option, None, description)?;
            }
        }
        if plugged && (on || (fuel > 0.0 && condition > 0.0)) {
            let key = if on { "Turn_Off" } else { "Turn_On" };
            let args = [Value::Bool(!on), generator.clone(), self.player()];
            self.add(cx, &sub, key, &self.worldobjects, "onActivateGenerator", &args)?;
        }
        if !on && condition < 100.0 {
            let option = self.add(cx, &sub, "GeneratorFix", &self.worldobjects, "onFixGenerator", &args)?;
            if !skilled || !self.has_item(cx, "ElectronicsScrap")? {
                set_not_available(&option)?;
                let key = if skilled { "ContextMenu_GeneratorFixTT" } else { "ContextMenu_GeneratorPlugTT" };
                let description = cx.text(key)?;
                set_tool_tip(cx, &option, None, description)?;
            }
        }
        if !on && fuel < 100.0 {
            cx.part("generator fuel", |cx| {
                let f = cx.func("ISWorldObjectContextMenu.onAddFuelGenerator");
                let args = [self.worldobjects.clone(), Value::Nil, generator.clone(), self.player(), sub.clone()];
                cx.t.call1(&f, &args)?;
                Ok(())
            });
        }
        if !on && !plugged {
            self.add(cx, &sub, "GeneratorTake", &self.worldobjects, "onTakeGenerator", &args)?;
        }
        Ok(())
    }

    pub fn placed_trap(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let trap = self.fetch("trap");
        let item = cx.call(&trap, "getItem", &[])?;
        let name = cx.call(&item, "getName", &[])?;
        let text = cx.text_args("ContextMenu_TrapTake", &[name])?;
        self.add_named(cx, &self.context, text, &self.worldobjects, "onTakeTrap", &[trap, self.player()])?;
        Ok(())
    }

    pub fn padlocks(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let free = self.fetch("padlockThump");
        if !free.is_nil() {
            for (kind, key, on) in [
                ("Padlock", "PutPadlock", "onPutPadlock"),
                ("CombinationPadlock", "PutCombinationPadlock", "onPutDigitalPadlock"),
            ] {
                let lock = cx.call(&self.inventory, "getFirstTypeRecurse", &[Value::str(kind)])?;
                if !lock.is_nil() {
                    let args = [self.player(), free.clone(), lock];
                    self.add(cx, &self.context, key, &self.worldobjects, on, &args)?;
                }
            }
        }
        let locked = self.fetch("padlockedThump");
        if !locked.is_nil() {
            let key = cx.call(&locked, "getKeyId", &[])?;
            if self.has_key(cx, &key)? {
                self.add(cx, &self.context, "RemovePadlock", &self.worldobjects, "onRemovePadlock", &[self.player(), locked])?;
            }
        }
        let coded = self.fetch("digitalPadlockedThump");
        if !coded.is_nil() {
            let args = [self.player(), coded];
            self.add(cx, &self.context, "RemoveCombinationPadlock", &self.worldobjects, "onRemoveDigitalPadlock", &args)?;
        }
        Ok(())
    }

    pub fn plumb(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let object = self.fetch("canBeWaterPiped");
        let name = object_name(cx, &object, "???")?;
        let text = cx.text_args("ContextMenu_PlumbItem", &[name])?;
        let option = self.add_named(cx, &self.context, text, &self.worldobjects, "onPlumbItem", &[self.player(), object])?;
        if self.tool(cx, "PIPE_WRENCH")?.is_nil() && !self.has_item(cx, "PipeWrench")? {
            set_not_available(&option)?;
            let manager = cx.global("getScriptManager", &[])?;
            let wrench = cx.call(&manager, "getItem", &[Value::str("Base.PipeWrench")])?;
            if !wrench.is_nil() {
                let missing = cx.text("ContextMenu_MissingTools")?;
                let name = cx.call(&wrench, "getDisplayName", &[])?;
                let text = format!("{} {}", shown(&missing), shown(&name));
                set_tool_tip(cx, &option, None, Value::str(&text))?;
            }
        }
        Ok(())
    }

    pub fn make_chum(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let square = self.fetch("groundSquare");
        if !square.is_nil() {
            self.add(cx, &self.context, "MakeChum", &self.player_obj, "doCreateChumOptions_makeChum", &[square])?;
        }
        Ok(())
    }

    /// The liquid containers standing in the world.
    pub fn fluid_containers(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let Some(list) = table_at(&self.a.fetch, "fluidcontainer") else { return Ok(()) };
        for (_, object) in list.entries() {
            if object.is_nil() {
                continue;
            }
            cx.part("liquid container", |cx| {
                let held = cx.call(&object, "getFluidContainer", &[])?;
                if held.is_nil() {
                    return Ok(());
                }
                let (_, sub) = self.folder_of(cx, &self.context, &object, "???")?;
                cx.part("water", |cx| self.water_options(cx, &sub, &object));
                if !cx.is(&held, "isInputLocked", &[])? && self.liquids_open(cx, &held)? {
                    for (key, on) in [("Fluid_Show_Info", "onFluidInfo"), ("Fluid_Transfer_Fluids", "onFluidTransfer")] {
                        let text = cx.text(key)?;
                        self.add_named(cx, &sub, text, &self.player(), on, &[held.clone()])?;
                    }
                    if !cx.is(&held, "isEmpty", &[])? {
                        let text = cx.text("Fluid_Empty")?;
                        self.add_named(cx, &sub, text, &self.player(), "onFluidEmpty", &[held])?;
                    }
                }
                self.close_empty(cx, &sub)
            });
        }
        Ok(())
    }

    fn liquids_open(&self, cx: &mut Cx<'_>, held: &Value) -> LuaResult<bool> {
        cx.is(held, "canPlayerEmpty", &[])
    }

    fn close_empty(&self, cx: &mut Cx<'_>, sub: &Value) -> LuaResult<()> {
        if is_empty_menu(cx, sub)? {
            cx.call(&self.context, "removeLastOption", &[])?;
        }
        Ok(())
    }

    /// The sinks, the baths and whatever else gives water.
    pub fn water(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let Some(store) = table_at(&self.a.fetch, "storeWater") else { return Ok(()) };
        let already = table_at(&self.a.fetch, "fluidcontainer");
        for (_, object) in store.entries() {
            if object.is_nil() || contains_value(already.as_ref(), &object) {
                continue;
            }
            cx.part("water", |cx| {
                let name = cx.text("ContextMenu_NaturalWaterSource")?;
                let (_, sub) = self.folder_of(cx, &self.context, &object, &shown(&name))?;
                self.water_options(cx, &sub, &object)?;
                self.close_empty(cx, &sub)
            });
        }
        Ok(())
    }

    fn water_options(&self, cx: &mut Cx<'_>, sub: &Value, source: &Value) -> LuaResult<()> {
        if cx.num(source, "getFluidAmount", &[])? <= 0.0 || self.in_vehicle(cx)? {
            return Ok(());
        }
        if !instance_of(source, "IsoWorldInventoryObject") && !self.gives_water(cx, source)? {
            return Ok(());
        }
        let tainted = cx.is(source, "isTaintedWater", &[])?;
        let warning = if tainted { Some(cx.text("Tooltip_item_TaintedWater")?) } else { None };
        let warn = |cx: &mut Cx<'_>, option: &Value| -> LuaResult<()> {
            let Some(w) = &warning else { return Ok(()) };
            set_tool_tip(cx, option, None, Value::str(&format!("<RGB:1,0.5,0.5> {}", shown(w))))
        };
        let option = self.add(cx, sub, "Drink", &self.worldobjects, "onDrink", &[source.clone(), self.player()])?;
        warn(cx, &option)?;
        cx.part("fill", |cx| self.fill(cx, sub, source));
        cx.part("wash", |cx| self.wash(cx, sub, source));
        Ok(())
    }

    /// Only water is drunk or taken from these options.
    fn gives_water(&self, cx: &mut Cx<'_>, source: &Value) -> LuaResult<bool> {
        let held = cx.call(source, "getFluidContainer", &[])?;
        if held.is_nil() {
            return Ok(true);
        }
        cx.is(&held, "isWaterSource", &[])
    }

    fn fill(&self, cx: &mut Cx<'_>, sub: &Value, source: &Value) -> LuaResult<()> {
        let items = self.items(cx, |cx, i| {
            let held = cx.call(i, "getFluidContainer", &[])?;
            if held.is_nil() || cx.is(&held, "isFull", &[])? || cx.is(&held, "isInputLocked", &[])? {
                return Ok(false);
            }
            Ok(cx.is(i, "canStoreWater", &[])? && (cx.is(&held, "isEmpty", &[])? || cx.is(&held, "isWaterSource", &[])?))
        })?;
        if items.is_empty() {
            return Ok(());
        }
        let text = cx.text("ContextMenu_Fill")?;
        let (_, menu) = self.folder(cx, sub, text)?;
        let all = TableRef::new();
        for item in &items {
            append(&all, item.clone());
        }
        if items.len() > 1 {
            let args = [source.clone(), Value::Table(all), Value::Nil, self.player()];
            self.add(cx, &menu, "FillAll", &self.worldobjects, "onTakeWater", &args)?;
        }
        for item in items {
            let name = cx.call(&item, "getName", &[])?;
            let args = [source.clone(), Value::Nil, item.clone(), self.player()];
            let option = self.add_named(cx, &menu, name, &self.worldobjects, "onTakeWater", &args)?;
            option.as_table().ok_or_else(null_pointer)?.set_str("itemForTexture", item);
        }
        Ok(())
    }

    fn wash(&self, cx: &mut Cx<'_>, sub: &Value, source: &Value) -> LuaResult<()> {
        let cleaner = cx.static_field("Fluid", "CleaningLiquid");
        let is_soap = move |cx: &mut Cx<'_>, i: &Value| -> LuaResult<bool> {
            if cx.call(i, "getType", &[])?.as_str() == Some("Soap2") {
                return Ok(true);
            }
            let held = cx.call(i, "getFluidContainer", &[])?;
            Ok(!held.is_nil() && cx.is(&held, "contains", &[cleaner.clone()])?)
        };
        let soap = crate::bind_java_util::list_value(self.items(cx, is_soap)?);
        // Clothes by what they are; every one of them stained or dirty.
        let dirty = self.items(cx, |cx, i| {
            let (clothes, bag) = (instance_of(i, "Clothing"), instance_of(i, "InventoryContainer"));
            if !clothes && !bag && !instance_of(i, "HandWeapon") {
                return Ok(false);
            }
            if cx.num(i, "getBloodLevel", &[])? > 0.0 {
                return Ok(true);
            }
            Ok(clothes && cx.num(i, "getDirtiness", &[])? > 0.0)
        })?;
        let visual = cx.call(&self.player_obj, "getHumanVisual", &[])?;
        let myself = !visual.is_nil() && {
            let max = cx.static_field("BloodBodyPartType", "MAX");
            let n = cx.num(&max, "index", &[])? as i32;
            let mut stained = false;
            for i in 0..n {
                let part = cx.static_call("BloodBodyPartType", "FromIndex", &[Value::Num(f64::from(i))])?;
                if cx.num(&visual, "getBlood", &[part.clone()])? + cx.num(&visual, "getDirt", &[part])? > 0.0 {
                    stained = true;
                    break;
                }
            }
            stained
        };
        if dirty.is_empty() && !myself {
            return Ok(());
        }
        let text = cx.text("ContextMenu_Wash")?;
        let (_, menu) = self.folder(cx, sub, text)?;
        if myself {
            let args = [source.clone(), soap.clone()];
            self.add(cx, &menu, "Yourself", &self.player_obj, "onWashYourself", &args)?;
        }
        for (class, key) in [
            ("Clothing", "WashAllClothing"),
            ("InventoryContainer", "WashAllContainer"),
            ("HandWeapon", "WashAllWeapon"),
        ] {
            let group = TableRef::new();
            for item in dirty.iter().filter(|i| instance_of(i, class)) {
                append(&group, item.clone());
            }
            if group.len() > 1 {
                let args = [source.clone(), soap.clone(), Value::Table(group), Value::Nil];
                self.add(cx, &menu, key, &self.player_obj, "onWashClothing", &args)?;
            }
        }
        for item in dirty {
            let name = cx.call(&item, "getDisplayName", &[])?;
            let text = cx.text_args("ContextMenu_WashClothing", &[name])?;
            let args = [source.clone(), soap.clone(), Value::Nil, item.clone()];
            let option = self.add_named(cx, &menu, text, &self.player_obj, "onWashClothing", &args)?;
            option.as_table().ok_or_else(null_pointer)?.set_str("itemForTexture", item.clone());
            let water = cx.static_call("ISWashClothing", "GetRequiredWater", &[item])?.as_num().unwrap_or(0.0);
            if cx.num(source, "getFluidAmount", &[])? < water {
                set_not_available(&option)?;
            }
        }
        Ok(())
    }

    /// What pours into a rain collector or a container on the ground.
    pub fn pour_into(&self, cx: &mut Cx<'_>, target: &Value) -> LuaResult<()> {
        let into = target.clone();
        let items = self.items(cx, move |cx, i| {
            let held = cx.call(i, "getFluidContainer", &[])?;
            if held.is_nil() || cx.is(&held, "isEmpty", &[])? || !cx.is(i, "canStoreWater", &[])? {
                return Ok(false);
            }
            cx.is(&into, "canTransferFluidFrom", &[held])
        })?;
        if items.is_empty() {
            return Ok(());
        }
        let text = cx.text("ContextMenu_AddFluidFromItem")?;
        let (_, menu) = self.folder(cx, &self.context, text)?;
        for item in items {
            let name = cx.call(&item, "getName", &[])?;
            let args = [target.clone(), item.clone(), self.player_obj.clone()];
            let option = self.add_named(cx, &menu, name, &self.worldobjects, "onAddFluidFromItem", &args)?;
            option.as_table().ok_or_else(null_pointer)?.set_str("itemForTexture", item);
        }
        Ok(())
    }

    /// Washing machines and dryers: on and off.
    pub fn machine(&self, cx: &mut Cx<'_>, key: &str, on: &str) -> LuaResult<()> {
        let object = self.fetch(key);
        let container = cx.call(&object, "getContainer", &[])?;
        if container.is_nil() {
            return Ok(());
        }
        let (_, sub) = self.folder_of(cx, &self.context, &object, "???")?;
        let running = cx.is(&object, "isActivated", &[])?;
        let text = if running { "Turn_Off" } else { "Turn_On" };
        let option = self.add(cx, &sub, text, &self.worldobjects, on, &[object.clone(), self.player()])?;
        let why = if !cx.is(&container, "isPowered", &[])? {
            "IGUI_RadioRequiresPowerNearby"
        } else if key == "clothingWasher" && cx.num(&object, "getFluidAmount", &[])? <= 0.0 {
            "IGUI_RequiresWaterSupply"
        } else {
            return Ok(());
        };
        set_not_available(&option)?;
        let description = cx.text(why)?;
        set_tool_tip(cx, &option, None, description)
    }

    pub fn stove(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let stove = self.fetch("stove");
        let container = cx.call(&stove, "getContainer", &[])?;
        if container.is_nil() || self.in_vehicle(cx)? {
            return Ok(());
        }
        let (_, sub) = self.folder_of(cx, &self.context, &stove, "???")?;
        let args = [stove.clone(), self.player()];
        let powered = cx.is(&container, "isPowered", &[])?;
        let key = if cx.is(&stove, "Activated", &[])? { "Turn_Off" } else { "Turn_On" };
        let on = [(key, "onToggleStove"), ("StoveSetting", if cx.is(&stove, "isMicrowave", &[])? {
            "onMicrowaveSetting"
        } else {
            "onStoveSetting"
        })];
        for (key, callback) in on {
            let option = self.add(cx, &sub, key, &self.worldobjects, callback, &args)?;
            if !powered {
                set_not_available(&option)?;
                let description = cx.text("IGUI_RadioRequiresPowerNearby")?;
                set_tool_tip(cx, &option, None, description)?;
            }
        }
        Ok(())
    }

    pub fn other_player(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let other = self.fetch("clickedPlayer");
        if instance_of(&other, "IsoAnimal") {
            return Ok(());
        }
        let args = [self.player_obj.clone(), other.clone()];
        if cx.is(&other, "isAsleep", &[])? {
            let name = cx.call(&other, "getDisplayName", &[])?;
            let text = cx.text_args("ContextMenu_Wake_Other", &[name])?;
            self.add_named(cx, &self.context, text, &self.worldobjects, "onWakeOther", &args)?;
        }
        self.add(cx, &self.context, "Medical_Check", &self.worldobjects, "onMedicalCheck", &args)?;
        if cx.global("isClient", &[])?.truthy() {
            let name = cx.call(&other, "getDisplayName", &[])?;
            let text = cx.text_args("ContextMenu_Trade", &[name])?;
            self.add_named(cx, &self.context, text, &self.worldobjects, "onTrade", &args)?;
        }
        Ok(())
    }

    /// Digging graves and taking sand, gravel, dirt or clay.
    pub fn shovel(&self, cx: &mut Cx<'_>, shovel: &Value) -> LuaResult<()> {
        let text = cx.text("ContextMenu_Shovel")?;
        let (option, sub) = self.folder(cx, &self.context, text)?;
        cx.part("shovel icon", |cx| {
            let tex = cx.call(shovel, "getTex", &[])?;
            option.as_table().ok_or_else(null_pointer)?.set_str("iconTexture", tex);
            Ok(())
        });
        self.add(cx, &sub, "DigGraves", &self.worldobjects, "onDigGraves", &[self.player(), shovel.clone()])?;
        cx.part("take ground", |cx| {
            let square = self.fetch("clickedSquare");
            if square.is_nil() {
                return Ok(());
            }
            let found = cx.static_call("ISShovelGroundCursor", "GetDirtGravelSand", &[square])?;
            let Some(kind) = found.as_str().map(str::to_owned) else { return Ok(()) };
            let counts = cx.static_call("ISShovelGroundCursor", "GetEmptyItemCounts", &[self.player_obj.clone()])?;
            let bags = counts.as_table().map_or(0.0, |t| {
                t.get_str(&kind).as_num().unwrap_or(0.0) + t.get_str("empty").as_num().unwrap_or(0.0)
            });
            let key = match kind.as_str() {
                "sand" => "ContextMenu_Take_some_sands",
                "gravel" => "ContextMenu_Take_some_gravel",
                "clay" => "ContextMenu_Take_some_clay",
                _ => "ContextMenu_Take_some_dirt",
            };
            let text = cx.text(key)?;
            let take = pz_kahlua::NativeFunction::new("takeGround", move |c| {
                let (player, kind) = (c.arg(0), c.arg(1));
                let mut cx = Cx { t: c.thread };
                let class = cx.t.globals().rawget(&Value::str("ISShovelGroundCursor"));
                let cursor = cx.call(&class, "new", &[Value::str(""), Value::str(""), player.clone(), kind])?;
                let cell = cx.global("getCell", &[])?;
                let number = cx.call(&player, "getPlayerNum", &[])?;
                cx.call(&cell, "setDrag", &[cursor, number])?;
                Ok(0)
            });
            let option =
                cx.option(&sub, "addGetUpOption", text, self.player_obj.clone(), Value::Native(take), &[Value::str(&kind)])?;
            if bags <= 0.0 {
                set_not_available(&option)?;
                let description = cx.text("ContextMenu_EmptySandbagRequired")?;
                set_tool_tip(cx, &option, None, description)?;
            }
            Ok(())
        });
        Ok(())
    }

    /// Burying a corpse in an open grave and filling it.
    pub fn grave(&self, cx: &mut Cx<'_>, shovel: &Value) -> LuaResult<()> {
        let grave = self.fetch("graves");
        let data = cx.call(&grave, "getModData", &[])?;
        let data = data.as_table().ok_or_else(null_pointer)?;
        if data.get_str("filled").truthy() {
            return Ok(());
        }
        let corpses = data.get_str("corpses").as_num().unwrap_or(0.0);
        let number = Value::Num(corpses);
        let held = cx.call(&self.player_obj, "getPrimaryHandItem", &[])?;
        let holds = {
            let tag = cx.item_tag("ANIMAL_CORPSE");
            !held.is_nil() && cx.is(&held, "hasTag", &[tag])?
        };
        if corpses < 5.0 && (holds || cx.is(&self.player_obj, "isDraggingCorpse", &[])?) {
            let text = cx.text_args("ContextMenu_BuryCorpse", &[number.clone()])?;
            self.add_named(cx, &self.context, text, &grave, "onBuryCorpse", &[self.player(), held])?;
        }
        if !shovel.is_nil() {
            let text = cx.text_args("ContextMenu_FillGrave", &[number])?;
            self.add_named(cx, &self.context, text, &grave, "onFillGrave", &[self.player(), shovel.clone()])?;
        }
        Ok(())
    }

    /// The options that the script of a world object declares
    /// (`component ContextMenuConfig`).
    pub fn scripted(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let object = self.fetch("entityContext");
        for entry in super::scripted::entries_of(&object)? {
            let text = cx.text(&format!("ContextMenu_{}", entry.menu()))?;
            let value = entry.value();
            if entry.function().is_some() {
                let args = [object.clone(), self.player_obj.clone(), value];
                let option = self.add_named(cx, &self.context, text, &self.context, "onCustomFunction", &args)?;
                if let Some(icon) = entry.icon() {
                    set_icon(cx, &option, icon);
                }
            } else if let Some(path) = entry.submenu() {
                let option = cx.option(&self.context, "addOption", text, Value::Nil, Value::Nil, &[])?;
                if let Some(icon) = entry.icon() {
                    set_icon(cx, &option, icon);
                }
                let param = TableRef::new();
                param.set_str("option", option);
                param.set_str("entity", object.clone());
                param.set_str("playerObj", self.player_obj.clone());
                param.set_str("extraParam", entry.extra());
                let f = cx.func(path);
                cx.t.call1(&f, &[self.context.clone(), Value::Table(param)])?;
            }
        }
        Ok(())
    }

    /// The radio among the things lying near the click.
    pub fn radio_on_ground(&self, cx: &mut Cx<'_>, object: &Value) -> LuaResult<()> {
        let item = cx.call(object, "getItem", &[])?;
        let name = cx.call(&item, "getName", &[])?;
        let (option, sub) = self.folder(cx, &self.context, name)?;
        option.as_table().ok_or_else(null_pointer)?.set_str("itemForTexture", item);
        let text = cx.text("IGUI_DeviceOptions")?;
        self.add_named(cx, &sub, text, &self.player_obj, "activateRadio", &[object.clone()])?;
        Ok(())
    }

    /// Picking up what lies on the ground near the click, and the corpse.
    pub fn grab(&self, cx: &mut Cx<'_>, items: &TableRef, body: bool) -> LuaResult<()> {
        let text = cx.text("ContextMenu_Grab")?;
        let (_, sub) = self.folder(cx, &self.context, text)?;
        // One option for each name, in the order the click found them.
        let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
        for (_, object) in items.entries() {
            let item = cx.call(&object, "getItem", &[])?;
            if item.is_nil() {
                continue;
            }
            let name = shown(&cx.call(&item, "getName", &[])?);
            match groups.iter_mut().find(|(n, _)| *n == name) {
                Some((_, group)) => group.push(object),
                None => groups.push((name, vec![object])),
            }
        }
        for (name, group) in groups {
            cx.part("grab", |cx| {
                let first = group[0].clone();
                let item = cx.call(&first, "getItem", &[])?;
                if let [one] = group.as_slice() {
                    let args = [one.clone(), self.player()];
                    let option = self.add_named(cx, &sub, Value::str(&name), &self.worldobjects, "onGrabWItem", &args)?;
                    option.as_table().ok_or_else(null_pointer)?.set_str("itemForTexture", item);
                    let f = cx.func("ISWorldObjectContextMenu.initWorldItemHighlightOption");
                    cx.t.call1(&f, &[option, one.clone()])?;
                    return Ok(());
                }
                let all = TableRef::new();
                for object in &group {
                    append(&all, object.clone());
                }
                let title = format!("{name} ({})", group.len());
                let (option, menu) = self.folder(cx, &sub, Value::str(&title))?;
                let t = option.as_table().ok_or_else(null_pointer)?.clone();
                t.set_str("itemForTexture", item);
                let params = TableRef::new();
                append(&params, Value::Table(all.clone()));
                t.set_str("onHighlightParams", Value::Table(params));
                t.set_str("onHighlight", cx.func("ISWorldObjectContextMenu.handleGrabWorldItem_onHighlightMultiple"));
                self.add(cx, &menu, "Grab_one", &self.worldobjects, "onGrabWItem", &[first, self.player()])?;
                if group.len() > 2 {
                    let args = [Value::Table(all.clone()), self.player()];
                    self.add(cx, &menu, "Grab_half", &self.worldobjects, "onGrabHalfWItems", &args)?;
                }
                self.add(cx, &menu, "Grab_all", &self.worldobjects, "onGrabAllWItems", &[Value::Table(all), self.player()])?;
                Ok(())
            });
        }
        if body {
            cx.part("grab corpse", |cx| {
                let f = cx.func("ISWorldObjectContextMenu.handleGrabCorpseSubmenu");
                cx.t.call1(&f, &[self.player_obj.clone(), self.worldobjects.clone(), sub.clone()])?;
                Ok(())
            });
        }
        self.close_empty(cx, &sub)
    }

    /// Fishing nets, and bait for the water.
    pub fn fishing_net(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let net = cx.call(&self.inventory, "getFirstTypeRecurse", &[Value::str("FishingNet")])?;
        if !net.is_nil() {
            self.add(cx, &self.context, "Place_Fishing_Net", &self.worldobjects, "onFishingNet", &[self.player_obj.clone(), net])?;
        }
        Ok(())
    }

    fn chum(&self, cx: &mut Cx<'_>) -> LuaResult<Vec<Value>> {
        self.items(cx, |cx, i| {
            Ok(cx.call(i, "getType", &[])?.as_str().is_some_and(|t| t == "Chum" || t == "ChumBase"))
        })
    }

    pub fn placed_net(&self, cx: &mut Cx<'_>) -> LuaResult<()> {
        let net = self.fetch("trapFish");
        let text = cx.text("ContextMenu_FishingNet")?;
        let (_, sub) = self.folder(cx, &self.context, text)?;
        let square = cx.call(&net, "getSquare", &[])?;
        let data = cx.call(&square, "getModData", &[])?;
        let time = cx.global("getGameTime", &[])?;
        let now = cx.call(&time, "getCalender", &[])?;
        let now = cx.num(&now, "getTimeInMillis", &[])?;
        let placed = data.as_table().and_then(|t| t.get_str("fishingNetTS").as_num());
        let hours = placed.map_or(0.0, |at| ((now - at) / 3_600_000.0).floor());
        if hours > 0.0 {
            let args = [self.player_obj.clone(), net.clone(), Value::Num(hours)];
            self.add(cx, &sub, "Check_Trap", &self.worldobjects, "onCheckFishingNet", &args)?;
        }
        for bait in self.chum(cx)?.into_iter().take(1) {
            let args = [self.player_obj.clone(), net.clone(), bait];
            self.add(cx, &sub, "Add_Bait", &self.worldobjects, "onAddBaitToFishingNet", &args)?;
        }
        self.add(cx, &sub, "Remove_Trap", &self.worldobjects, "onRemoveFishingNet", &[self.player_obj.clone(), net])?;
        Ok(())
    }

    pub fn bait_water(&self, cx: &mut Cx<'_>, square: &Value) -> LuaResult<()> {
        let chum = self.chum(cx)?;
        if chum.is_empty() || !joypad_state(cx, self.a.player).is_nil() {
            return Ok(());
        }
        let text = cx.text("ContextMenu_AddChum")?;
        let (_, sub) = self.folder(cx, &self.context, text)?;
        for item in chum {
            let name = cx.call(&item, "getName", &[])?;
            let args = [item.clone(), square.clone()];
            let option = self.add_named(cx, &sub, name, &self.player_obj, "onAddBaitToWater", &args)?;
            option.as_table().ok_or_else(null_pointer)?.set_str("itemForTexture", item);
        }
        Ok(())
    }
}

/// The name shown for a piece of furniture, `fallback` when it has none.
fn object_name(cx: &mut Cx<'_>, object: &Value, fallback: &str) -> LuaResult<Value> {
    if instance_of(object, "IsoWorldInventoryObject") {
        let item = cx.call(object, "getItem", &[])?;
        return cx.call(&item, "getName", &[]);
    }
    if !cx.call(object, "getSprite", &[])?.is_nil() {
        let f = cx.func("ISWorldObjectContextMenu.getMoveableDisplayName");
        let name = cx.t.call1(&f, &[object.clone()])?;
        if name.as_str().is_some_and(|n| !n.is_empty()) {
            return Ok(name);
        }
    }
    Ok(Value::str(fallback))
}

/// The picture of the object beside its option; none is not a failure.
fn icon_of_sprite(cx: &mut Cx<'_>, option: &Value, object: &Value) {
    cx.part("option icon", |cx| {
        let name = cx.call(object, "getSpriteName", &[])?;
        if name.is_nil() {
            return Ok(());
        }
        let texture = cx.static_call("Texture", "trygetTexture", &[name])?;
        if instance_of(&texture, "Texture") {
            let icon = cx.call(&texture, "splitIcon", &[])?;
            option.as_table().ok_or_else(null_pointer)?.set_str("iconTexture", icon);
        }
        Ok(())
    });
}

fn set_icon(cx: &mut Cx<'_>, option: &Value, name: &str) {
    cx.part("option icon", |cx| {
        let texture = cx.global("getTexture", &[Value::str(name.trim_end_matches(".png"))])?;
        if !texture.is_nil() {
            option.as_table().ok_or_else(null_pointer)?.set_str("iconTexture", texture);
        }
        Ok(())
    });
}

fn java_list(cx: &mut Cx<'_>, list: &Value) -> LuaResult<Vec<Value>> {
    let n = cx.num(list, "size", &[])? as i64;
    (0..n).map(|i| cx.call(list, "get", &[Value::Num(i as f64)])).collect()
}

fn shown(v: &Value) -> String {
    pz_kahlua::exec::java_value_of(v).to_string()
}
