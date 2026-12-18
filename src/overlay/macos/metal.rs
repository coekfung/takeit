use std::collections::HashMap;
use std::mem::{size_of, size_of_val};
use std::ptr::NonNull;

use anyhow::{Context, Result, bail};
use egui::{ImageData, TextureFilter, TextureId, TextureWrapMode, TexturesDelta};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLBuffer, MTLClearColor, MTLCommandBuffer,
    MTLCommandEncoder, MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLIndexType,
    MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType,
    MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLResourceOptions, MTLSamplerAddressMode, MTLSamplerDescriptor,
    MTLSamplerMinMagFilter, MTLSamplerState, MTLScissorRect, MTLSize, MTLStoreAction, MTLTexture,
    MTLTextureDescriptor, MTLTextureUsage, MTLViewport,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};

use crate::capture::MonitorGeometry;
use crate::overlay::OverlayFrame;
use crate::overlay::gpu::{BgUniforms, EguiBatch, GpuVertex, SamplerKey, color32_as_bytes};

const SHADER_SOURCE: &str = include_str!("shader.metal");

#[repr(C)]
#[derive(Clone, Copy)]
struct EguiUniforms {
    screen_size: [f32; 2],
}

struct EguiTexture {
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    sampler_key: SamplerKey,
}

pub(super) struct MetalRenderer {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    bg_pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    egui_pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    nearest_sampler: Retained<ProtocolObject<dyn MTLSamplerState>>,
    samplers: HashMap<SamplerKey, Retained<ProtocolObject<dyn MTLSamplerState>>>,
    textures: HashMap<TextureId, EguiTexture>,
}

impl MetalRenderer {
    pub(super) fn new() -> Result<Self> {
        let device = MTLCreateSystemDefaultDevice().context("Metal device unavailable")?;
        let queue = device
            .newCommandQueue()
            .context("failed to create Metal command queue")?;

        let source = NSString::from_str(SHADER_SOURCE);
        let library = device
            .newLibraryWithSource_options_error(&source, None)
            .map_err(|err| anyhow::anyhow!("failed to compile Metal shaders: {err}"))?;

        let bg_pipeline = build_pipeline(&device, &library, "bg_vs", "bg_fs", false)?;
        let egui_pipeline = build_pipeline(&device, &library, "egui_vs", "egui_fs", true)?;
        let nearest_sampler = create_sampler(&device, SamplerKey::NEAREST_CLAMP)?;

        Ok(Self {
            device,
            queue,
            bg_pipeline,
            egui_pipeline,
            nearest_sampler,
            samplers: HashMap::new(),
            textures: HashMap::new(),
        })
    }

    pub(super) fn device(&self) -> &ProtocolObject<dyn MTLDevice> {
        &self.device
    }

    pub(super) fn upload_screenshot(
        &self,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
        let texture = create_rgba_texture(&self.device, width as usize, height as usize)?;
        upload_region(&texture, 0, 0, width as usize, height as usize, rgba);
        Ok(texture)
    }

    pub(super) fn render(
        &mut self,
        layer: &CAMetalLayer,
        screenshot: &ProtocolObject<dyn MTLTexture>,
        geometry: MonitorGeometry,
        mut frame: OverlayFrame,
    ) -> Result<()> {
        if let Err(err) = self.apply_textures_delta(&mut frame.textures_delta) {
            frame.textures_delta.clear();
            return Err(err);
        }

        let result = autoreleasepool(|_| -> Result<()> {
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

            let (logical_w, logical_h) = geometry.logical_size();
            let bg_uniforms = BgUniforms::new(
                [logical_w, logical_h],
                frame.dim_opacity,
                frame.selection_rect,
            );

            encoder.setRenderPipelineState(&self.bg_pipeline);
            encoder.setScissorRect(MTLScissorRect {
                x: 0,
                y: 0,
                width: fb_width,
                height: fb_height,
            });
            unsafe {
                encoder.setFragmentBytes_length_atIndex(
                    NonNull::from(&bg_uniforms).cast(),
                    size_of::<BgUniforms>(),
                    0,
                );
                encoder.setFragmentTexture_atIndex(Some(screenshot), 0);
                encoder.setFragmentSamplerState_atIndex(Some(&self.nearest_sampler), 0);
                encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
            }

            self.draw_egui(
                &encoder,
                fb_width as u32,
                fb_height as u32,
                [logical_w, logical_h],
                frame.pixels_per_point,
                &frame.primitives,
            )?;

            encoder.endEncoding();
            command_buffer.presentDrawable(ProtocolObject::from_ref(&*drawable));
            command_buffer.commit();
            Ok(())
        });

        for id in frame.textures_delta.free.drain() {
            self.textures.remove(&id);
        }
        result
    }

    fn draw_egui(
        &self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        fb_width: u32,
        fb_height: u32,
        screen_size: [f32; 2],
        pixels_per_point: f32,
        primitives: &[egui::ClippedPrimitive],
    ) -> Result<()> {
        let batch = EguiBatch::build(primitives, pixels_per_point, fb_width, fb_height);
        if batch.draws.is_empty() {
            return Ok(());
        }

        let vertex_buf = upload_buffer(&self.device, &batch.vertices, "vertex")?;
        let index_buf = upload_buffer(&self.device, &batch.indices, "index")?;
        let uniforms = EguiUniforms { screen_size };

        encoder.setRenderPipelineState(&self.egui_pipeline);
        unsafe {
            encoder.setVertexBytes_length_atIndex(
                NonNull::from(&uniforms).cast(),
                size_of::<EguiUniforms>(),
                1,
            );
        }

        for cmd in batch.draws {
            let Some(entry) = self.textures.get(&cmd.texture_id) else {
                continue;
            };
            let Some(sampler) = self.samplers.get(&entry.sampler_key) else {
                continue;
            };
            let [min_x, min_y, max_x, max_y] = cmd.scissor;
            encoder.setScissorRect(MTLScissorRect {
                x: min_x as usize,
                y: min_y as usize,
                width: (max_x - min_x) as usize,
                height: (max_y - min_y) as usize,
            });
            unsafe {
                encoder.setVertexBuffer_offset_atIndex(
                    Some(&vertex_buf),
                    cmd.vertex_offset * size_of::<GpuVertex>(),
                    0,
                );
                encoder.setFragmentTexture_atIndex(Some(&entry.texture), 0);
                encoder.setFragmentSamplerState_atIndex(Some(sampler), 0);
                encoder.drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset(
                    MTLPrimitiveType::Triangle,
                    cmd.index_count,
                    MTLIndexType::UInt32,
                    &index_buf,
                    cmd.index_offset * size_of::<u32>(),
                );
            }
        }

        Ok(())
    }

    fn apply_textures_delta(&mut self, delta: &mut TexturesDelta) -> Result<()> {
        for (id, deltas) in delta.set.drain() {
            for image_delta in deltas {
                let ImageData::Color(image) = image_delta.image;
                let [width, height] = image.resolution();
                let bytes = color32_as_bytes(image.pixels());
                let sampler_key = SamplerKey::from(image_delta.options);
                if !self.samplers.contains_key(&sampler_key) {
                    let sampler = create_sampler(&self.device, sampler_key)?;
                    self.samplers.insert(sampler_key, sampler);
                }

                if let Some([x, y]) = image_delta.pos
                    && let Some(existing) = self.textures.get_mut(&id)
                {
                    upload_region(&existing.texture, x, y, width, height, bytes);
                    existing.sampler_key = sampler_key;
                } else {
                    let texture = create_rgba_texture(&self.device, width, height)?;
                    upload_region(&texture, 0, 0, width, height, bytes);
                    self.textures.insert(
                        id,
                        EguiTexture {
                            texture,
                            sampler_key,
                        },
                    );
                }
            }
        }
        Ok(())
    }
}

fn upload_buffer<T>(
    device: &ProtocolObject<dyn MTLDevice>,
    data: &[T],
    kind: &str,
) -> Result<Retained<ProtocolObject<dyn MTLBuffer>>> {
    unsafe {
        device.newBufferWithBytes_length_options(
            NonNull::new(data.as_ptr().cast_mut().cast()).unwrap(),
            size_of_val(data),
            MTLResourceOptions::StorageModeShared,
        )
    }
    .with_context(|| format!("failed to allocate Metal {kind} buffer"))
}

fn build_pipeline(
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

fn create_rgba_texture(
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

fn upload_region(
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

fn create_sampler(
    device: &ProtocolObject<dyn MTLDevice>,
    key: SamplerKey,
) -> Result<Retained<ProtocolObject<dyn MTLSamplerState>>> {
    let filter = |f| match f {
        TextureFilter::Nearest => MTLSamplerMinMagFilter::Nearest,
        TextureFilter::Linear => MTLSamplerMinMagFilter::Linear,
    };
    let address = match key.wrap_mode {
        TextureWrapMode::ClampToEdge => MTLSamplerAddressMode::ClampToEdge,
        TextureWrapMode::Repeat => MTLSamplerAddressMode::Repeat,
        TextureWrapMode::MirroredRepeat => MTLSamplerAddressMode::MirrorRepeat,
    };
    let desc = MTLSamplerDescriptor::new();
    desc.setMinFilter(filter(key.min_filter));
    desc.setMagFilter(filter(key.mag_filter));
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
