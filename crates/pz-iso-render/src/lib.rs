//! The build-42 isometric world renderer: `FBORenderCell` and the
//! `IsoGridSquare`/`IsoObject`/`IsoSprite` render paths it drives, recording
//! [`pz_render::DrawCmd`]s that `pz-gpu` executes.
//!
//! Each chunk's level pair is recorded into its own colour + depth texture
//! (re-recorded only when dirty) and the textures are composited into the
//! offscreen buffer every frame; overlap between tiles and chunks is
//! resolved by per-pixel depth from the tiles' depth textures.
//!
//! The world is read through the plain data in [`world`], which the world
//! crate fills; lighting comes in as each square's light colour and eight
//! vertex lights, as `LightingJNI` produces them.

pub mod alpha;
pub mod area_highlights;
pub mod atlas;
pub mod blood;
pub mod body_atlas;
pub mod cache;
pub mod cell;
pub mod chunk;
pub mod chunk_camera;
pub mod color;
pub mod cutaways;
pub mod fire;
pub mod flies;
pub mod fog;
pub mod frame;
pub mod grid;
pub mod hearth;
pub mod highlight;
pub mod item_atlas;
/// `org.joml` (moved to the `pz-joml` crate; re-exported here).
pub use pz_joml as joml;
pub mod markers;
pub mod models;
pub mod object_outline;
pub mod objects;
pub mod obscuring;
pub mod occlusion;
pub mod outlines;
pub mod particles_fire;
pub mod puddles;
pub mod render_info;
pub mod seam;
pub mod shadows;
pub mod skybox;
pub mod snow;
pub mod splashes;
pub mod sprite;
pub mod texd;
pub mod trees;
pub mod vispoly;
pub mod water;
pub mod water_flow;
pub mod weather;
pub mod weather_fx;
pub mod weather_fx_mask;
pub mod world;

pub use cell::ChunkRenderer;
pub use alpha::CutawayView;
pub use chunk::ChunkTexture;
pub use render_info::{ObjectRenderInfo, RenderInfos};
pub use cutaways::{CutawayPlayer, CutawayState, CutawayWorld, Cutaways};
pub use world::{DepthMaps, DepthPreset, ObjectKind, RenderObject, RenderSquare, SpriteFlags, SpriteInfo, TileType};

use pz_render::iso::fastfloor;

/// `IsoCamera.playerOffsetX`.
pub const PLAYER_OFFSET_X: i32 = 0;
/// `IsoCamera.playerOffsetY`: `-56 / (2 / Core.tileScale)`.
pub const PLAYER_OFFSET_Y: i32 = -56 / (2 / pz_render::iso::TILE_SCALE);

/// `IsoCamera.frameState` and the player camera values the renderer reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// `getOffX()/getOffY()`: integer screen offset of the view.
    pub off_x: i32,
    pub off_y: i32,
    pub zoom: f32,
    /// The camera character's position (`camCharacterX/Y/Z`).
    pub x: f32,
    pub y: f32,
    pub z: f32,
    /// `PlayerCamera.fixJigglyModels*`.
    pub fix_jiggly_x: f32,
    pub fix_jiggly_y: f32,
    pub fix_jiggly_square_x: f32,
    pub fix_jiggly_square_y: f32,
    /// How far, in unzoomed screen pixels, the view the tiles are drawn with
    /// ([`Camera::off_x`]) is from the one centred on the character: the
    /// look-ahead pan and what rounding to whole pixels leaves.
    pub aside: [f32; 2],
}

impl Camera {
    /// A camera at `(x, y, z)` whose view of `width` x `height` pixels at
    /// `zoom` is centred on it (`PlayerCamera.center` without the
    /// character offsets).
    pub fn centred(x: f32, y: f32, z: f32, width: i32, height: i32, zoom: f32) -> Self {
        let w = width as f32 * zoom;
        let h = height as f32 * zoom;
        let off_x = pz_render::iso::x_to_screen(x, y) - w / 2.0;
        let off_y = pz_render::iso::y_to_screen(x, y, z, 0) - h / 2.0;
        Camera {
            off_x: off_x as i32,
            off_y: off_y as i32,
            zoom,
            x,
            y,
            z,
            fix_jiggly_x: 0.0,
            fix_jiggly_y: 0.0,
            fix_jiggly_square_x: 0.0,
            fix_jiggly_square_y: 0.0,
            aside: [(off_x as i32) as f32 - off_x, (off_y as i32) as f32 - off_y],
        }
    }

    /// Where the view's centre is on the character's floor. Models and trees
    /// are drawn around it and tiles from the offsets: taken from anywhere
    /// else the two would come apart when the camera moves.
    pub fn centre(&self) -> (f32, f32) {
        let [px, py] = self.aside;
        (self.x + pz_render::iso::x_to_iso(px, py, 0.0), self.y + pz_render::iso::y_to_iso(px, py, 0.0))
    }

    /// `PlayerCamera.center` for a camera character at `(x, y, z)` with
    /// no deferred movement or offset: [`Camera::centred`] moved by
    /// `IsoCamera.playerOffsetY` (-56 pixels at tile scale 2), which
    /// lines tiles up with the model camera's `-0.48` foot offset.
    pub fn player(x: f32, y: f32, z: f32, width: i32, height: i32, zoom: f32) -> Self {
        Self::player_with_pan(x, y, z, width, height, zoom, 0.0, 0.0)
    }

    /// [`Camera::player`] shifted by `PlayerCamera`'s right-click / aiming
    /// look-ahead pan `(right_click_x, right_click_y)`.
    #[allow(clippy::too_many_arguments)]
    pub fn player_with_pan(
        x: f32,
        y: f32,
        z: f32,
        width: i32,
        height: i32,
        zoom: f32,
        right_click_x: f32,
        right_click_y: f32,
    ) -> Self {
        let w = width as f32 * zoom;
        let h = height as f32 * zoom;
        let own_x = pz_render::iso::x_to_screen(x, y) - w / 2.0 + PLAYER_OFFSET_X as f32;
        let own_y = pz_render::iso::y_to_screen(x, y, z, 0) - h / 2.0 + PLAYER_OFFSET_Y as f32;
        let (off_x, off_y) = ((own_x + right_click_x) as i32, (own_y + right_click_y) as i32);
        Camera {
            off_x,
            off_y,
            aside: [off_x as f32 - own_x, off_y as f32 - own_y],
            ..Camera::centred(x, y, z, width, height, zoom)
        }
    }

    /// The camera character's chunk.
    pub fn chunk_x(&self) -> i32 {
        fastfloor(self.x / 8.0)
    }

    pub fn chunk_y(&self) -> i32 {
        fastfloor(self.y / 8.0)
    }
}
