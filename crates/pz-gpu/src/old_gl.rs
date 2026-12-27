//! Compressed textures on an OpenGL before 4.2: what Windows gives the
//! graphics of Intel's processors of 2012. They have no `glTexStorage2D`,
//! and without it wgpu asks `glTexImage2D` for a compressed format with 0 as
//! the kind of its pixels. That is an error nobody hears of, the texture has
//! no pixels, and all the world is black.

use std::num::NonZeroU32;

use glow::HasContext;
use wgpu::hal::{self, api::Gles};

/// A `BC3` texture of `desc` with its `levels`, or `None` where wgpu's own
/// works.
pub(crate) fn compressed(device: &wgpu::Device, desc: &wgpu::TextureDescriptor<'_>, levels: &[Vec<u8>]) -> Option<wgpu::Texture> {
    debug_assert_eq!(desc.format, wgpu::TextureFormat::Bc3RgbaUnorm);
    let to_sample = wgpu::TextureUses::RESOURCE | wgpu::TextureUses::COPY_DST;
    // Safety: the texture is made here as `desc` says, with all its levels,
    // and is wgpu's from then on.
    unsafe {
        let texture = {
            let device = device.as_hal::<Gles>()?;
            let name = {
                let gl = device.context().lock();
                let v = gl.version();
                if v.is_embedded || (v.major, v.minor) >= (4, 2) {
                    return None;
                }
                let texture = gl.create_texture().ok()?;
                gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
                for (i, level) in levels.iter().enumerate() {
                    let side = |n: u32| (n >> i).max(1) as i32;
                    let (w, h) = (side(desc.size.width), side(desc.size.height));
                    gl.compressed_tex_image_2d(glow::TEXTURE_2D, i as i32, glow::COMPRESSED_RGBA_S3TC_DXT5_EXT as i32, w, h, 0, level.len() as i32, level);
                }
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, levels.len() as i32 - 1);
                gl.bind_texture(glow::TEXTURE_2D, None);
                texture.0
            };
            let desc = hal::TextureDescriptor {
                label: desc.label,
                size: desc.size,
                mip_level_count: desc.mip_level_count,
                sample_count: desc.sample_count,
                dimension: desc.dimension,
                format: desc.format,
                usage: to_sample,
                memory_flags: hal::MemoryFlags::empty(),
                view_formats: Vec::new(),
            };
            device.texture_from_raw(NonZeroU32::from(name), &desc, None)
        };
        Some(device.create_texture_from_hal::<Gles>(texture, desc, wgpu::TextureUses::RESOURCE))
    }
}
