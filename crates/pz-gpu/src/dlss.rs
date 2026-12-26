//! NVIDIA DLSS Super Resolution, for [`crate::temporal`].
//!
//! Only with the `dlss` feature, which needs NVIDIA's SDK to build: nothing
//! of NVIDIA's is part of this repository (see `docs/CUARENTENA.md`). It
//! works through Vulkan, on NVIDIA RTX cards, with `nvngx_dlss.dll` next to
//! the program.

use crate::temporal::UpscaleQuality;

/// Why DLSS cannot be used here.
pub type Unavailable = String;

#[cfg(not(feature = "dlss"))]
mod with {
    use super::*;

    pub enum Dlss {}

    pub fn instance() -> Result<wgpu::Instance, Unavailable> {
        Err("this build does not have it".into())
    }

    pub fn device(_: &wgpu::Adapter, _: &wgpu::DeviceDescriptor<'_>) -> Result<(wgpu::Device, wgpu::Queue), Unavailable> {
        instance().map(|_| unreachable!())
    }

    impl Dlss {
        pub fn new(_: &wgpu::Adapter, _: &wgpu::Device, _: UpscaleQuality) -> Result<Self, Unavailable> {
            instance().map(|_| unreachable!())
        }
    }

    impl crate::temporal::Upscaler for Dlss {
        fn prepare(&mut self, _: &wgpu::Device, _: &wgpu::Queue, _: [u32; 2]) -> Result<[u32; 2], String> {
            match *self {}
        }
        fn upscale(&mut self, _: &wgpu::Device, _: &mut wgpu::CommandEncoder, _: crate::temporal::Inputs<'_>) -> Result<Option<wgpu::CommandBuffer>, String> {
            match *self {}
        }
    }
}

#[cfg(feature = "dlss")]
mod with {
    use std::sync::{Arc, Mutex};

    use dlss_wgpu::super_resolution::{DlssSuperResolution, DlssSuperResolutionExposure, DlssSuperResolutionRenderParameters};
    use dlss_wgpu::{DlssFeatureFlags, DlssPerfQualityMode, DlssSdk, FeatureSupport};

    use super::*;
    use crate::temporal::{Inputs, Upscaler};

    /// This program, for NVIDIA's libraries.
    const PROJECT: uuid::Uuid = uuid::Uuid::from_u128(0x2f6b_1f0e_6a3c_4c1b_9d57_0e5a_41c8_7d23);

    pub struct Dlss {
        // Before the SDK, which must be the last to go.
        context: Option<DlssSuperResolution>,
        sdk: Arc<Mutex<DlssSdk>>,
        adapter: wgpu::Adapter,
        quality: DlssPerfQualityMode,
    }

    fn supported(support: FeatureSupport) -> Result<(), Unavailable> {
        support.super_resolution_supported.then_some(()).ok_or_else(|| "the driver lacks a Vulkan extension it needs".into())
    }

    /// A Vulkan instance with what DLSS asks of it.
    pub fn instance() -> Result<wgpu::Instance, Unavailable> {
        let mut support = FeatureSupport::default();
        let descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        let instance = dlss_wgpu::create_instance(PROJECT, &descriptor, &mut support).map_err(|e| e.to_string())?;
        supported(support)?;
        Ok(instance)
    }

    pub fn device(adapter: &wgpu::Adapter, descriptor: &wgpu::DeviceDescriptor<'_>) -> Result<(wgpu::Device, wgpu::Queue), Unavailable> {
        let info = adapter.get_info();
        if info.vendor != 0x10DE {
            return Err(format!("it needs an NVIDIA RTX card, and this is a {}", info.name));
        }
        let mut support = FeatureSupport::default();
        let limits = descriptor.required_limits.clone();
        let device = dlss_wgpu::request_device(PROJECT, adapter, descriptor, &mut support, Some(limits)).map_err(|e| e.to_string())?;
        supported(support)?;
        Ok(device)
    }

    impl Dlss {
        pub fn new(adapter: &wgpu::Adapter, device: &wgpu::Device, quality: UpscaleQuality) -> Result<Self, Unavailable> {
            let sdk = DlssSdk::new(PROJECT, device.clone()).map_err(|e| e.to_string())?;
            let quality = match quality {
                UpscaleQuality::Native => DlssPerfQualityMode::Dlaa,
                UpscaleQuality::Quality => DlssPerfQualityMode::Quality,
                UpscaleQuality::Balanced => DlssPerfQualityMode::Balanced,
                UpscaleQuality::Performance => DlssPerfQualityMode::Performance,
                UpscaleQuality::UltraPerformance => DlssPerfQualityMode::UltraPerformance,
            };
            Ok(Dlss { context: None, sdk, adapter: adapter.clone(), quality })
        }
    }

    impl Upscaler for Dlss {
        fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, size: [u32; 2]) -> Result<[u32; 2], String> {
            self.context = None;
            // The motion has the size of the image. The colours are those of
            // the screen, not of a high dynamic range.
            let flags = DlssFeatureFlags::LowResolutionMotionVectors;
            let context = DlssSuperResolution::new(size, self.quality, flags, self.sdk.clone(), device, queue).map_err(|e| e.to_string())?;
            let render = context.render_resolution();
            self.context = Some(context);
            Ok(render)
        }

        fn upscale(&mut self, _: &wgpu::Device, enc: &mut wgpu::CommandEncoder, inputs: Inputs<'_>) -> Result<Option<wgpu::CommandBuffer>, String> {
            let context = self.context.as_mut().ok_or("not prepared")?;
            let parameters = DlssSuperResolutionRenderParameters {
                color: inputs.color,
                depth: inputs.depth,
                motion_vectors: inputs.motion,
                exposure: DlssSuperResolutionExposure::Automatic,
                bias: None,
                dlss_output: inputs.output,
                reset: inputs.reset,
                jitter_offset: inputs.jitter,
                partial_texture_size: Some([inputs.color.texture().width(), inputs.color.texture().height()]),
                motion_vector_scale: None,
            };
            context.render(parameters, enc, &self.adapter).map(Some).map_err(|e| e.to_string())
        }
    }
}

pub use with::{device, instance, Dlss};
