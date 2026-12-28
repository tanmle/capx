//! wgpu setup shared by every CapX window, tuned for a small footprint.

use std::sync::Arc;

use eframe::{egui_wgpu, wgpu};

/// Views the device may bind at once. wgpu's default of one million makes the
/// DX12 backend reserve a descriptor heap that large up front.
const MAX_BOUND_VIEWS: u32 = 65_536;

/// egui-wgpu's defaults, except: prefer the integrated GPU, favour low memory
/// use over allocation speed, cap the bound-view limit, and queue at most one
/// frame ahead of the display so input reaches the screen a frame sooner.
/// `WGPU_POWER_PREF` and `WGPU_BACKEND` still override the adapter choice.
pub fn wgpu_options() -> egui_wgpu::WgpuConfiguration {
    let defaults = egui_wgpu::WgpuSetupCreateNew::default();
    let default_device = Arc::clone(&defaults.device_descriptor);
    let setup = egui_wgpu::WgpuSetupCreateNew {
        power_preference: wgpu::PowerPreference::from_env()
            .unwrap_or(wgpu::PowerPreference::LowPower),
        device_descriptor: Arc::new(move |adapter| {
            let mut desc = default_device(adapter);
            desc.memory_hints = wgpu::MemoryHints::MemoryUsage;
            desc.required_limits.max_non_sampler_bindings =
                MAX_BOUND_VIEWS.min(adapter.limits().max_non_sampler_bindings);
            desc
        }),
        ..defaults
    };
    egui_wgpu::WgpuConfiguration {
        wgpu_setup: setup.into(),
        desired_maximum_frame_latency: Some(1),
        ..Default::default()
    }
}
