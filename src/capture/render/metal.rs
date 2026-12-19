use std::ptr::NonNull;

use anyhow::{Context, Result, bail};
use egui::{TextureFilter, TextureOptions, TextureWrapMode};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLClearColor, MTLCommandBuffer, MTLCommandEncoder,
    MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLLibrary, MTLLoadAction, MTLOrigin,
    MTLPixelFormat, MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLSamplerAddressMode, MTLSamplerDescriptor, MTLSamplerMinMagFilter,
    MTLSamplerState, MTLScissorRect, MTLSize, MTLStoreAction, MTLTexture, MTLTextureDescriptor,
    MTLTextureUsage, MTLViewport,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};

use super::EguiFrame;
use super::egui::metal::EguiPipeline;
use super::screenshot::metal::ScreenshotPipeline;
use crate::capture::CapturedMonitor;

// Compile both shaders in one Metal library during capture.
const SHADER_SOURCE: &str = concat!(
    include_str!("screenshot/screenshot.metal"),
    "\n",
    include_str!("egui/egui.metal")
);

pub struct MetalRenderer {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    screenshot: ScreenshotPipeline,
    egui: EguiPipeline,
}

impl MetalRenderer {
    pub fn new() -> Result<Self> {
        let device = MTLCreateSystemDefaultDevice().context("Metal device unavailable")?;
        let queue = device
            .newCommandQueue()
            .context("failed to create Metal command queue")?;

        let source = NSString::from_str(SHADER_SOURCE);
        let library = device
            .newLibraryWithSource_options_error(&source, None)
            .map_err(|err| anyhow::anyhow!("failed to compile Metal shaders: {err}"))?;

        Ok(Self {
            screenshot: ScreenshotPipeline::new(&device, &library)?,
            egui: EguiPipeline::new(&device, &library)?,
            device,
            queue,
        })
    }

    pub fn device(&self) -> &ProtocolObject<dyn MTLDevice> {
        &self.device
    }

    pub fn upload_screenshot(&mut self, monitor: &CapturedMonitor) -> Result<()> {
        self.screenshot.upload(&self.device, monitor)
    }

    pub fn render(&mut self, layer: &CAMetalLayer, mut frame: EguiFrame) -> Result<()> {
        let result = autoreleasepool(|_| {
            self.egui
                .update_textures(&self.device, &mut frame.textures_delta)?;
            self.draw_frame(layer, |encoder, size| {
                self.screenshot.draw(encoder)?;
                self.egui.draw(&self.device, encoder, size, &frame)
            })
        });
        self.egui.free_textures(&mut frame.textures_delta);
        result
    }

    /// End encoding on every path, but only present a complete frame.
    fn draw_frame(
        &self,
        layer: &CAMetalLayer,
        draw: impl FnOnce(&ProtocolObject<dyn MTLRenderCommandEncoder>, [u32; 2]) -> Result<()>,
    ) -> Result<()> {
        let Some(drawable) = layer.nextDrawable() else {
            return Ok(());
        };
        let target = drawable.texture();
        let fb_width = target.width();
        let fb_height = target.height();
        if fb_width == 0 || fb_height == 0 {
            return Ok(());
        }

        let command_buffer = self
            .queue
            .commandBuffer()
            .context("failed to create Metal command buffer")?;

        let pass = MTLRenderPassDescriptor::renderPassDescriptor();
        let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setTexture(Some(&target));
        attachment.setLoadAction(MTLLoadAction::Clear);
        attachment.setStoreAction(MTLStoreAction::Store);
        attachment.setClearColor(MTLClearColor {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 1.0,
        });

        let encoder = command_buffer
            .renderCommandEncoderWithDescriptor(&pass)
            .context("failed to create Metal render encoder")?;

        encoder.setViewport(MTLViewport {
            originX: 0.0,
            originY: 0.0,
            width: fb_width as f64,
            height: fb_height as f64,
            znear: 0.0,
            zfar: 1.0,
        });

        encoder.setScissorRect(MTLScissorRect {
            x: 0,
            y: 0,
            width: fb_width,
            height: fb_height,
        });
        let result = draw(&encoder, [fb_width as u32, fb_height as u32]);
        encoder.endEncoding();
        result?;
        command_buffer.presentDrawable(ProtocolObject::from_ref(&*drawable));
        command_buffer.commit();
        Ok(())
    }
}

pub(super) fn build_pipeline(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    vs_name: &str,
    fs_name: &str,
    blend: bool,
) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
    let vs = library
        .newFunctionWithName(&NSString::from_str(vs_name))
        .with_context(|| format!("missing Metal shader function {vs_name}"))?;
    let fs = library
        .newFunctionWithName(&NSString::from_str(fs_name))
        .with_context(|| format!("missing Metal shader function {fs_name}"))?;

    let desc = MTLRenderPipelineDescriptor::new();
    desc.setVertexFunction(Some(&vs));
    desc.setFragmentFunction(Some(&fs));

    let color = unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) };
    color.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    if blend {
        color.setBlendingEnabled(true);
        color.setRgbBlendOperation(MTLBlendOperation::Add);
        color.setSourceRGBBlendFactor(MTLBlendFactor::One);
        color.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        color.setAlphaBlendOperation(MTLBlendOperation::Add);
        color.setSourceAlphaBlendFactor(MTLBlendFactor::OneMinusDestinationAlpha);
        color.setDestinationAlphaBlendFactor(MTLBlendFactor::One);
    }

    device
        .newRenderPipelineStateWithDescriptor_error(&desc)
        .map_err(|err| {
            anyhow::anyhow!("failed to build Metal pipeline ({vs_name}/{fs_name}): {err}")
        })
}

pub(super) fn create_rgba_texture(
    device: &ProtocolObject<dyn MTLDevice>,
    width: usize,
    height: usize,
) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
    if width == 0 || height == 0 {
        bail!("cannot create empty Metal texture");
    }
    let desc = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            MTLPixelFormat::RGBA8Unorm,
            width,
            height,
            false,
        )
    };
    desc.setUsage(MTLTextureUsage::ShaderRead);
    device
        .newTextureWithDescriptor(&desc)
        .context("failed to allocate Metal texture")
}

pub(super) fn upload_region(
    texture: &ProtocolObject<dyn MTLTexture>,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    rgba: &[u8],
) {
    let region = objc2_metal::MTLRegion {
        origin: MTLOrigin { x, y, z: 0 },
        size: MTLSize {
            width,
            height,
            depth: 1,
        },
    };
    unsafe {
        texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
            region,
            0,
            NonNull::new(rgba.as_ptr().cast_mut().cast()).unwrap(),
            width * 4,
        );
    }
}

pub(super) fn create_sampler(
    device: &ProtocolObject<dyn MTLDevice>,
    options: TextureOptions,
) -> Result<Retained<ProtocolObject<dyn MTLSamplerState>>> {
    let filter = |f| match f {
        TextureFilter::Nearest => MTLSamplerMinMagFilter::Nearest,
        TextureFilter::Linear => MTLSamplerMinMagFilter::Linear,
    };
    let address = match options.wrap_mode {
        TextureWrapMode::ClampToEdge => MTLSamplerAddressMode::ClampToEdge,
        TextureWrapMode::Repeat => MTLSamplerAddressMode::Repeat,
        TextureWrapMode::MirroredRepeat => MTLSamplerAddressMode::MirrorRepeat,
    };
    let desc = MTLSamplerDescriptor::new();
    desc.setMinFilter(filter(options.minification));
    desc.setMagFilter(filter(options.magnification));
    desc.setSAddressMode(address);
    desc.setTAddressMode(address);
    device
        .newSamplerStateWithDescriptor(&desc)
        .context("failed to create Metal sampler state")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metal_shader_and_pipelines_compile() {
        if MTLCreateSystemDefaultDevice().is_some() {
            MetalRenderer::new().expect("Metal shaders and pipelines should compile");
        }
    }
}
