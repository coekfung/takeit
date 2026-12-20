use std::ptr::NonNull;

use anyhow::{Context, Result, anyhow, bail};
use dispatch2::DispatchData;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLBuffer, MTLClearColor, MTLCommandBuffer,
    MTLCommandEncoder, MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLFunction,
    MTLIndexType, MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType,
    MTLRegion, MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLResourceOptions, MTLSamplerAddressMode, MTLSamplerDescriptor,
    MTLSamplerMinMagFilter, MTLSamplerState, MTLScissorRect, MTLSize, MTLStoreAction, MTLTexture,
    MTLTextureDescriptor, MTLTextureUsage, MTLVertexDescriptor, MTLVertexFormat,
    MTLVertexStepFunction, MTLViewport,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};

use crate::{
    AddressMode, Bindings, BlendFactor, BlendOp, BufferDesc, BufferId, BufferUsage, FilterMode,
    Gpu, IndexType, PassAction, PipelineDesc, PipelineId, PixelFormat, Pool, RenderPass,
    SamplerDesc, SamplerId, ScissorRect, ShaderDesc, ShaderId, ShaderStage, TextureDesc, TextureId,
    VertexFormat, clamp_scissor, validate_texture_bounds, validate_texture_bytes,
};

/// Metal vertex buffer table offset so uniform slots `0..8` match HLSL `register(b0..b7)`.
const VERTEX_BUFFER_BASE: usize = 8;
const MAX_INLINE_UNIFORM_BYTES: usize = 4096;

struct MetalShader {
    vs: Retained<ProtocolObject<dyn MTLFunction>>,
    fs: Retained<ProtocolObject<dyn MTLFunction>>,
}

struct MetalPipeline {
    state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    index_type: IndexType,
}

struct MetalBuffer {
    usage: BufferUsage,
    buffer: Option<Retained<ProtocolObject<dyn MTLBuffer>>>,
}

struct MetalTexture {
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    width: u32,
    height: u32,
    format: PixelFormat,
}

pub struct MetalGpu {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    shaders: Pool<MetalShader>,
    pipelines: Pool<MetalPipeline>,
    buffers: Pool<MetalBuffer>,
    textures: Pool<MetalTexture>,
    samplers: Pool<Retained<ProtocolObject<dyn MTLSamplerState>>>,
}

impl MetalGpu {
    pub fn new() -> Result<Self> {
        let device = MTLCreateSystemDefaultDevice().context("Metal device unavailable")?;
        let queue = device
            .newCommandQueue()
            .context("failed to create Metal command queue")?;
        Ok(Self {
            device,
            queue,
            shaders: Pool::new(),
            pipelines: Pool::new(),
            buffers: Pool::new(),
            textures: Pool::new(),
            samplers: Pool::new(),
        })
    }

    pub fn device(&self) -> &ProtocolObject<dyn MTLDevice> {
        &self.device
    }

    /// Zero-copy import of a BGRA `IOSurface` as a shader-readable texture.
    pub fn import_iosurface(&mut self, surface: &IOSurfaceRef) -> Result<TextureId> {
        let width = surface.width();
        let height = surface.height();
        if width == 0 || height == 0 {
            bail!("cannot import empty IOSurface");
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
        let texture = self
            .device
            .newTextureWithDescriptor_iosurface_plane(&desc, surface, 0)
            .context("failed to bind IOSurface as Metal texture")?;
        Ok(TextureId(self.textures.insert(MetalTexture {
            texture,
            width: u32::try_from(width).context("IOSurface width overflow")?,
            height: u32::try_from(height).context("IOSurface height overflow")?,
            format: PixelFormat::Bgra8Unorm,
        })))
    }
}

pub struct MetalPass<'a> {
    gpu: &'a mut MetalGpu,
    encoder: Retained<ProtocolObject<dyn MTLRenderCommandEncoder>>,
    size: [u32; 2],
    active_pipeline: Option<PipelineId>,
    index_buffer: Option<BufferId>,
}

impl Gpu for MetalGpu {
    type Target = CAMetalLayer;
    type Pass<'a> = MetalPass<'a>;

    fn create_shader(&mut self, desc: ShaderDesc<'_>) -> Result<ShaderId> {
        let data = DispatchData::from_bytes(desc.program.metallib);
        let library = self
            .device
            .newLibraryWithData_error(&data)
            .map_err(|err| anyhow!("failed to load Metal shader library: {err}"))?;
        let vs = library
            .newFunctionWithName(&NSString::from_str(desc.program.vs_entry))
            .with_context(|| format!("missing Metal vertex function {}", desc.program.vs_entry))?;
        let fs = library
            .newFunctionWithName(&NSString::from_str(desc.program.fs_entry))
            .with_context(|| {
                format!("missing Metal fragment function {}", desc.program.fs_entry)
            })?;
        Ok(ShaderId(self.shaders.insert(MetalShader { vs, fs })))
    }

    fn create_pipeline(&mut self, desc: PipelineDesc<'_>) -> Result<PipelineId> {
        let shader = self
            .shaders
            .get(desc.shader.0)
            .context("invalid shader handle")?;

        let pipe = MTLRenderPipelineDescriptor::new();
        pipe.setVertexFunction(Some(&shader.vs));
        pipe.setFragmentFunction(Some(&shader.fs));

        if !desc.vertex_attrs.is_empty() || !desc.vertex_buffers.is_empty() {
            let vd = MTLVertexDescriptor::vertexDescriptor();
            let attributes = vd.attributes();
            for (index, attr) in desc.vertex_attrs.iter().enumerate() {
                if attr.buffer_slot >= desc.vertex_buffers.len() {
                    bail!(
                        "vertex attribute {} references out-of-range buffer slot {}",
                        attr.name,
                        attr.buffer_slot
                    );
                }
                let a = unsafe { attributes.objectAtIndexedSubscript(index) };
                a.setFormat(map_vertex_format(attr.format));
                unsafe {
                    a.setOffset(attr.offset);
                    a.setBufferIndex(VERTEX_BUFFER_BASE + attr.buffer_slot);
                }
            }
            let layouts = vd.layouts();
            for (slot, layout) in desc.vertex_buffers.iter().enumerate() {
                let l = unsafe { layouts.objectAtIndexedSubscript(VERTEX_BUFFER_BASE + slot) };
                unsafe {
                    l.setStride(layout.stride);
                    l.setStepRate(1);
                }
                l.setStepFunction(MTLVertexStepFunction::PerVertex);
            }
            pipe.setVertexDescriptor(Some(&vd));
        }

        let color = unsafe { pipe.colorAttachments().objectAtIndexedSubscript(0) };
        color.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        if let Some(blend) = desc.blend {
            color.setBlendingEnabled(true);
            color.setRgbBlendOperation(map_blend_op(blend.color.op));
            color.setSourceRGBBlendFactor(map_blend_factor(blend.color.src));
            color.setDestinationRGBBlendFactor(map_blend_factor(blend.color.dst));
            color.setAlphaBlendOperation(map_blend_op(blend.alpha.op));
            color.setSourceAlphaBlendFactor(map_blend_factor(blend.alpha.src));
            color.setDestinationAlphaBlendFactor(map_blend_factor(blend.alpha.dst));
        }

        let state = self
            .device
            .newRenderPipelineStateWithDescriptor_error(&pipe)
            .map_err(|err| anyhow!("failed to build Metal render pipeline: {err}"))?;
        Ok(PipelineId(self.pipelines.insert(MetalPipeline {
            state,
            index_type: desc.index_type,
        })))
    }

    fn create_buffer(&mut self, desc: BufferDesc, data: Option<&[u8]>) -> Result<BufferId> {
        let buffer = match desc.usage {
            BufferUsage::Immutable => {
                let bytes = data.context("immutable buffer requires initial data")?;
                if bytes.is_empty() {
                    bail!("cannot create empty immutable Metal buffer");
                }
                Some(alloc_buffer(&self.device, bytes)?)
            }
            BufferUsage::Stream => match data {
                Some(bytes) if !bytes.is_empty() => Some(alloc_buffer(&self.device, bytes)?),
                _ => None,
            },
        };
        Ok(BufferId(self.buffers.insert(MetalBuffer {
            usage: desc.usage,
            buffer,
        })))
    }

    fn update_buffer(&mut self, id: BufferId, data: &[u8]) -> Result<()> {
        let entry = self
            .buffers
            .get_mut(id.0)
            .context("invalid buffer handle")?;
        if entry.usage != BufferUsage::Stream {
            bail!("cannot update immutable Metal buffer");
        }
        if data.is_empty() {
            return Ok(());
        }
        // Allocate a fresh transient buffer so triple-buffered in-flight frames never race.
        entry.buffer = Some(alloc_buffer(&self.device, data)?);
        Ok(())
    }

    fn delete_buffer(&mut self, id: BufferId) {
        self.buffers.remove(id.0);
    }

    fn create_texture(&mut self, desc: TextureDesc, data: Option<&[u8]>) -> Result<TextureId> {
        if desc.width == 0 || desc.height == 0 {
            bail!("cannot create empty Metal texture");
        }
        let mtl_desc = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                map_pixel_format(desc.format),
                desc.width as usize,
                desc.height as usize,
                false,
            )
        };
        mtl_desc.setUsage(MTLTextureUsage::ShaderRead);
        let texture = self
            .device
            .newTextureWithDescriptor(&mtl_desc)
            .context("failed to allocate Metal texture")?;
        if let Some(bytes) = data {
            let row_bytes = validate_texture_bytes(desc.width, desc.height, desc.format, bytes)?;
            upload_region(
                &texture,
                0,
                0,
                desc.width as usize,
                desc.height as usize,
                row_bytes,
                bytes,
            );
        }
        Ok(TextureId(self.textures.insert(MetalTexture {
            texture,
            width: desc.width,
            height: desc.height,
            format: desc.format,
        })))
    }

    fn update_texture_region(
        &mut self,
        id: TextureId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        data: &[u8],
    ) -> Result<()> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        let tex = self.textures.get(id.0).context("invalid texture handle")?;
        validate_texture_bounds(tex.width, tex.height, x, y, width, height)?;
        let row_bytes = validate_texture_bytes(width, height, tex.format, data)?;
        upload_region(
            &tex.texture,
            x as usize,
            y as usize,
            width as usize,
            height as usize,
            row_bytes,
            data,
        );
        Ok(())
    }

    fn delete_texture(&mut self, id: TextureId) {
        self.textures.remove(id.0);
    }

    fn create_sampler(&mut self, desc: SamplerDesc) -> Result<SamplerId> {
        let mtl_desc = MTLSamplerDescriptor::new();
        mtl_desc.setMinFilter(map_filter(desc.min_filter));
        mtl_desc.setMagFilter(map_filter(desc.mag_filter));
        mtl_desc.setSAddressMode(map_address(desc.address_u));
        mtl_desc.setTAddressMode(map_address(desc.address_v));
        let sampler = self
            .device
            .newSamplerStateWithDescriptor(&mtl_desc)
            .context("failed to create Metal sampler state")?;
        Ok(SamplerId(self.samplers.insert(sampler)))
    }

    fn render_pass(
        &mut self,
        target: &CAMetalLayer,
        action: PassAction,
        draw: impl FnOnce(&mut Self::Pass<'_>) -> Result<()>,
    ) -> Result<()> {
        autoreleasepool(|_| {
            let Some(drawable) = target.nextDrawable() else {
                return Ok(());
            };
            let target_tex = drawable.texture();
            let fb_width = target_tex.width();
            let fb_height = target_tex.height();
            if fb_width == 0 || fb_height == 0 {
                return Ok(());
            }

            let command_buffer = self
                .queue
                .commandBuffer()
                .context("failed to create Metal command buffer")?;

            let pass_desc = MTLRenderPassDescriptor::renderPassDescriptor();
            let attachment = unsafe { pass_desc.colorAttachments().objectAtIndexedSubscript(0) };
            attachment.setTexture(Some(&target_tex));
            attachment.setStoreAction(MTLStoreAction::Store);
            match action {
                PassAction::DontCare => attachment.setLoadAction(MTLLoadAction::DontCare),
                PassAction::Clear([r, g, b, a]) => {
                    attachment.setLoadAction(MTLLoadAction::Clear);
                    attachment.setClearColor(MTLClearColor {
                        red: f64::from(r),
                        green: f64::from(g),
                        blue: f64::from(b),
                        alpha: f64::from(a),
                    });
                }
            }

            let encoder = command_buffer
                .renderCommandEncoderWithDescriptor(&pass_desc)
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

            let result = {
                let mut pass = MetalPass {
                    gpu: self,
                    encoder: encoder.clone(),
                    size: [fb_width as u32, fb_height as u32],
                    active_pipeline: None,
                    index_buffer: None,
                };
                draw(&mut pass)
            };
            encoder.endEncoding();
            result?;
            command_buffer.presentDrawable(ProtocolObject::from_ref(&*drawable));
            command_buffer.commit();
            Ok(())
        })
    }
}

impl RenderPass for MetalPass<'_> {
    fn size(&self) -> [u32; 2] {
        self.size
    }

    fn update_buffer(&mut self, id: BufferId, data: &[u8]) -> Result<()> {
        self.gpu.update_buffer(id, data)
    }

    fn apply_pipeline(&mut self, pipeline: PipelineId) -> Result<()> {
        let entry = self
            .gpu
            .pipelines
            .get(pipeline.0)
            .context("invalid pipeline handle")?;
        self.encoder.setRenderPipelineState(&entry.state);
        self.active_pipeline = Some(pipeline);
        self.index_buffer = None;
        Ok(())
    }

    fn apply_bindings(&mut self, bindings: &Bindings<'_>) -> Result<()> {
        if self.active_pipeline.is_none() {
            bail!("apply_bindings called without an active pipeline");
        }
        for (slot, &buf_id) in bindings.vertex_buffers.iter().enumerate() {
            let entry = self
                .gpu
                .buffers
                .get(buf_id.0)
                .context("invalid vertex buffer handle")?;
            let buffer = entry
                .buffer
                .as_deref()
                .context("vertex buffer has not been uploaded")?;
            unsafe {
                self.encoder.setVertexBuffer_offset_atIndex(
                    Some(buffer),
                    0,
                    VERTEX_BUFFER_BASE + slot,
                );
            }
        }
        self.index_buffer = bindings.index_buffer;
        for (slot, &(tex_id, samp_id)) in bindings.textures.iter().enumerate() {
            let tex = self
                .gpu
                .textures
                .get(tex_id.0)
                .context("invalid texture handle")?;
            let sampler = self
                .gpu
                .samplers
                .get(samp_id.0)
                .context("invalid sampler handle")?;
            unsafe {
                self.encoder
                    .setFragmentTexture_atIndex(Some(&tex.texture), slot);
                self.encoder
                    .setFragmentSamplerState_atIndex(Some(sampler), slot);
            }
        }
        Ok(())
    }

    fn apply_uniforms(&mut self, stage: ShaderStage, slot: u32, data: &[u8]) -> Result<()> {
        if self.active_pipeline.is_none() {
            bail!("apply_uniforms called without an active pipeline");
        }
        if stage == ShaderStage::Vertex && slot as usize >= VERTEX_BUFFER_BASE {
            bail!("vertex uniform slot {slot} exceeds Metal limit ({VERTEX_BUFFER_BASE})");
        }
        if data.len() > MAX_INLINE_UNIFORM_BYTES {
            bail!(
                "uniform block size {} exceeds Metal inline limit ({MAX_INLINE_UNIFORM_BYTES})",
                data.len()
            );
        }
        if data.is_empty() {
            return Ok(());
        }
        let ptr = NonNull::new(data.as_ptr().cast_mut().cast()).unwrap();
        unsafe {
            match stage {
                ShaderStage::Vertex => {
                    self.encoder
                        .setVertexBytes_length_atIndex(ptr, data.len(), slot as usize);
                }
                ShaderStage::Fragment => {
                    self.encoder
                        .setFragmentBytes_length_atIndex(ptr, data.len(), slot as usize);
                }
            }
        }
        Ok(())
    }

    fn apply_scissor(&mut self, rect: ScissorRect) {
        let clamped = clamp_scissor(rect, self.size);
        self.encoder.setScissorRect(MTLScissorRect {
            x: clamped.x as usize,
            y: clamped.y as usize,
            width: clamped.width as usize,
            height: clamped.height as usize,
        });
    }

    fn draw(&mut self, base_vertex: u32, vertex_count: u32) -> Result<()> {
        if self.active_pipeline.is_none() {
            bail!("draw called without an active pipeline");
        }
        unsafe {
            self.encoder.drawPrimitives_vertexStart_vertexCount(
                MTLPrimitiveType::Triangle,
                base_vertex as usize,
                vertex_count as usize,
            );
        }
        Ok(())
    }

    fn draw_indexed(&mut self, base_index: u32, index_count: u32, base_vertex: i32) -> Result<()> {
        let pipe_id = self
            .active_pipeline
            .context("draw_indexed called without an active pipeline")?;
        let index_type = self
            .gpu
            .pipelines
            .get(pipe_id.0)
            .context("invalid active pipeline handle")?
            .index_type;
        let ib_id = self
            .index_buffer
            .context("draw_indexed called without a bound index buffer")?;
        let ib = self
            .gpu
            .buffers
            .get(ib_id.0)
            .context("invalid index buffer handle")?
            .buffer
            .as_deref()
            .context("index buffer has not been uploaded")?;

        let (mtl_index_type, stride) = match index_type {
            IndexType::U16 => (MTLIndexType::UInt16, 2usize),
            IndexType::U32 => (MTLIndexType::UInt32, 4usize),
        };
        unsafe {
            self.encoder
                .drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset_instanceCount_baseVertex_baseInstance(
                    MTLPrimitiveType::Triangle,
                    index_count as usize,
                    mtl_index_type,
                    ib,
                    base_index as usize * stride,
                    1,
                    base_vertex as isize,
                    0,
                );
        }
        Ok(())
    }
}

fn alloc_buffer(
    device: &ProtocolObject<dyn MTLDevice>,
    bytes: &[u8],
) -> Result<Retained<ProtocolObject<dyn MTLBuffer>>> {
    unsafe {
        device.newBufferWithBytes_length_options(
            NonNull::new(bytes.as_ptr().cast_mut().cast()).unwrap(),
            bytes.len(),
            MTLResourceOptions::StorageModeShared,
        )
    }
    .context("failed to allocate Metal buffer")
}

fn upload_region(
    texture: &ProtocolObject<dyn MTLTexture>,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    bytes_per_row: usize,
    bytes: &[u8],
) {
    let region = MTLRegion {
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
            NonNull::new(bytes.as_ptr().cast_mut().cast()).unwrap(),
            bytes_per_row,
        );
    }
}

fn map_pixel_format(format: PixelFormat) -> MTLPixelFormat {
    match format {
        PixelFormat::Rgba8Unorm => MTLPixelFormat::RGBA8Unorm,
        PixelFormat::Bgra8Unorm => MTLPixelFormat::BGRA8Unorm,
    }
}

fn map_filter(filter: FilterMode) -> MTLSamplerMinMagFilter {
    match filter {
        FilterMode::Nearest => MTLSamplerMinMagFilter::Nearest,
        FilterMode::Linear => MTLSamplerMinMagFilter::Linear,
    }
}

fn map_address(address: AddressMode) -> MTLSamplerAddressMode {
    match address {
        AddressMode::ClampToEdge => MTLSamplerAddressMode::ClampToEdge,
        AddressMode::Repeat => MTLSamplerAddressMode::Repeat,
        AddressMode::MirroredRepeat => MTLSamplerAddressMode::MirrorRepeat,
    }
}

fn map_vertex_format(format: VertexFormat) -> MTLVertexFormat {
    match format {
        VertexFormat::Float2 => MTLVertexFormat::Float2,
        VertexFormat::Float3 => MTLVertexFormat::Float3,
        VertexFormat::Float4 => MTLVertexFormat::Float4,
        VertexFormat::UByte4Norm => MTLVertexFormat::UChar4Normalized,
    }
}

fn map_blend_factor(factor: BlendFactor) -> MTLBlendFactor {
    match factor {
        BlendFactor::Zero => MTLBlendFactor::Zero,
        BlendFactor::One => MTLBlendFactor::One,
        BlendFactor::SrcAlpha => MTLBlendFactor::SourceAlpha,
        BlendFactor::OneMinusSrcAlpha => MTLBlendFactor::OneMinusSourceAlpha,
        BlendFactor::DstAlpha => MTLBlendFactor::DestinationAlpha,
        BlendFactor::OneMinusDstAlpha => MTLBlendFactor::OneMinusDestinationAlpha,
    }
}

fn map_blend_op(op: BlendOp) -> MTLBlendOperation {
    match op {
        BlendOp::Add => MTLBlendOperation::Add,
    }
}
