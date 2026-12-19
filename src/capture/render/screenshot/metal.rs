use anyhow::{Context, Result};
use egui::TextureOptions;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLDevice, MTLLibrary, MTLPrimitiveType, MTLRenderCommandEncoder, MTLRenderPipelineState,
    MTLSamplerState, MTLTexture,
};

use crate::capture::CapturedMonitor;
use crate::capture::render::metal::{
    build_pipeline, create_rgba_texture, create_sampler, upload_region,
};

/// Compiled while capture runs. The texture arrives when the monitor is attached.
pub struct ScreenshotPipeline {
    state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    sampler: Retained<ProtocolObject<dyn MTLSamplerState>>,
    texture: Option<Retained<ProtocolObject<dyn MTLTexture>>>,
}

impl ScreenshotPipeline {
    pub fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
    ) -> Result<Self> {
        Ok(Self {
            state: build_pipeline(device, library, "bg_vs", "bg_fs", false)?,
            sampler: create_sampler(device, TextureOptions::NEAREST)?,
            texture: None,
        })
    }

    pub fn upload(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        monitor: &CapturedMonitor,
    ) -> Result<()> {
        let width = monitor.geometry.pixel_width as usize;
        let height = monitor.geometry.pixel_height as usize;
        let texture = create_rgba_texture(device, width, height)?;
        upload_region(&texture, 0, 0, width, height, &monitor.rgba);
        self.texture = Some(texture);
        Ok(())
    }

    pub fn draw(&self, encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>) -> Result<()> {
        let texture = self.texture.as_deref().context("screenshot not uploaded")?;
        encoder.setRenderPipelineState(&self.state);
        unsafe {
            encoder.setFragmentTexture_atIndex(Some(texture), 0);
            encoder.setFragmentSamplerState_atIndex(Some(&self.sampler), 0);
            encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
        }
        Ok(())
    }
}
