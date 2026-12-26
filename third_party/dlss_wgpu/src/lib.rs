//! NVIDIA DLSS Super Resolution for `wgpu`, through Vulkan.
//!
//! 1. [`create_instance`] and [`request_device`] make the instance and the
//!    device with the extensions DLSS needs; [`FeatureSupport`] says if the
//!    machine has them.
//! 2. One [`DlssSdk`] a program.
//! 3. One [`super_resolution::DlssSuperResolution`] for each output size and
//!    quality, whose `render` returns commands to submit right after the
//!    encoder it was given.

mod feature_info;
mod initialization;
mod nvsdk_ngx;
mod sdk;
/// DLSS Super Resolution.
pub mod super_resolution;

pub use initialization::{create_instance, request_device, FeatureSupport, InitializationError};
pub use nvsdk_ngx::{DlssError, DlssFeatureFlags, DlssPerfQualityMode};
pub use sdk::DlssSdk;
