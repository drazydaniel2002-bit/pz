//! Game loop and state machine: `GameWindow`, `GameStateMachine` and game
//! states (`MainScreenState`, `GameLoadingState`, `IngameState`).

/// The client's: what is measured here is what the game does.
#[cfg(test)]
#[global_allocator]
static MEMORY: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub mod boot;
pub mod failure;
mod contacts;
mod designation;
mod floor_world;
pub mod game_loading;
pub mod game_state;
pub mod game_window;
#[cfg(test)]
mod horde_tests;
mod effort;
pub mod guard;
pub mod ingame;
pub mod iso_world;
pub mod main_screen;
pub mod save_thumbnail;
mod screenshot;
pub mod sim;
pub mod sound;
pub mod ui_models;
mod world_activation;
pub mod world_animals;
pub mod world_dictionary;
pub mod world_fire;
pub mod world_hearths;
pub mod world_extras;
pub mod world_hud;
pub mod world_models;
pub mod world_pick;
pub mod world_radio;
pub mod world_ragdolls;
pub mod world_regions;
pub mod world_render;
pub mod world_render_effects;
pub mod world_surfaces;
pub mod world_update;
pub mod world_vehicles;
pub mod zone_clipper;
mod zombie_dress;
mod object_sounds;
mod zombie_sounds;
mod zombie_turns;

pub use pz_core::core;
