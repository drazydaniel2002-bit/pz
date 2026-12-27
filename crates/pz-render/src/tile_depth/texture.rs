//! `TileDepthTexture` (one tile's depth map) and `TilesetDepthTexture` (a
//! `DEPTH_<tileset>.png` sheet cut into tiles).

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::image::{ImageData, RedImage};
use crate::{flags, Texture, TextureManager};

use super::clamp::{clamp_pixel_to_upper_floor, CLAMP_ROWS};
use super::plane::{fit_depth_plane, DepthPlane};

/// Columns of every tileset sheet (`TileDepthTextures.createTileset`).
pub const TILESET_COLUMNS: i32 = 8;
/// Width of a 1x tile; 2x tiles are twice as large.
pub const TILE_WIDTH_1X: i32 = 64;
/// Height of a 1x tile.
pub const TILE_HEIGHT_1X: i32 = 128;

/// Filters of a depth texture: `updateGPUTexture` sets `GL_NEAREST` for
/// both. The wrap mode stays `GL_REPEAT` (the `TextureID` is created with
/// flags 0, so no `CLAMP_TO_EDGE`).
pub const DEPTH_TEXTURE_FLAGS: i32 = flags::FILTER_MIN_NEAREST | flags::FILTER_MAG_NEAREST;

/// `TileDepthTexture`: the depth of every pixel of one tile, -1 where the
/// tile is transparent, else 0 (front) to 1 (back).
#[derive(Debug)]
pub struct TileDepthTexture {
    tileset: Rc<str>,
    index: i32,
    columns: i32,
    width: i32,
    height: i32,
    name: String,
    /// `pixels`; `None` for an empty tile, and after the GPU upload unless
    /// the tileset keeps its pixels (`isKeepPixels`).
    pixels: Option<Box<[f32]>>,
    empty: bool,
    /// The uploaded depth texture (`texture`), set for every tile that had
    /// depth when loaded.
    texture: Option<Texture>,
    /// Roof slope fitted from the depth at load (`roofs_` tilesets only).
    plane: Option<DepthPlane>,
}

impl TileDepthTexture {
    /// `new TileDepthTexture(tileset, tileIndex)`: no pixels, empty.
    fn new(tileset: &TilesetDepthTexture, index: i32) -> Self {
        TileDepthTexture {
            tileset: tileset.name.clone(),
            index,
            columns: tileset.columns,
            width: tileset.tile_width(),
            height: tileset.tile_height(),
            name: format!("{}_{}", tileset.name, index),
            pixels: None,
            empty: true,
            texture: None,
            plane: None,
        }
    }

    /// Name of the tileset this tile was cut from.
    pub fn tileset_name(&self) -> &str {
        &self.tileset
    }

    pub fn index(&self) -> i32 {
        self.index
    }

    pub fn column(&self) -> i32 {
        self.index % self.columns
    }

    pub fn row(&self) -> i32 {
        self.index / self.columns
    }

    /// `<tileset>_<index>`, the name of the sprite it belongs to.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn width(&self) -> i32 {
        self.width
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    /// `isEmpty()`: no pixel of the tile has depth.
    pub fn is_empty(&self) -> bool {
        self.empty
    }

    /// `getPixels()`.
    pub fn pixels(&self) -> Option<&[f32]> {
        self.pixels.as_deref()
    }

    /// `getPixel(x, y)`: -1 without pixels.
    pub fn pixel(&self, x: i32, y: i32) -> f32 {
        match &self.pixels {
            None => -1.0,
            Some(p) => p[(x + y * self.width) as usize],
        }
    }

    /// The roof plane fitted to the depth, for `roofs_` tiles that are planar.
    pub fn plane(&self) -> Option<DepthPlane> {
        self.plane
    }

    /// The uploaded texture, `None` for a tile that was empty when loaded.
    /// [`super::TileDepthTextureManager::texture_of`] substitutes the empty
    /// texture as `getTexture()` does.
    pub fn uploaded_texture(&self) -> Option<&Texture> {
        self.texture.as_ref()
    }

    /// Takes what the file says of the tile, and makes its texture
    /// (`updateGPUTexture`).
    fn take(&mut self, read: ReadTile, tm: &mut TextureManager) {
        self.empty = false;
        self.plane = read.plane;
        self.pixels = read.pixels;
        self.texture = Some(tm.texture_from_red(&format!("DEPTH_{}", self.name), read.red, DEPTH_TEXTURE_FLAGS));
    }
}

/// A tile read from its sheet by any thread.
struct ReadTile {
    pixels: Option<Box<[f32]>>,
    plane: Option<DepthPlane>,
    red: RedImage,
}

impl ReadTile {
    /// `load(pixels, bb, stride, left, top)`: reads the tile from an RGBA
    /// image: transparent pixels have no depth, the others take the blue
    /// channel. `None` for a tile without any.
    fn new(tileset: &str, (width, height): (i32, i32), rgba: &[u8], stride: usize, (left, top): (i32, i32), keep_pixels: bool) -> Option<Self> {
        let (w, h) = (width as usize, height as usize);
        let row = |y: usize| rgba[(top as usize + y) * stride + left as usize * 4..][..w * 4].as_chunks::<4>().0;
        if (0..h).all(|y| row(y).iter().all(|p| p[3] == 0)) {
            return None;
        }
        let pixels: Box<[f32]> = (0..h).flat_map(row).map(|p| if p[3] == 0 { -1.0 } else { p[2] as f32 / 255.0 }).collect();
        let roof = tileset.starts_with("roofs_");
        let plane = if roof { fit_depth_plane(width, height, &pixels) } else { None };
        let bytes = bytes_of(&pixels, w, !roof);
        Some(ReadTile { plane, red: RedImage::new(width, height, &bytes.values), pixels: keep_pixels.then_some(pixels) })
    }
}

/// The tiles of a sheet's file by their place in it, `None` the empty ones.
pub(super) struct ReadSheet(Vec<(usize, Option<ReadTile>)>);

/// What to read, for the thread that does it.
pub(super) struct Sheet {
    name: String,
    path: PathBuf,
    columns: i32,
    rows: i32,
    tile: (i32, i32),
}

impl Sheet {
    /// Decodes the file and reads every tile it covers.
    pub(super) fn read(&self, keep_pixels: bool) -> std::io::Result<ReadSheet> {
        let img = ImageData::from_png(BufReader::new(File::open(&self.path)?), false)?;
        Ok(self.cut(&img, keep_pixels))
    }

    fn cut(&self, img: &ImageData, keep_pixels: bool) -> ReadSheet {
        let (tw, th) = self.tile;
        let stride = 4 * img.width_hw as usize;
        let mut tiles = Vec::new();
        for row in 0..self.rows.min(img.height / th) {
            for col in 0..self.columns.min(img.width / tw) {
                let tile = ReadTile::new(&self.name, self.tile, &img.data.pixels, stride, (col * tw, row * th), keep_pixels);
                tiles.push(((col + row * self.columns) as usize, tile));
            }
        }
        ReadSheet(tiles)
    }
}

/// What `updateGPUTexture` uploads: one byte per pixel (`GL_RED`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DepthBytes {
    pub values: Vec<u8>,
    /// Recomputed `empty`: no pixel had depth.
    pub empty: bool,
}

/// The byte conversion of `updateGPUTexture`: pixels in the top 64 rows are
/// clamped behind the floor above (except in `roofs_` tilesets), depth is
/// stored as `floor(d * 255)` with 0 reserved for "no depth" (so real depth
/// 0 becomes 1).
pub fn depth_bytes(tile: &TileDepthTexture) -> DepthBytes {
    match &tile.pixels {
        Some(pixels) => bytes_of(pixels, tile.width as usize, !tile.tileset.starts_with("roofs_")),
        None => DepthBytes { values: vec![0; (tile.width * tile.height) as usize], empty: true },
    }
}

fn bytes_of(pixels: &[f32], w: usize, clamp: bool) -> DepthBytes {
    let mut values = vec![0u8; pixels.len()];
    let mut empty = true;
    for y in 0..pixels.len() / w {
        for x in 0..w {
            let i = x + y * w;
            let mut pixel = pixels[i];
            if pixel >= 0.0 && y < CLAMP_ROWS && clamp {
                pixel = clamp_pixel_to_upper_floor(x, y, pixel);
            }
            if pixel < 0.0 {
                values[i] = 0;
            } else {
                pixel = if pixel > 1.0 { 1.0 } else { pixel };
                let mut v = ((pixel * 255.0) as f64).floor() as i32 & 0xFF;
                if v == 0 {
                    v = 1;
                }
                values[i] = v as u8;
            }
            if pixel >= 0.0 && empty {
                empty = false;
            }
        }
    }
    DepthBytes { values, empty }
}

/// `TilesetDepthTexture`: the tiles of one `DEPTH_<name>.png`.
#[derive(Clone, Debug)]
pub struct TilesetDepthTexture {
    name: Rc<str>,
    columns: i32,
    rows: i32,
    is_2x: bool,
    /// Every tile slot. The original creates tiles on first use
    /// (`getOrCreateTile`); here every slot holds a tile from the start, an
    /// empty one until loaded, which no caller can tell apart.
    tiles: Vec<Rc<TileDepthTexture>>,
    /// `getAbsoluteFileName()`.
    path: PathBuf,
}

impl TilesetDepthTexture {
    /// `new TilesetDepthTexture(owner, name, columns, rows, b2x)`, with the
    /// owner's media directory.
    pub fn new(media_dir: &Path, name: &str, columns: i32, rows: i32, is_2x: bool) -> Self {
        let mut t = TilesetDepthTexture {
            name: Rc::from(name),
            columns,
            rows,
            is_2x,
            tiles: Vec::new(),
            path: media_dir.join("depthmaps").join(format!("DEPTH_{name}.png")),
        };
        t.tiles = (0..columns * rows).map(|i| Rc::new(TileDepthTexture::new(&t, i))).collect();
        t
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn columns(&self) -> i32 {
        self.columns
    }

    pub fn rows(&self) -> i32 {
        self.rows
    }

    pub fn is_2x(&self) -> bool {
        self.is_2x
    }

    pub fn tile_width(&self) -> i32 {
        TILE_WIDTH_1X * if self.is_2x { 2 } else { 1 }
    }

    pub fn tile_height(&self) -> i32 {
        TILE_HEIGHT_1X * if self.is_2x { 2 } else { 1 }
    }

    pub fn width(&self) -> i32 {
        self.columns * self.tile_width()
    }

    pub fn height(&self) -> i32 {
        self.rows * self.tile_height()
    }

    pub fn tile_count(&self) -> i32 {
        self.columns * self.rows
    }

    /// `getRelativeFileName()`.
    pub fn relative_file_name(&self) -> String {
        format!("media/depthmaps/DEPTH_{}.png", self.name)
    }

    /// `getAbsoluteFileName()`.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `fileExists()`.
    pub fn file_exists(&self) -> bool {
        self.path.exists()
    }

    /// `getOrCreateTile(index)`: `None` outside the sheet.
    pub fn tile(&self, index: i32) -> Option<&Rc<TileDepthTexture>> {
        if index < 0 || index >= self.tile_count() {
            return None;
        }
        self.tiles.get(index as usize)
    }

    /// `getOrCreateTile(col, row)`.
    pub fn tile_at(&self, col: i32, row: i32) -> Option<&Rc<TileDepthTexture>> {
        self.tile(col + row * self.columns)
    }

    /// Every tile slot, in index order.
    pub fn tiles(&self) -> &[Rc<TileDepthTexture>] {
        &self.tiles
    }

    /// `isEmpty()`.
    pub fn is_empty(&self) -> bool {
        self.tiles.iter().all(|t| t.is_empty())
    }

    /// `load()`: decodes the sheet and loads every tile it covers; tiles
    /// outside the image stay empty. A file that cannot be decoded leaves
    /// the tileset as it is (the original logs it).
    pub fn load(&mut self, tm: &mut TextureManager, keep_pixels: bool) -> std::io::Result<()> {
        let read = self.sheet().read(keep_pixels)?;
        self.take(read, tm);
        Ok(())
    }

    /// What [`Self::load`] reads.
    pub(super) fn sheet(&self) -> Sheet {
        Sheet { name: self.name.to_string(), path: self.path.clone(), columns: self.columns, rows: self.rows, tile: (self.tile_width(), self.tile_height()) }
    }

    pub(super) fn take(&mut self, read: ReadSheet, tm: &mut TextureManager) {
        for (i, read) in read.0 {
            let mut tile = TileDepthTexture::new(self, i as i32);
            if let Some(read) = read {
                tile.take(read, tm);
            }
            self.tiles[i] = Rc::new(tile);
        }
    }

    /// `load()` from an image already decoded.
    pub fn load_image(&mut self, img: &ImageData, tm: &mut TextureManager, keep_pixels: bool) {
        let read = self.sheet().cut(img, keep_pixels);
        self.take(read, tm);
    }

    /// `reload()`: `load()` when the file exists.
    pub fn reload(&mut self, tm: &mut TextureManager, keep_pixels: bool) -> std::io::Result<()> {
        if self.file_exists() {
            self.load(tm, keep_pixels)?;
        }
        Ok(())
    }

    /// `mergeTileset(other)`: fills this tileset's empty tiles with the
    /// other's non-empty ones (sharing them), over the overlapping columns
    /// and rows.
    pub fn merge_tileset(&mut self, other: &TilesetDepthTexture) {
        let rows = self.rows.min(other.rows);
        let columns = self.columns.min(other.columns);
        for row in 0..rows {
            for col in 0..columns {
                let i_self = (col + row * self.columns) as usize;
                let i_other = (col + row * other.columns) as usize;
                if !self.tiles[i_self].is_empty() || other.tiles[i_other].is_empty() {
                    continue;
                }
                self.tiles[i_self] = other.tiles[i_other].clone();
            }
        }
    }
}
