use anyhow::{Context, Result, bail};
use egui::TextureOptions;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLDevice, MTLLibrary, MTLPixelFormat, MTLPrimitiveType, MTLRenderCommandEncoder,
    MTLRenderPipelineState, MTLSamplerState, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};

use super::{build_pipeline, create_sampler};

/// Compiled while capture runs. The zero-copy IOSurface texture binds when capture completes.
pub(super) struct ScreenshotPipeline {
    state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    sampler: Retained<ProtocolObject<dyn MTLSamplerState>>,
    texture: Option<Retained<ProtocolObject<dyn MTLTexture>>>,
}

impl ScreenshotPipeline {
    pub(super) fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
    ) -> Result<Self> {
        Ok(Self {
            state: build_pipeline(device, library, "bg_vs", "bg_fs", false)?,
            sampler: create_sampler(device, TextureOptions::NEAREST)?,
            texture: None,
        })
    }

    pub(super) fn bind_iosurface(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        surface: &IOSurfaceRef,
    ) -> Result<()> {
        let width = surface.width();
        let height = surface.height();
        if width == 0 || height == 0 {
            bail!("cannot bind empty IOSurface");
        }
        let desc = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                width,
                height,
                false,
            )
        };
        desc.setUsage(MTLTextureUsage::ShaderRead);
        let texture = device
            .newTextureWithDescriptor_iosurface_plane(&desc, surface, 0)
            .context("failed to bind IOSurface as Metal texture")?;
        self.texture = Some(texture);
        Ok(())
    }

    pub(super) fn draw(&self, encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>) -> Result<()> {
        let texture = self.texture.as_deref().context("screenshot not bound")?;
        encoder.setRenderPipelineState(&self.state);
        unsafe {
            encoder.setFragmentTexture_atIndex(Some(texture), 0);
            encoder.setFragmentSamplerState_atIndex(Some(&self.sampler), 0);
            encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
        }
        Ok(())
    }
}
