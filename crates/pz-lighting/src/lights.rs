//! Light sources: `LightingState::updateLightSource`, `addInfluence` and
//! `RoomLight::addInfluence`. (Which squares lie in a lit room's rectangle,
//! `RoomLight::flagLitSquares` and `touchedByLight`, the native code notes
//! but nothing ever asks.)

use crate::model::{Light, RoomLight};
use crate::session::Globals;
use crate::state::LightingState;
use crate::world::split;

/// Packed colour of a room light entry: r 229, g 216, b 209, flags 1.
const ROOM_LIGHT_PACKED: u32 = 0x01d1_d8e5;
/// Room lights fall off over this many squares outside their rectangle.
const ROOM_LIGHT_RADIUS: i32 = 7;

impl LightingState {
    /// `LightingState::updateLightSource`: rebuilds the light lists' seeds
    /// from the room lights and point lights handed to this state.
    pub(crate) fn update_light_source(&mut self, g: &Globals) {
        let (x0, y0) = (self.ox, self.oy);
        let x1 = self.w + x0;
        let y1 = self.h + y0;
        for k in 0..self.all.len() {
            let back = self.back;
            let id = self.all[k];
            self.level_mut(id).lit[back].statics.clear();
        }
        self.temp_lights_changed = false;
        let room_lights = self.room_lights.clone();
        for &rl in &room_lights {
            self.room_add_influence(&g.room_lights[rl], x0, y0, x1, y1);
        }
        let lights = self.lights.clone();
        for &l in &lights {
            let light = &g.lights[l];
            if light.life_max > 0 && light.life > 0 {
                self.temp_lights_changed = true;
            }
            let r = light.radius;
            if x0 <= r + light.x && light.x - r < x1 && y0 <= light.y + r && light.y - r < y1 {
                self.add_influence(light);
            }
        }
    }

    /// `LightingState::addInfluence`: puts an active point light into the
    /// light list of its own square.
    fn add_influence(&mut self, l: &Light) {
        let p = self.player as usize & 3;
        if !((l.life_max < 1 || l.life > 0) && l.active_snap[p]) {
            return;
        }
        let Some(id) = self.get_square(l.x, l.y, l.z) else { return };
        let (level, i) = split(id);
        self.levels[level].lit[self.back].statics.add(i, |list| list.add_light(l.id, l.x, l.y, l.z, l.radius, l.r, l.g, l.b, 0, 0.0));
    }

    /// Clips a room light's rectangle to `[x0, x1) x [y0, y1)`.
    fn clip(rl: &RoomLight, x0: i32, y0: i32, x1: i32, y1: i32) -> (i32, i32, i32, i32) {
        let ax = if rl.x <= x0 { x0 } else { rl.x };
        let bx = if x1 <= rl.w + rl.x { x1 } else { rl.w + rl.x };
        let ay = if rl.y <= y0 { y0 } else { rl.y };
        let by = if y1 <= rl.h + rl.y { y1 } else { rl.h + rl.y };
        (ax, ay, bx, by)
    }

    /// `RoomLight::addInfluence`: every square of an active room light's
    /// rectangle gets the room light as a radius-7 entry at distance 0.
    fn room_add_influence(&mut self, rl: &RoomLight, x0: i32, y0: i32, x1: i32, y1: i32) {
        if !(rl.x - 7 < x1 && x0 < rl.w + rl.x + 7 && rl.y - 7 < y1 && y0 < rl.h + rl.y + 7) {
            return;
        }
        if !rl.active_snap[self.player as usize & 3] {
            return;
        }
        let (ax, ay, bx, by) = Self::clip(rl, x0, y0, x1, y1);
        if !(ay < by && ax < bx) {
            return;
        }
        for y in ay..by {
            for x in ax..bx {
                let Some(id) = self.get_square(x, y, rl.z) else { continue };
                let (level, i) = split(id);
                self.levels[level].lit[self.back].statics.add(i, |list| list.add_packed(rl.id, x, y, rl.z, ROOM_LIGHT_RADIUS, ROOM_LIGHT_PACKED, 0.0));
            }
        }
    }
}
