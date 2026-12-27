//! The engine singletons the character simulation reads
//! (`GameTime.instance`, `SandboxOptions.instance`, `ZomboidGlobals`,
//! `GameServer.server`/`GameClient.client`, `Core.debug`/`Core.gameMode`,
//! `LuaEventManager`/`LuaHookManager`, `Translator`), behind [`SimContext`],
//! and the per-character world inputs ([`CharacterEnvironment`]) that come
//! from systems not ported yet (squares, buildings, sounds).
//!
//! Every default is the value the original has in a fresh single-player
//! game at normal speed with default sandbox options; nothing else is
//! assumed.

use std::cell::Ref;
use std::rc::Rc;

use pz_core::weather::{AirTemperatureQuery, ClimateManager, HeatSource};
use pz_scripts::registry::RegistryKey;

use crate::skills::PerkRef;

/// `WorldSoundManager.instance.addSound(source, x, y, z, radius, volume,
/// stressHumans, zombieIgnoreDist, stressMod)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldSoundRequest<S = i32> {
    /// The source character or object, or `None` for `null`.
    pub source: Option<S>,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub radius: i32,
    pub volume: i32,
    pub stress_humans: bool,
    pub zombie_ignore_dist: f32,
    pub stress_mod: f32,
}

impl<S> WorldSoundRequest<S> {
    /// Resolve the simulation's character ID to the live sound owner's identity.
    pub fn with_source<T>(self, source: Option<T>) -> WorldSoundRequest<T> {
        WorldSoundRequest { source, x: self.x, y: self.y, z: self.z,
            radius: self.radius, volume: self.volume, stress_humans: self.stress_humans,
            zombie_ignore_dist: self.zombie_ignore_dist, stress_mod: self.stress_mod }
    }
}

/// `ZomboidGlobals`' statics. All of them except the ones its static
/// initializer sets come from the Lua table `ZomboidGlobals`
/// (`ZomboidGlobals.Load`), so they default to 0 until loaded.
#[derive(Clone, Debug, PartialEq)]
pub struct ZomboidGlobals {
    pub running_endurance_reduce: f64,
    pub sprinting_endurance_reduce: f64,
    /// `imobileEnduranceReduce` (Lua `ImobileEnduranceIncrease`).
    pub imobile_endurance_reduce: f64,
    /// Static initializer: 5.0.
    pub sitting_endurance_multiplier: f64,
    pub thirst_increase: f64,
    pub thirst_sleeping_increase: f64,
    pub thirst_level_to_auto_drink: f64,
    pub thirst_level_reduction_on_auto_drink: f64,
    pub hunger_increase: f64,
    pub hunger_increase_when_well_fed: f64,
    pub hunger_increase_while_asleep: f64,
    pub hunger_increase_when_exercise: f64,
    pub fatigue_increase: f64,
    /// `stressReduction` (Lua `StressDecrease`).
    pub stress_reduction: f64,
    pub boredom_increase_rate: f64,
    pub boredom_decrease_rate: f64,
    pub unhappiness_increase: f64,
    pub stress_from_sounds_multiplier: f64,
    pub stress_from_bite_or_scratch: f64,
    pub stress_from_hemophobic: f64,
    pub stress_from_discomfort: f64,
    pub anger_decrease: f64,
    pub sleep_fatigue_reduction: f64,
    pub wetness_increase: f64,
    pub wetness_decrease: f64,
    pub catch_a_cold_increase_rate: f64,
    pub catch_a_cold_decrease_rate: f64,
    pub poison_level_decrease: f64,
    pub poison_health_reduction: f64,
    pub food_sickness_decrease: f64,
    pub idle_increase_rate: f64,
    pub idle_decrease_rate: f64,
    pub vehicle_discomfort_when_over_encumbered: f64,
    pub equipped_or_worn_encumbrance_multiplier: f64,
    pub corpse_sickness_filter_drain_multiplier: f64,
    /// Static initializer: 25.0.
    pub basic_mask_defense: f32,
    /// Static initializer: 85.0.
    pub improvised_gas_mask_defense: f32,
    /// Static initializer: 100.0.
    pub standard_gas_mask_defense: f32,
}

impl Default for ZomboidGlobals {
    fn default() -> Self {
        Self::INITIAL
    }
}

impl ZomboidGlobals {
    /// The values before `ZomboidGlobals.Load`.
    pub const INITIAL: ZomboidGlobals = ZomboidGlobals {
        running_endurance_reduce: 0.0,
        sprinting_endurance_reduce: 0.0,
        imobile_endurance_reduce: 0.0,
        sitting_endurance_multiplier: 5.0,
        thirst_increase: 0.0,
        thirst_sleeping_increase: 0.0,
        thirst_level_to_auto_drink: 0.0,
        thirst_level_reduction_on_auto_drink: 0.0,
        hunger_increase: 0.0,
        hunger_increase_when_well_fed: 0.0,
        hunger_increase_while_asleep: 0.0,
        hunger_increase_when_exercise: 0.0,
        fatigue_increase: 0.0,
        stress_reduction: 0.0,
        boredom_increase_rate: 0.0,
        boredom_decrease_rate: 0.0,
        unhappiness_increase: 0.0,
        stress_from_sounds_multiplier: 0.0,
        stress_from_bite_or_scratch: 0.0,
        stress_from_hemophobic: 0.0,
        stress_from_discomfort: 0.0,
        anger_decrease: 0.0,
        sleep_fatigue_reduction: 0.0,
        wetness_increase: 0.0,
        wetness_decrease: 0.0,
        catch_a_cold_increase_rate: 0.0,
        catch_a_cold_decrease_rate: 0.0,
        poison_level_decrease: 0.0,
        poison_health_reduction: 0.0,
        food_sickness_decrease: 0.0,
        idle_increase_rate: 0.0,
        idle_decrease_rate: 0.0,
        vehicle_discomfort_when_over_encumbered: 0.0,
        equipped_or_worn_encumbrance_multiplier: 0.0,
        corpse_sickness_filter_drain_multiplier: 0.0,
        basic_mask_defense: 25.0,
        improvised_gas_mask_defense: 85.0,
        standard_gas_mask_defense: 100.0,
    };
}

/// `HaloTextHelper` calls the simulation makes.
#[derive(Clone, Debug, PartialEq)]
pub enum HaloText {
    /// `addGoodText(player, text, "[br/]")`.
    Good(String),
    /// `addTextWithArrow(player, text, "[br/]", true, getGoodColor())`.
    GoodWithArrowUp(String),
}

/// Side effects the original performs through other singletons, in the
/// order it performs them.
#[derive(Clone, Debug)]
pub enum SimEvent {
    /// `LuaEventManager.triggerEvent("LevelPerk", chr, perk, level, increased)`.
    LevelPerk { perk: PerkRef, level: i32, increased: bool },
    /// `LuaEventManager.triggerEvent("LogLevelPerk", chr, perk, level, false)`
    /// (`XP.load`).
    LogLevelPerk { perk: PerkRef, level: i32 },
    /// `LuaEventManager.triggerEventGarbage("AddXP", chr, perk, amount)`.
    AddXp { perk: PerkRef, amount: f32 },
    /// `IsoPlayer.playGainExperienceLevelSound` (or, on a server,
    /// `sendObjectChange(PLAY_GAIN_EXPERIENCE_LEVEL_SOUND)`).
    GainExperienceLevelSound,
    /// `IsoPlayer.playerVoiceSound(name)`.
    PlayerVoiceSound(&'static str),
    /// `MoodlesUI.getInstance().wiggle(type)`.
    MoodleWiggle(Rc<RegistryKey>),
    /// `HaloTextHelper`.
    Halo(HaloText),
    /// `GameClient.sendPerks(player)`.
    SendPerks,
    /// `StopAllActionQueue()`.
    StopAllActionQueue,
    /// `LuaEventManager.triggerEvent("OnClothingUpdated", chr)`.
    ClothingUpdated,
    /// `LuaEventManager.triggerEvent("OnPlayerGetDamage", chr, kind, amount)`
    /// (`INFECTION` with the `Integer` 110 is `110.0` here).
    PlayerGetDamage { kind: &'static str, amount: f32 },
    /// `getCurrentSquare().getChunk().addBloodSplat(x, y, z, type)` from
    /// `splatBloodFloor()`/`splatBloodFloorBig()` (the draws are made by
    /// [`super::GameCharacter::splat_blood_floor`]).
    AddBloodSplat { kind: i32 },
    /// `addBlood(BloodBodyPartType.FromIndex(part), scratched, bitten,
    /// allLayers)`.
    AddBlood { part: i32, scratched: bool, bitten: bool, all_layers: bool },
    /// `addHole(BloodBodyPartType.FromIndex(part))` /
    /// `addHole(part, true)`: the worn items already have the hole
    /// (`CharacterItems::add_hole`); the human visual's is the renderer's.
    AddHole { part: i32, all_layers: bool },
    /// `addHoleFromZombieAttacks(BloodBodyPartType.FromIndex(part),
    /// scratchOrBite)`, already applied to the worn items.
    AddHoleFromZombieAttacks { part: i32, scratch_or_bite: bool },
    /// `playSound(name)` / `getEmitter().playSoundImpl(name, null)`.
    PlaySound(String),
    /// A gameplay noise emitted by a native object interaction.
    InteractionNoise(WorldSoundRequest),
    /// SoundManager.PlayWorldSound on a retained square position.
    PositionedSound { name: String, square: (i32, i32, i32) },
    /// `getEmitter().stopOrTriggerSoundByName(name)`.
    StopSound(&'static str),
    /// `LuaEventManager.triggerEvent("OnZombieDead", zombie)`.
    ZombieDead,
    /// `getEmitter().playSound(name)` (the emitter's own path; the
    /// headless original's dummy emitter draws `Rand.Next(Integer.MAX_VALUE)`
    /// for the sound id).
    EmitterPlaySound(String),
    /// `getEmitter().playSoundImpl(name, null)` then
    /// `setParameterValueByName(instance, parameter, value)` (the climb
    /// states' fence, trip and window sounds); `movement_speed` also sets
    /// the player's `ParameterCharacterMovementSpeed` on the instance. The
    /// headless original's dummy emitter draws `Rand.Next(Long.MAX_VALUE)`
    /// for the instance.
    ObstacleSound { name: String, parameter: &'static str, value: f32, movement_speed: bool },
    /// `playWeaponHitArmourSound(part, bullet)`.
    WeaponHitArmourSound { part: i32, bullet: bool },
    /// `WorldSoundManager.instance.addSound(chr, x, y, z, radius, volume,
    /// false)` (with `stressAnimals = false`), from a sneeze or cough.
    SneezeCoughSound { radius: i32, volume: i32 },
    /// `GameServer.sendSneezingCoughing(player, sneezingCoughing, var)`.
    SendSneezingCoughing { sneezing_coughing: i32, var: i32 },
    /// `LuaManager.caller.pcallvoid(thread, OnEat function, pill, chr)`.
    CallOnEat(String),
    /// `getNetworkCharacterAI().syncDamage()` / `syncVisuals()` on a server.
    SyncDamage,
    /// `LuaEventManager.triggerEvent("OnAIStateChange", chr, current,
    /// previous)`.
    AiStateChange {
        current: Option<crate::character::state::StateId>,
        previous: Option<crate::character::state::StateId>,
    },
    /// `DoFootstepSound(type)`.
    Footstep(String),
    /// HumanFootstepsCombined on the player's dedicated footstep emitter.
    PlayerFootstep,
    /// A footstep alerts nearby zombies without a network send.
    FootstepNoise(WorldSoundRequest),
    /// `IsoPlayer.playerVoiceSound(name)` with a name from data.
    PlayerVoiceSoundNamed(String),
    /// `Kill(killer)` from the `KilledByAttacker` animation event (the
    /// killer by id).
    Kill { attacker: Option<i32> },
    /// `onKilled(killer, weapon, isGory)` (the subclass reaction, run by
    /// the owner of the corpse code) for the character `victim`.
    Killed { attacker: Option<i32>, victim: i32 },
    /// `LuaEventManager.triggerEvent("OnWeaponHitCharacter", wielder,
    /// target, weapon, damageSplit)` (characters by id).
    WeaponHitCharacter { wielder: i32, target: i32, damage: f32 },
    /// `addWorldSoundUnlessInvisible(radius, volume, false)`.
    WorldSound { radius: i32, volume: i32 },
    /// `splatBlood(amount, speed)`.
    SplatBlood { amount: i32, speed: f32 },
    /// `die()` after `Kill`: the corpse (`becomeCorpse`).
    Die,
    /// `getCharacterActions().get(0).forceStop()`.
    ForceStopAction,
    /// `LuaEventManager.triggerEvent("OnWeaponSwing", chr, weapon)`.
    WeaponSwing,
    /// `LuaEventManager.triggerEvent("OnWeaponSwingHitPoint", chr, weapon)`.
    WeaponSwingHitPoint,
    /// `LuaEventManager.triggerEvent("OnWeaponHitXp", chr, weapon, target,
    /// damageSplit, 1)` (the target by id).
    WeaponHitXp { target: i32, damage: f32 },
    /// `LuaEventManager.triggerEvent("OnPlayerAttackFinished", chr, weapon)`.
    PlayerAttackFinished,
    /// The weapon's swing sound for a sound id (`getSoundByID`, else
    /// `getSwingSound`).
    SwingSound(String),
    /// An error the original would log (`DebugType.printException`).
    Error(String),
    // ---- ranged combat (characters by id) ----
    /// `chr.addBlood(BloodBodyPartType.FromIndex(part), scratched, bitten,
    /// allLayers)` on a character other than the one updating.
    CharacterAddBlood { chr: i32, part: i32, scratched: bool, bitten: bool, all_layers: bool },
    /// `chr.splatBlood(dist, alpha)` (the square's blood splats).
    CharacterSplatBlood { chr: i32, dist: i32, alpha: f32 },
    /// `chr.splatBloodFloorBig()`.
    CharacterSplatBloodFloorBig { chr: i32 },
    /// `chr.playBloodSplatterSound()`.
    BloodSplatterSound { chr: i32 },
    /// `new IsoZombieGiblets(type, cell, x, y, z, velX, velY)` (`eye`:
    /// `GibletType.Eye`, else `A`): the giblet's own draws are made (`vel`
    /// includes them; `invisible` is its `Rand.Next(3) != 0`).
    Giblet { x: f32, y: f32, z: f32, vel_x: f32, vel_y: f32, invisible: bool, eye: bool },
    /// `EffectsManager.startMuzzleFlash(chr, 1)`.
    MuzzleFlash { chr: i32 },
    /// `IsoBulletTracerEffects.addEffect(chr, range[, end, square])`: the
    /// end point and the square hit (`None`: a full-range miss).
    BulletTracer { chr: i32, range: f32, end: Option<(f32, f32, f32)>, square: Option<(i32, i32, i32)> },
    /// `chr.getEmitter().playSoundImpl(sound, null)` with the bullet hit
    /// surface parameter (`Flesh` / `Flesh_Hollow`).
    BulletHitSound { chr: i32, sound: String, hollow: bool },
    /// `StatisticsManager.incrementStatistic(Player, Combat, name, value)`.
    CombatStatistic { name: &'static str, value: f32 },
    /// `UIManager.speedControls.SetCurrentGameSpeed(speed)`, which also sets
    /// `GameTime.multiplier = 1` at once (the rest of the update sees it).
    SetGameSpeed(i32),
    /// `IsoReticle.trySetTargetReticleMode(playerIndex, RETICLE)`.
    ReticleMode { player_index: i32 },
    /// `target.setReanimateTimer(...)`'s target and value (another
    /// character than the one updating, by id).
    ReanimateTimer { chr: i32, value: f32 },
    /// `LuaEventManager.triggerEvent("OnContainerUpdate")` (an item fell
    /// out of the character's hands to the floor).
    ContainerUpdate,
    RoomAlarm(i64),
    WindowToggled { actor: i32, window: pz_world::IsoObjectRef },
    /// `chr.getEmitter().playSound(name)` of a character by id.
    CharacterSound { chr: i32, name: String },
    /// A thing left its square: `OnTileRemoved`, and
    /// `OnDestroyIsoThumpable` for a built one that was destroyed.
    ObjectRemoved { square: (i32, i32, i32), object: pz_world::IsoObjectRef, destroyed: bool },
    /// `building.forceAwake()`: who sleeps in it wakes up.
    ForceAwake(pz_world::BuildingIdx),
    /// `LuaEventManager.triggerEvent("OnWeaponHitTree", chr, weapon)`.
    WeaponHitTree,
    /// `LuaEventManager.triggerEvent("OnWeaponHitThumpable", chr, null, obj)`.
    WeaponHitThumpable { chr: i32, square: (i32, i32, i32), object: u32 },
    /// A bent fence came down over the characters on its squares.
    FenceCollapsed { fence: (i32, i32, i32), trip: Vec<i32>, crush: Vec<i32> },
    /// A method of the Lua side of a global object (`SFarmingSystem`,
    /// `SCampfireSystem`) on a square.
    GlobalObjectCall { system: &'static str, method: &'static str, square: (i32, i32, i32) },
    /// `LuaEventManager.triggerEvent("onItemFall", item)`.
    ItemFall(pz_inventory::shared::ItemRef),
    /// `IsoPlayer.triggerMusicIntensityEvent(name)` (a local player).
    MusicIntensityEvent(&'static str),
    /// `createFallingItem(item)`: a worn item that fell off
    /// (`helmetFall`), already out of the inventory and the worn items.
    FallingItem(pz_inventory::shared::ItemRef),
    /// `PersistentOutfits.instance.setFallenHat(chr, true)`.
    FallenHat,
    /// `IsoPlayer.stopPlayerVoiceSound(name)`.
    StopPlayerVoiceSound(&'static str),
    /// `LuaEventManager.triggerEvent("OnCharacterDeath", chr)`.
    CharacterDeath,
    /// `UIManager.FadeIn(playerIndex, seconds)` (a sleeping player that
    /// dies).
    FadeIn(f64),
    /// `WorldSoundManager.instance.addSound(chr, x, y, z, radius, volume)`.
    AddSound { radius: i32, volume: i32 },
    /// The start of `SleepingEvent.wakeUp(chr, remote)`, before
    /// `setAsleep(false)`: for a local player `UIManager.setFadeBeforeUI
    /// (index, true)` and `UIManager.FadeIn(index, fastWakeup ? 0.5 : 2.0)`;
    /// then, not on a client and with `IsoPlayer.allPlayersAsleep()`,
    /// `SetCurrentGameSpeed(1)` and, after the character woke,
    /// `GameWindow.save(true)`.
    SleepingEventWakeUp { fast_wakeup: bool },
    /// The rest of `IsoPlayer.OnDeath()` after `dropHandItems()`, the
    /// engine's: the death music once all players are dead,
    /// `OnPlayerDeath` and leaving the vehicle for a local player,
    /// `removeSaveFile()`, `forceAwake()` for one that becomes a zombie,
    /// `getMoodles().Update()` and `getCell().setDrag(null, index)`.
    PlayerDeath { local: bool },
}

/// The singletons the simulation reads. Every method has the default a
/// fresh single-player game has.
pub trait SimContext {
    /// `ZomboidGlobals`.
    fn zomboid_globals(&self) -> &ZomboidGlobals {
        &ZomboidGlobals::INITIAL
    }
    /// `GameServer.server`.
    fn is_server(&self) -> bool {
        false
    }
    /// `GameClient.client`.
    fn is_client(&self) -> bool {
        false
    }
    /// `Core.debug`.
    fn is_debug(&self) -> bool {
        false
    }
    /// `Core.gameMode`.
    fn game_mode(&self) -> &str {
        "Sandbox"
    }
    /// `GameTime.instance.getMultiplier()`.
    fn multiplier(&self) -> f32 {
        1.0
    }
    /// What follows is for something that advances `frames` frames at once
    /// (`GameTime.PerObjectMultiplier`); 1 is as usual. `false` where time
    /// goes on as before, and nobody may skip a frame.
    fn advance_frames(&self, _frames: f32) -> bool {
        false
    }
    /// `GameTime.instance.getMinutesPerDay()`.
    fn minutes_per_day(&self) -> f32 {
        30.0
    }
    /// `GameTime.instance.getDeltaMinutesPerDay()`: `30 / minutesPerDay`.
    fn delta_minutes_per_day(&self) -> f32 {
        30.0 / self.minutes_per_day()
    }
    /// `GameTime.instance.getThirtyFPSMultiplier()`: `getMultiplier() / 1.6f`.
    fn thirty_fps_multiplier(&self) -> f32 {
        self.multiplier() / 1.6
    }
    /// `GameTime.instance.multiplierBias`.
    fn multiplier_bias(&self) -> f32 {
        1.0
    }
    /// `GameTime.getTimeDelta()`: `getMultiplier() / 0.8f / multiplierBias
    /// / 60.0f`.
    fn time_delta(&self) -> f32 {
        self.multiplier() / 0.8 / self.multiplier_bias() / 60.0
    }
    /// `GameTime.getGameWorldSecondsSinceLastUpdate()`: `getTimeDelta() *
    /// (1440.0f / getMinutesPerDay())`.
    fn game_world_seconds_since_last_update(&self) -> f32 {
        let dif = 1440.0 / self.minutes_per_day();
        self.time_delta() * dif
    }
    /// `GameTime.getMinutes()`: the minutes of `timeOfDay` (9.0 in a fresh
    /// game).
    fn minutes(&self) -> i32 {
        0
    }
    /// `GameTime.getCalender().getTimeInMillis()`. The default is 0: the
    /// owner of `GameTime` supplies the calendar.
    fn calendar_time_in_millis(&self) -> i64 {
        0
    }
    /// `GameTime.instance.getWorldAgeHours()`.
    fn world_age_hours(&self) -> f64 {
        0.0
    }
    /// `GameTime.instance.getTimeOfDay()` (9.0 in a fresh game).
    fn time_of_day(&self) -> f32 {
        9.0
    }
    /// `GameTime.instance.getLastTimeOfDay()`.
    fn last_time_of_day(&self) -> f32 {
        9.0
    }
    /// `IsoPlayer.numPlayers`.
    fn num_players(&self) -> i32 {
        1
    }
    /// `GameTime.instance.getMonth()` (0-based; 7 in a fresh game).
    fn month(&self) -> i32 {
        7
    }
    /// `SandboxOptions.instance.getTimeSinceApo()`.
    fn time_since_apo(&self) -> i32 {
        1
    }
    /// The animal sandbox and server options (`SandboxOptions.animal*`,
    /// `ServerOptions.ultraSpeedDoesnotAffectToAnimals`).
    fn animal_sandbox(&self) -> pz_animals::AnimalSandbox {
        pz_animals::AnimalSandbox::default()
    }
    /// `IsoPlayer.allPlayersAsleep()`.
    fn all_players_asleep(&self) -> bool {
        false
    }
    /// `SandboxOptions.instance.getStatsDecreaseMultiplier()`.
    fn stats_decrease_multiplier(&self) -> f64 {
        1.0
    }
    /// `SandboxOptions.instance.getEnduranceRegenMultiplier()`.
    fn endurance_regen_multiplier(&self) -> f64 {
        1.0
    }
    /// `SandboxOptions.instance.decayingCorpseHealthImpact.getValue()`.
    fn decaying_corpse_health_impact(&self) -> i32 {
        3
    }
    /// `SandboxOptions.instance.nutrition.getValue()` (the option's
    /// default is `false`; the presets turn it on).
    fn nutrition_enabled(&self) -> bool {
        false
    }
    /// `SystemDisabler.doCharacterStats`.
    fn do_character_stats(&self) -> bool {
        true
    }
    /// `ClimateManager.getInstance()`; `None` when no climate runs (the
    /// climate getters then read 0 and the air temperatures come from
    /// [`CharacterEnvironment`]).
    fn climate(&self) -> Option<Ref<'_, ClimateManager>> {
        None
    }
    /// `IsoWorld.instance.isHydroPowerOn()`.
    fn hydro_power_on(&self) -> bool {
        false
    }
    /// `ClimateManager.getInstance().getHumidity()`.
    fn climate_humidity(&self) -> f32 {
        self.climate().map_or(0.0, |c| c.get_humidity())
    }
    /// `Rand.Next(min, max)`.
    fn rand_next_range(&self, min: i32, max: i32) -> i32 {
        pz_core::random::next_range(min, max)
    }
    /// `multipliersConfig.xpMultiplierGlobalToggle.getValue()`.
    fn xp_multiplier_global_toggle(&self) -> bool {
        true
    }
    /// `multipliersConfig.xpMultiplierGlobal.getValue()`.
    fn xp_multiplier_global(&self) -> f64 {
        1.0
    }
    /// `Float.parseFloat(getOptionByName("MultiplierConfig." + perk)
    /// .asConfigOption().getValueAsString())`.
    fn xp_multiplier_for(&self, _perk_id: &str) -> f32 {
        1.0
    }
    /// `ServerOptions.instance.sleepAllowed && sleepNeeded` (only read on a
    /// server).
    fn server_sleep_allowed_and_needed(&self) -> bool {
        false
    }
    /// `LuaHookManager.TriggerHook(name, chr)`: true when a hook took over.
    fn trigger_hook(&self, _name: &str) -> bool {
        false
    }
    /// `Translator.getText(key)`.
    fn get_text(&self, key: &str) -> String {
        key.to_string()
    }
    /// `Rand.Next(int max)` (`RandStandard.INSTANCE`).
    fn rand_next(&self, max: i32) -> i32 {
        pz_core::random::next(max)
    }
    /// `Rand.Next(float min, float max)`.
    fn rand_next_float(&self, min: f32, max: f32) -> f32 {
        pz_core::random::next_float(min, max)
    }
    /// `SoundManager.instance.isListenerInRange(x, y, range)` (a headless
    /// game's `DummySoundManager` answers `false`).
    fn is_listener_in_range(&self, _x: f32, _y: f32, _range: f32) -> bool {
        false
    }
    /// `PerformanceSettings.getLockFPS()`.
    fn lock_fps(&self) -> i32 {
        60
    }
    /// `GameTime.instance.getInvMultiplier()`.
    fn inv_multiplier(&self) -> f32 {
        1.0 / self.multiplier()
    }
    /// `SandboxOptions.instance.lore.transmission.getValue()`.
    fn lore_transmission(&self) -> i32 {
        1
    }
    /// `SandboxOptions.instance.lore.mortality.getValue()`.
    fn lore_mortality(&self) -> i32 {
        5
    }
    /// `SandboxOptions.instance.lore.strength.getValue()`.
    fn lore_strength(&self) -> i32 {
        2
    }
    /// `SandboxOptions.instance.lore.zombiesDragDown.getValue()`.
    fn lore_zombies_drag_down(&self) -> bool {
        true
    }
    /// `SandboxOptions.instance.lore.zombiesCrawlersDragDown.getValue()`.
    fn lore_zombies_crawlers_drag_down(&self) -> bool {
        false
    }
    /// `Core.getInstance().isOptionAutoProneAtk()`.
    fn option_auto_prone_attack(&self) -> bool {
        true
    }
    /// `SandboxOptions.instance.multiHitZombies.getValue()`.
    fn multi_hit_zombies(&self) -> bool {
        false
    }
    /// `SandboxOptions.instance.attackBlockMovements.getValue()`.
    fn attack_block_movements(&self) -> bool {
        true
    }
    /// `SandboxOptions.instance.lore.toughness.getValue()`.
    fn lore_toughness(&self) -> i32 {
        2
    }
    /// `SandboxOptions.instance.lore.zombiesArmorFactor.getValue()`.
    fn lore_zombies_armor_factor(&self) -> f64 {
        2.0
    }
    /// `SandboxOptions.instance.lore.zombiesMaxDefense.getValue()`.
    fn lore_zombies_max_defense(&self) -> i32 {
        85
    }
    /// `SandboxOptions.instance.injurySeverity.getValue()` (1 low, 2
    /// normal, 3 high).
    fn injury_severity(&self) -> i32 {
        2
    }
    /// `SandboxOptions.instance.boneFracture.getValue()`.
    fn bone_fracture(&self) -> bool {
        true
    }
    /// `SandboxOptions.instance.woundInfectionFactor.getValue()`.
    fn wound_infection_factor(&self) -> f64 {
        0.0
    }
    /// `SandboxOptions.instance.rearVulnerability.getValue()`.
    fn rear_vulnerability(&self) -> i32 {
        3
    }
    /// `ServerOptions.instance.pvpMeleeDamageModifier.getValue()`.
    fn pvp_melee_damage_modifier(&self) -> f64 {
        30.0
    }
    /// `ServerOptions.instance.pvpFirearmDamageModifier.getValue()`.
    fn pvp_firearm_damage_modifier(&self) -> f64 {
        50.0
    }
    /// `SandboxOptions.instance.muscleStrainFactor.getValue()`.
    fn muscle_strain_factor(&self) -> f64 {
        1.0
    }
    /// `GameServer.fastForward`.
    fn server_fast_forward(&self) -> bool {
        false
    }
    /// `ClimateManager.getInstance().isRaining()`.
    fn is_raining(&self) -> bool {
        self.climate().is_some_and(|c| c.is_raining())
    }
    /// `ClimateManager.getInstance().getRainIntensity()`.
    fn rain_intensity(&self) -> f32 {
        self.climate().map_or(0.0, |c| c.get_rain_intensity())
    }
    /// `FliesSound.maxCorpseCount`.
    fn flies_max_corpse_count(&self) -> i32 {
        25
    }
    // ---- zombie lore (`SandboxOptions.instance.lore`) and the clock ----
    /// `lore.speed` (1 sprinters, 2 fast shamblers, 3 shamblers, 4 random).
    fn lore_speed(&self) -> i32 {
        2
    }
    /// `lore.sprinterPercentage`.
    fn lore_sprinter_percentage(&self) -> i32 {
        33
    }
    /// `lore.cognition` (1 navigate and use doors, 2 navigate, 3 basic
    /// navigation, 4 random).
    fn lore_cognition(&self) -> i32 {
        3
    }
    /// `lore.doorOpeningPercentage`.
    fn lore_door_opening_percentage(&self) -> i32 {
        33
    }
    /// `lore.crawlUnderVehicle` (1 never .. 7 always).
    fn lore_crawl_under_vehicle(&self) -> i32 {
        5
    }
    /// `lore.memory` (1 long .. 4 none, 5 random, 6 random between normal
    /// and none).
    fn lore_memory(&self) -> i32 {
        2
    }
    /// `lore.sight` (1 eagle, 2 normal, 3 poor, 4 random, 5 random between
    /// normal and poor).
    fn lore_sight(&self) -> i32 {
        2
    }
    /// `lore.hearing` (1 pinpoint, 2 normal, 3 poor, 4 random, 5 random
    /// between normal and poor).
    fn lore_hearing(&self) -> i32 {
        2
    }
    /// `lore.reanimate`.
    fn lore_reanimate(&self) -> i32 {
        3
    }
    /// `lore.spottedLogic`.
    fn lore_spotted_logic(&self) -> bool {
        true
    }
    /// `lore.thumpNoChasing`.
    fn lore_thump_no_chasing(&self) -> bool {
        false
    }
    /// `lore.thumpOnConstruction`.
    fn lore_thump_on_construction(&self) -> bool {
        true
    }
    /// `lore.activeOnly` (1 both, 2 night, 3 day).
    fn lore_active_only(&self) -> i32 {
        1
    }
    /// `lore.zombiesFenceLunge`.
    fn lore_zombies_fence_lunge(&self) -> bool {
        true
    }
    /// `lore.zombiesFallDamage`.
    fn lore_zombies_fall_damage(&self) -> f64 {
        1.0
    }
    /// `SandboxOptions.easyClimbing`.
    fn easy_climbing(&self) -> bool {
        false
    }
    /// `lore.disableFakeDead` (1 world zombies, 2 world and combat, 3 never).
    fn lore_disable_fake_dead(&self) -> i32 {
        1
    }
    /// `GameTime.isNight()` (for `activeOnly`).
    fn is_night(&self) -> bool {
        false
    }
    /// `GameTime.isZombieInactivityPhase()`.
    fn is_zombie_inactivity_phase(&self) -> bool {
        let active = match self.lore_active_only() {
            1 => true,
            2 => self.is_night(),
            3 => !self.is_night(),
            _ => false,
        };
        !active
    }
    /// `GameTime.getViewDist()`: the climate's view distance.
    fn view_dist(&self) -> f32 {
        self.climate().map_or(42.0, |c| c.get_view_distance())
    }
    /// `GameTime.getViewDistMax()`.
    fn view_dist_max(&self) -> f32 {
        42.0
    }
    /// `GameTime.getRealworldSecondsSinceLastUpdate()`.
    fn realworld_seconds_since_last_update(&self) -> f32 {
        0.016_666_668 * self.multiplier()
    }
    /// `GameTime.getTrueMultiplier()`.
    fn true_multiplier(&self) -> f32 {
        self.multiplier()
    }
    /// `ClimateManager.getInstance().getFogIntensity()`.
    fn fog_intensity(&self) -> f32 {
        self.climate().map_or(0.0, |c| c.get_fog_intensity())
    }
    /// `ClimateManager.getInstance().getDayLightStrength()`.
    fn day_light_strength(&self) -> f32 {
        self.climate().map_or(0.0, |c| c.get_day_light_strength())
    }
    /// `ClimateManager.getInstance().getAmbient()`.
    fn ambient(&self) -> f32 {
        self.climate().map_or(0.0, |c| c.get_ambient())
    }
    /// `Core.lastStand`.
    fn is_last_stand(&self) -> bool {
        self.game_mode() == "LastStand"
    }
    /// `Core.tutorial`.
    fn is_tutorial(&self) -> bool {
        self.game_mode() == "Tutorial"
    }
    /// `SystemDisabler.zombiesDontAttack`.
    fn zombies_dont_attack(&self) -> bool {
        false
    }
    /// `java.lang.Math.random()`.
    fn math_random(&self) -> f64 {
        math_random()
    }
    /// `System.currentTimeMillis()`.
    fn current_time_millis(&self) -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
    }
    /// Receives the side effects (Lua events, sounds, UI).
    fn event(&self, _event: SimEvent) {}
    // ---- firearms and ragdolls ----
    /// `ClimateManager.getWindIntensity()`.
    fn wind_intensity(&self) -> f32 {
        self.climate().map_or(0.0, |c| c.get_wind_intensity())
    }
    /// `SandboxOptions.clothingDegradation` (1 none .. 4; default 3).
    fn clothing_degradation(&self) -> i32 {
        3
    }
    /// `IsoPuddles.getInstance().getWetGroundFinalValue()`.
    fn wet_ground_final_value(&self) -> f32 {
        0.0
    }
    /// `SandboxOptions.firearmUseDamageChance` (1 none, 2 zombies, 3 all).
    fn firearm_use_damage_chance(&self) -> i32 {
        2
    }
    /// `SandboxOptions.firearmMoodleMultiplier`.
    fn firearm_moodle_multiplier(&self) -> f64 {
        1.0
    }
    /// `SandboxOptions.firearmWeatherMultiplier`.
    fn firearm_weather_multiplier(&self) -> f64 {
        1.0
    }
    /// `SandboxOptions.firearmHeadGearEffect`.
    fn firearm_head_gear_effect(&self) -> bool {
        true
    }
    /// `SandboxOptions.firearmJamMultiplier` (0: no jams).
    fn firearm_jam_multiplier(&self) -> f64 {
        0.0
    }
    /// `SandboxOptions.bloodLevel` (1 none .. 5 ultra gore).
    fn blood_level(&self) -> i32 {
        3
    }
    /// `Core.getOptionUsePhysicsHitReaction()` (false in multiplayer).
    fn option_use_physics_hit_reaction(&self) -> bool {
        !self.is_client() && !self.is_server()
    }
    /// `RagdollController.getNumberOfActiveSimulations()` (pz-ragdoll's
    /// `RagdollGlobals.number_of_active_simulations`).
    fn active_ragdoll_simulations(&self) -> i32 {
        0
    }
    /// `Core.getMaxActiveRagdolls()`.
    fn max_active_ragdolls(&self) -> i32 {
        20
    }
    /// `DebugOptions.instance.animation.disableRagdolls`.
    fn debug_disable_ragdolls(&self) -> bool {
        false
    }
    /// `IsoPlayer.getCoopPVP()`.
    fn coop_pvp(&self) -> bool {
        false
    }
    /// `Core.getIgnoreProneZombieRange()` (option 2: 1.5).
    fn ignore_prone_zombie_range(&self) -> f32 {
        1.5
    }
    /// `DebugOptions.instance.character.debug.alwaysHitTarget`.
    fn debug_always_hit_target(&self) -> bool {
        false
    }
    /// The seed of a `new java.util.Random()` (the JVM's seed uniquifier
    /// and `System.nanoTime()`; `BaseAnimalBehavior.shuffleList`).
    fn new_random_seed(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0)
            ^ 8_682_522_807_148_012
    }
    /// `RainManager.isRaining()` (what the animal code reads; it should
    /// agree with `pz-animals`' `AnimalWorld::is_raining`).
    fn rain_manager_is_raining(&self) -> bool {
        self.is_raining()
    }
    /// `RainManager.getRainIntensity()`.
    fn rain_manager_intensity(&self) -> f32 {
        self.rain_intensity()
    }
    /// `DebugOptions.instance.character.debug.alwaysTripOverFence`.
    fn debug_always_trip_over_fence(&self) -> bool {
        false
    }
}

/// `java.lang.Math.random()`: one `java.util.Random` seeded from the clock
/// (the original's `RandomNumberGeneratorHolder`).
pub fn math_random() -> f64 {
    thread_local! {
        static R: pz_core::random::JavaRandom = pz_core::random::JavaRandom::new(
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as i64).unwrap_or(0),
        );
    }
    R.with(|r| r.next_double())
}

/// A [`SimContext`] with every default.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultSimContext;

impl SimContext for DefaultSimContext {}

/// What the original reads per character from systems that are not ported
/// yet (`IsoGridSquare`, `IsoBuilding`, `WorldSoundManager`,
/// `Temperature`, the state machine). The owner of those systems fills it
/// before the update; each field names the original call.
#[derive(Clone, Debug, PartialEq)]
pub struct CharacterEnvironment {
    /// `getCurrentSquare() != null`.
    pub has_current_square: bool,
    /// `getCurrentSquare() == getLastSquare()`.
    pub on_last_square: bool,
    /// `getCurrentSquare().isInARoom()`.
    pub square_in_room: bool,
    /// `getCurrentSquare().getRoomSize()`.
    pub room_size: i32,
    /// `vehicle != null`.
    pub in_vehicle: bool,
    /// `isCurrentlyIdle()`.
    pub currently_idle: bool,
    /// `isCurrentState(SwipeStatePlayer.instance())`.
    pub swipe_state: bool,
    /// `WorldSoundManager.instance.getStressFromSounds(x, y, z)`.
    pub stress_from_sounds: f32,
    /// `getTotalBlood()`.
    pub total_blood: f32,
    /// `getCurrentBuilding() != null && getCurrentBuilding().isToxic()`.
    pub building_toxic: bool,
    /// `Temperature.getWindChillAmountForPlayer(player)` when no climate
    /// runs ([`SimContext::climate`] is `None`).
    pub wind_chill_amount: f32,
    /// `isFallOnFront()`.
    pub fall_on_front: bool,
    /// `getCurrentSquare().haveRoof`.
    pub square_have_roof: bool,
    /// `vehicle.hasRoof(vehicle.getSeat(chr))`.
    pub vehicle_has_roof: bool,
    /// The vehicle's `Windshield` part has a destroyed window.
    pub vehicle_windshield_destroyed: bool,
    /// `vehicle.getCurrentSpeedKmHour()`.
    pub vehicle_speed_kmh: f32,
    /// `getBed() != null && getBed().getSprite() != null && getBed().isTent()`.
    pub bed_is_tent: bool,
    /// `IsSpeaking()` (`chatElement.IsSpeaking()`; set from the chat
    /// element by [`super::GameCharacter::after_chat_element_update`]).
    pub speaking: bool,
    /// `callOut`.
    pub call_out: bool,
    /// The first queued action is not pathfinding (`isCurrentlyBusy`).
    pub busy_with_action: bool,
    /// `CorpseCount.instance.getCorpseCount(chr)`.
    pub corpse_count: i32,
    /// `ClimateManager.getAirTemperatureForCharacter(chr, false)` when no
    /// climate runs (default 0); with one it is computed.
    pub air_temperature: f32,
    /// `ClimateManager.getAirTemperatureForCharacter(chr, true)` when no
    /// climate runs (default 0).
    pub air_and_wind_temperature: f32,
    /// `getCurrentSquare().getZ()`.
    pub square_z: i32,
    /// `getVehicle().getInsideTemperature()`.
    pub vehicle_inside_temperature: f32,
    /// The cell's heat sources on the square's level
    /// (`IsoCell.getHeatSourceHighestTemperature`).
    pub heat_sources: Vec<HeatSource>,
    /// `sprinting` (input and movement).
    pub sprinting: bool,
    /// `IsoPlayer.isAllowSprint()`.
    pub allow_sprint: bool,
    /// `sneaking`.
    pub sneaking: bool,
    /// `IsoPlayer.currentSpeed`.
    pub current_speed: f32,
    /// `WeaponType.getWeaponType(player)` (the constant's name) while
    /// `IsoPlayer.isAttacking()`; `None` when not attacking.
    pub attacking_weapon_type: Option<String>,
    /// `isCurrentState(ClimbOverFenceState)` or
    /// `isCurrentState(ClimbThroughWindowState)`.
    pub climbing_state: bool,
    /// `getCharacterActions().get(0).caloriesModifier`; `None` when there
    /// is no action.
    pub first_action_calories_modifier: Option<f32>,
    /// `isNearSirenVehicle()`.
    pub near_siren_vehicle: bool,
    /// `getCurrentSquare().getChunk() != null` (blood splats draw `Rand`
    /// only then).
    pub square_has_chunk: bool,
    /// `getCurrentSquare().getCanSee(0)` (`updateTextObjects`' sleep
    /// speech).
    pub square_can_see: bool,
    /// `getCurrentSquare().getBuilding()` and `.getRoom()` as opaque
    /// identities (the chat's hearing range compares them).
    pub square_building: Option<u64>,
    pub square_room: Option<u64>,
}

impl Default for CharacterEnvironment {
    fn default() -> Self {
        CharacterEnvironment {
            has_current_square: false,
            on_last_square: true,
            square_in_room: false,
            room_size: 0,
            in_vehicle: false,
            currently_idle: false,
            swipe_state: false,
            stress_from_sounds: 0.0,
            total_blood: 0.0,
            building_toxic: false,
            wind_chill_amount: 0.0,
            fall_on_front: false,
            square_have_roof: false,
            vehicle_has_roof: false,
            vehicle_windshield_destroyed: false,
            vehicle_speed_kmh: 0.0,
            bed_is_tent: false,
            speaking: false,
            call_out: false,
            square_can_see: false,
            square_building: None,
            square_room: None,
            busy_with_action: false,
            corpse_count: 0,
            air_temperature: 0.0,
            air_and_wind_temperature: 0.0,
            square_z: 0,
            vehicle_inside_temperature: 0.0,
            heat_sources: Vec::new(),
            sprinting: false,
            allow_sprint: true,
            sneaking: false,
            current_speed: 0.0,
            attacking_weapon_type: None,
            climbing_state: false,
            first_action_calories_modifier: None,
            near_siren_vehicle: false,
            square_has_chunk: false,
        }
    }
}

impl CharacterEnvironment {
    fn with_query<R>(&self, ctx: &dyn SimContext, f: impl FnOnce(Option<&AirTemperatureQuery<'_>>) -> R) -> R {
        if !self.has_current_square {
            return f(None);
        }
        let heat = |t: f32| pz_core::weather::heat_source_highest_temperature(t, &self.heat_sources);
        let q = AirTemperatureQuery {
            in_room: self.square_in_room,
            z: self.square_z,
            vehicle_inside_temperature: self.in_vehicle.then_some(self.vehicle_inside_temperature),
            hydro_power_on: ctx.hydro_power_on(),
            heat_source_highest: if self.heat_sources.is_empty() { None } else { Some(&heat) },
        };
        f(Some(&q))
    }

    /// `ClimateManager.getAirTemperatureForCharacter(chr, doWindChill)`:
    /// from the climate when one runs, else the supplied value.
    pub fn air_temperature_for_character(&self, ctx: &dyn SimContext, wind_chill: bool) -> f32 {
        match ctx.climate() {
            Some(c) => self.with_query(ctx, |q| c.get_air_temperature_for_square(q, wind_chill)),
            None if wind_chill => self.air_and_wind_temperature,
            None => self.air_temperature,
        }
    }

    /// `Temperature.getWindChillAmountForPlayer(player)`.
    pub fn wind_chill_amount_for_player(&self, ctx: &dyn SimContext) -> f32 {
        match ctx.climate() {
            Some(c) => self.with_query(ctx, |q| c.wind_chill_amount(q, self.in_vehicle)),
            None => self.wind_chill_amount,
        }
    }
}

#[cfg(test)]
mod climate_tests {
    use super::*;
    use std::cell::RefCell;

    struct Ctx(RefCell<ClimateManager>);

    impl SimContext for Ctx {
        fn climate(&self) -> Option<Ref<'_, ClimateManager>> {
            Some(self.0.borrow())
        }
    }

    #[test]
    fn climate_drives_air_temperature() {
        let mut c = ClimateManager::default();
        c.vars.floats[pz_core::weather::manager::FLOAT_TEMPERATURE].final_value = 30.0;
        c.vars.floats[pz_core::weather::manager::FLOAT_HUMIDITY].final_value = 0.75;
        c.vars.floats[pz_core::weather::manager::FLOAT_PRECIPITATION_INTENSITY].final_value = 0.5;
        c.wind_power = 0.4;
        let ctx = Ctx(RefCell::new(c));
        let mut env = CharacterEnvironment { air_temperature: -5.0, ..CharacterEnvironment::default() };
        // No square: the climate's temperature.
        assert_eq!(env.air_temperature_for_character(&ctx, false), 30.0);
        env.has_current_square = true;
        env.square_in_room = true;
        // Above 22 indoors on the ground floor: 15% of the excess at 40%.
        assert_eq!(env.air_temperature_for_character(&ctx, false), 30.0 - (8.0f32 * 0.85) * 0.4);
        env.square_in_room = false;
        env.heat_sources.push(HeatSource { dist_sq: 4.0, radius: 4, temperature: 60, source_in_room: Some(false), line_clear: true });
        assert!(env.air_temperature_for_character(&ctx, false) > 30.0);
        assert_eq!(env.wind_chill_amount_for_player(&ctx), 0.0);
        assert_eq!(ctx.climate_humidity(), 0.75);
        assert!(ctx.is_raining());
        assert_eq!(ctx.rain_intensity(), 0.5);
        // Without a climate the supplied values are used.
        assert_eq!(env.air_temperature_for_character(&DefaultSimContext, false), -5.0);
    }
}
