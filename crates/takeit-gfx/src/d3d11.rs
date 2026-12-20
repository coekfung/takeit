use std::ffi::{CString, c_void};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_INDEX_BUFFER, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BIND_VERTEX_BUFFER, D3D11_BLEND, D3D11_BLEND_DESC, D3D11_BLEND_DEST_ALPHA,
    D3D11_BLEND_INV_DEST_ALPHA, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP,
    D3D11_BLEND_OP_ADD, D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_ZERO, D3D11_BOX, D3D11_BUFFER_DESC,
    D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CULL_NONE, D3D11_FILL_SOLID, D3D11_FILTER_MIN_LINEAR_MAG_MIP_POINT,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_FILTER_MIN_MAG_MIP_POINT,
    D3D11_FILTER_MIN_POINT_MAG_MIP_LINEAR, D3D11_INPUT_ELEMENT_DESC, D3D11_INPUT_PER_VERTEX_DATA,
    D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE, D3D11_RASTERIZER_DESC,
    D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE_ADDRESS_MIRROR, D3D11_TEXTURE_ADDRESS_MODE,
    D3D11_TEXTURE_ADDRESS_WRAP, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_USAGE_IMMUTABLE, D3D11_VIEWPORT, D3D11CreateDevice, ID3D11BlendState, ID3D11Buffer,
    ID3D11Device, ID3D11DeviceContext, ID3D11DeviceContext1, ID3D11InputLayout, ID3D11PixelShader,
    ID3D11RasterizerState, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionSurface, IDCompositionTarget,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32_FLOAT,
    DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIDevice3, IDXGISurface};
use windows::core::{Interface, PCSTR};

use crate::{
    AddressMode, Bindings, BlendFactor, BlendOp, BufferDesc, BufferId, BufferType, BufferUsage,
    FilterMode, Gpu, IndexType, PassAction, PipelineDesc, PipelineId, PixelFormat, Pool,
    RenderPass, SamplerDesc, SamplerId, ScissorRect, ShaderDesc, ShaderId, ShaderStage,
    TextureDesc, TextureId, VertexFormat, clamp_scissor, validate_texture_bounds,
    validate_texture_bytes,
};

const MIN_STREAM_BUFFER_BYTES: usize = 4096;

pub struct D3d11Target {
    _target: IDCompositionTarget,
    surface: IDCompositionSurface,
    width: u32,
    height: u32,
}

struct D3d11Device {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
}

#[derive(Default)]
pub struct DeviceCache {
    cached: Option<(ID3D11Device, ID3D11DeviceContext)>,
}

impl DeviceCache {
    pub fn prewarmed() -> Self {
        let mut cache = Self::default();
        if let Err(err) = cache.acquire() {
            tracing::warn!("failed to prewarm D3D11 device: {err:#}");
        }
        cache
    }

    fn acquire(&mut self) -> Result<D3d11Device> {
        if let Some((device, context)) = self.cached.clone() {
            match unsafe { device.GetDeviceRemovedReason() } {
                Ok(()) => {
                    tracing::trace!("reusing D3D11 device");
                    return Ok(D3d11Device { device, context });
                }
                Err(err) => {
                    tracing::warn!("recreating lost D3D11 device: {err}");
                    self.cached = None;
                }
            }
        }

        let mut device = None;
        let mut context = None;
        let levels = [D3D_FEATURE_LEVEL_11_0];
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .context("failed to create D3D11 device")?;
        let device = device.context("D3D11 device missing")?;
        let context = context.context("D3D11 context missing")?;
        if device.cast::<IDXGIDevice3>().is_ok() {
            self.cached = Some((device.clone(), context.clone()));
        }
        tracing::trace!("created D3D11 hardware device");
        Ok(D3d11Device { device, context })
    }
}

impl Drop for D3d11Device {
    fn drop(&mut self) {
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
        if let Ok(dxgi) = self.device.cast::<IDXGIDevice3>() {
            unsafe { dxgi.Trim() };
        }
    }
}

struct D3d11UniformBlock {
    stage: ShaderStage,
    slot: u32,
    size: usize,
    aligned_size: usize,
    buffer: ID3D11Buffer,
}

struct D3d11Shader {
    vs_bytecode: Vec<u8>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    uniforms: Vec<D3d11UniformBlock>,
}

struct D3d11Pipeline {
    shader: ShaderId,
    input_layout: Option<ID3D11InputLayout>,
    blend: Option<ID3D11BlendState>,
    vertex_strides: Vec<u32>,
    index_format: DXGI_FORMAT,
}

struct D3d11Buffer {
    kind: BufferType,
    usage: BufferUsage,
    capacity: usize,
    buffer: Option<ID3D11Buffer>,
}

struct D3d11Texture {
    texture: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    width: u32,
    height: u32,
    format: PixelFormat,
}

pub struct D3d11Gpu {
    composition: IDCompositionDevice,
    rasterizer: ID3D11RasterizerState,
    shaders: Pool<D3d11Shader>,
    pipelines: Pool<D3d11Pipeline>,
    buffers: Pool<D3d11Buffer>,
    textures: Pool<D3d11Texture>,
    samplers: Pool<ID3D11SamplerState>,
    // Drop DirectComposition and all GPU resources before trimming the cached device.
    gpu: D3d11Device,
}

impl Drop for D3d11Gpu {
    fn drop(&mut self) {
        // Commit released targets before trimming the cached D3D11 device.
        if let Err(err) = unsafe { self.composition.Commit() } {
            tracing::warn!("failed to release DirectComposition targets: {err}");
        }
    }
}

impl D3d11Gpu {
    pub fn new(cache: &mut DeviceCache) -> Result<Self> {
        let gpu = cache.acquire()?;
        let device = &gpu.device;

        let dxgi_device: IDXGIDevice = device.cast().context("failed to query IDXGIDevice")?;
        let composition: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi_device) }
            .context("failed to create DirectComposition device")?;

        let raster_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            ScissorEnable: true.into(),
            ..Default::default()
        };
        let mut rasterizer = None;
        unsafe { device.CreateRasterizerState(&raster_desc, Some(&mut rasterizer)) }
            .context("failed to create D3D11 rasterizer state")?;
        let rasterizer = rasterizer.context("D3D11 rasterizer state missing")?;

        Ok(Self {
            composition,
            rasterizer,
            shaders: Pool::new(),
            pipelines: Pool::new(),
            buffers: Pool::new(),
            textures: Pool::new(),
            samplers: Pool::new(),
            gpu,
        })
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.gpu.device
    }

    pub fn create_target(&self, hwnd: HWND, width: u32, height: u32) -> Result<D3d11Target> {
        let target = unsafe { self.composition.CreateTargetForHwnd(hwnd, true) }
            .context("failed to create DirectComposition target")?;
        let surface = unsafe {
            self.composition.CreateSurface(
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_IGNORE,
            )
        }
        .context("failed to create DirectComposition surface")?;
        unsafe {
            let visual = self.composition.CreateVisual()?;
            visual.SetContent(&surface)?;
            target.SetRoot(&visual)?;
        }

        Ok(D3d11Target {
            _target: target,
            surface,
            width,
            height,
        })
    }

    fn bind_target(
        &self,
        target: &D3d11Target,
        update: IDXGISurface,
        origin: POINT,
        action: PassAction,
    ) -> Result<()> {
        let context = &self.gpu.context;
        let back_buffer: ID3D11Texture2D = update.cast()?;
        let mut rtv = None;
        unsafe {
            self.gpu
                .device
                .CreateRenderTargetView(&back_buffer, None, Some(&mut rtv))
        }
        .context("failed to create render target view")?;
        let rtv = rtv.context("render target view missing")?;
        let viewport = D3D11_VIEWPORT {
            TopLeftX: origin.x as f32,
            TopLeftY: origin.y as f32,
            Width: target.width as f32,
            Height: target.height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let full_scissor = RECT {
            left: origin.x,
            top: origin.y,
            right: origin.x + target.width as i32,
            bottom: origin.y + target.height as i32,
        };

        if let PassAction::Clear(color) = action
            && let Ok(ctx1) = context.cast::<ID3D11DeviceContext1>()
        {
            // Clear only the surface sub-rect inside DirectComposition's backing atlas.
            unsafe { ctx1.ClearView(&rtv, &color, Some(&[full_scissor])) };
        }

        unsafe {
            context.OMSetRenderTargets(Some(&[Some(rtv)]), None);
            context.RSSetViewports(Some(&[viewport]));
            context.RSSetState(&self.rasterizer);
            context.RSSetScissorRects(Some(&[full_scissor]));
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        }
        Ok(())
    }
}

pub struct D3d11Pass<'a> {
    gpu: &'a mut D3d11Gpu,
    origin: POINT,
    size: [u32; 2],
    active_pipeline: Option<PipelineId>,
}

impl Gpu for D3d11Gpu {
    type Target = D3d11Target;
    type Pass<'a> = D3d11Pass<'a>;

    fn create_shader(&mut self, desc: ShaderDesc<'_>) -> Result<ShaderId> {
        let vs = create_vs(&self.gpu.device, desc.program.vs_dxbc)?;
        let ps = create_ps(&self.gpu.device, desc.program.ps_dxbc)?;

        let mut uniforms = Vec::with_capacity(desc.uniforms.len());
        for ub in desc.uniforms {
            if ub.size == 0 {
                bail!("uniform block at slot {} cannot have size 0", ub.slot);
            }
            let aligned_size = ub.size.next_multiple_of(16);
            let buffer = create_constant_buffer(&self.gpu.device, aligned_size as u32)?;
            uniforms.push(D3d11UniformBlock {
                stage: ub.stage,
                slot: ub.slot,
                size: ub.size,
                aligned_size,
                buffer,
            });
        }

        Ok(ShaderId(self.shaders.insert(D3d11Shader {
            vs_bytecode: desc.program.vs_dxbc.to_vec(),
            vs,
            ps,
            uniforms,
        })))
    }

    fn create_pipeline(&mut self, desc: PipelineDesc<'_>) -> Result<PipelineId> {
        let shader = self
            .shaders
            .get(desc.shader.0)
            .context("invalid shader handle")?;

        let input_layout = if desc.vertex_attrs.is_empty() {
            None
        } else {
            let names: Vec<CString> = desc
                .vertex_attrs
                .iter()
                .map(|attr| {
                    CString::new(attr.name)
                        .with_context(|| format!("invalid HLSL semantic name {:?}", attr.name))
                })
                .collect::<Result<_>>()?;
            let mut elements = Vec::with_capacity(desc.vertex_attrs.len());
            for (attr, name) in desc.vertex_attrs.iter().zip(&names) {
                if attr.buffer_slot >= desc.vertex_buffers.len() {
                    bail!(
                        "vertex attribute {} references out-of-range buffer slot {}",
                        attr.name,
                        attr.buffer_slot
                    );
                }
                elements.push(D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(name.as_ptr().cast()),
                    SemanticIndex: attr.semantic_index,
                    Format: map_vertex_format(attr.format),
                    InputSlot: attr.buffer_slot as u32,
                    AlignedByteOffset: attr.offset as u32,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                });
            }
            let mut layout = None;
            unsafe {
                self.gpu
                    .device
                    .CreateInputLayout(&elements, &shader.vs_bytecode, Some(&mut layout))
            }
            .context("failed to create D3D11 input layout")?;
            Some(layout.context("D3D11 input layout missing")?)
        };

        let blend = if let Some(b) = desc.blend {
            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: map_blend_factor(b.color.src),
                DestBlend: map_blend_factor(b.color.dst),
                BlendOp: map_blend_op(b.color.op),
                SrcBlendAlpha: map_blend_factor(b.alpha.src),
                DestBlendAlpha: map_blend_factor(b.alpha.dst),
                BlendOpAlpha: map_blend_op(b.alpha.op),
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut state = None;
            unsafe {
                self.gpu
                    .device
                    .CreateBlendState(&blend_desc, Some(&mut state))
            }
            .context("failed to create D3D11 blend state")?;
            Some(state.context("D3D11 blend state missing")?)
        } else {
            None
        };

        let vertex_strides = desc
            .vertex_buffers
            .iter()
            .map(|layout| layout.stride as u32)
            .collect();
        let index_format = match desc.index_type {
            IndexType::U16 => DXGI_FORMAT_R16_UINT,
            IndexType::U32 => DXGI_FORMAT_R32_UINT,
        };

        Ok(PipelineId(self.pipelines.insert(D3d11Pipeline {
            shader: desc.shader,
            input_layout,
            blend,
            vertex_strides,
            index_format,
        })))
    }

    fn create_buffer(&mut self, desc: BufferDesc, data: Option<&[u8]>) -> Result<BufferId> {
        let bind_flags = map_buffer_bind_flags(desc.kind);
        let (capacity, buffer) = match desc.usage {
            BufferUsage::Immutable => {
                let bytes = data.context("immutable buffer requires initial data")?;
                if bytes.is_empty() {
                    bail!("cannot create empty immutable D3D11 buffer");
                }
                let buf = create_immutable_buffer(&self.gpu.device, bind_flags, bytes)?;
                (bytes.len(), Some(buf))
            }
            BufferUsage::Stream => {
                let initial_size = data.map_or(desc.size, |b| b.len().max(desc.size));
                if initial_size == 0 {
                    (0, None)
                } else {
                    let capacity = initial_size
                        .next_power_of_two()
                        .max(MIN_STREAM_BUFFER_BYTES);
                    let buf = create_dynamic_buffer(&self.gpu.device, bind_flags, capacity as u32)?;
                    if let Some(bytes) = data
                        && !bytes.is_empty()
                    {
                        write_dynamic_buffer(&self.gpu.context, &buf, bytes, bytes.len())?;
                    }
                    (capacity, Some(buf))
                }
            }
        };
        Ok(BufferId(self.buffers.insert(D3d11Buffer {
            kind: desc.kind,
            usage: desc.usage,
            capacity,
            buffer,
        })))
    }

    fn update_buffer(&mut self, id: BufferId, data: &[u8]) -> Result<()> {
        let entry = self
            .buffers
            .get_mut(id.0)
            .context("invalid buffer handle")?;
        if entry.usage != BufferUsage::Stream {
            bail!("cannot update immutable D3D11 buffer");
        }
        if data.is_empty() {
            return Ok(());
        }
        if entry.buffer.is_none() || data.len() > entry.capacity {
            let capacity = data.len().next_power_of_two().max(MIN_STREAM_BUFFER_BYTES);
            let bind_flags = map_buffer_bind_flags(entry.kind);
            entry.buffer = Some(create_dynamic_buffer(
                &self.gpu.device,
                bind_flags,
                capacity as u32,
            )?);
            entry.capacity = capacity;
        }
        let buf = entry.buffer.as_ref().expect("stream buffer allocated");
        write_dynamic_buffer(&self.gpu.context, buf, data, data.len())
    }

    fn delete_buffer(&mut self, id: BufferId) {
        self.buffers.remove(id.0);
    }

    fn create_texture(&mut self, desc: TextureDesc, data: Option<&[u8]>) -> Result<TextureId> {
        if desc.width == 0 || desc.height == 0 {
            bail!("cannot create empty D3D11 texture");
        }
        let init_data = if let Some(bytes) = data {
            let row_bytes = validate_texture_bytes(desc.width, desc.height, desc.format, bytes)?;
            Some(D3D11_SUBRESOURCE_DATA {
                pSysMem: bytes.as_ptr().cast::<c_void>(),
                SysMemPitch: row_bytes as u32,
                ..Default::default()
            })
        } else {
            None
        };

        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: desc.width,
            Height: desc.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: map_pixel_format(desc.format),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        unsafe {
            self.gpu.device.CreateTexture2D(
                &tex_desc,
                init_data.as_ref().map(|d| d as *const _),
                Some(&mut texture),
            )
        }
        .context("failed to create D3D11 texture")?;
        let texture = texture.context("D3D11 texture missing")?;

        let mut srv = None;
        unsafe {
            self.gpu
                .device
                .CreateShaderResourceView(&texture, None, Some(&mut srv))
        }
        .context("failed to create D3D11 shader resource view")?;
        let srv = srv.context("D3D11 shader resource view missing")?;

        Ok(TextureId(self.textures.insert(D3d11Texture {
            texture,
            srv,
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
        let region = D3D11_BOX {
            left: x,
            top: y,
            front: 0,
            right: x + width,
            bottom: y + height,
            back: 1,
        };
        unsafe {
            self.gpu.context.UpdateSubresource(
                &tex.texture,
                0,
                Some(&region),
                data.as_ptr().cast(),
                row_bytes as u32,
                0,
            );
        }
        Ok(())
    }

    fn delete_texture(&mut self, id: TextureId) {
        self.textures.remove(id.0);
    }

    fn create_sampler(&mut self, desc: SamplerDesc) -> Result<SamplerId> {
        let filter = match (desc.min_filter, desc.mag_filter) {
            (FilterMode::Nearest, FilterMode::Nearest) => D3D11_FILTER_MIN_MAG_MIP_POINT,
            (FilterMode::Linear, FilterMode::Linear) => D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            (FilterMode::Linear, FilterMode::Nearest) => D3D11_FILTER_MIN_LINEAR_MAG_MIP_POINT,
            (FilterMode::Nearest, FilterMode::Linear) => D3D11_FILTER_MIN_POINT_MAG_MIP_LINEAR,
        };
        let address_u = map_address(desc.address_u);
        let address_v = map_address(desc.address_v);
        let d3d_desc = D3D11_SAMPLER_DESC {
            Filter: filter,
            AddressU: address_u,
            AddressV: address_v,
            AddressW: address_u,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler = None;
        unsafe {
            self.gpu
                .device
                .CreateSamplerState(&d3d_desc, Some(&mut sampler))
        }
        .context("failed to create D3D11 sampler state")?;
        let sampler = sampler.context("D3D11 sampler state missing")?;
        Ok(SamplerId(self.samplers.insert(sampler)))
    }

    fn render_pass(
        &mut self,
        target: &D3d11Target,
        action: PassAction,
        draw: impl FnOnce(&mut Self::Pass<'_>) -> Result<()>,
    ) -> Result<()> {
        let mut origin = POINT::default();
        let update = unsafe { target.surface.BeginDraw(None, &mut origin) }
            .context("failed to begin DirectComposition draw")?;
        let result = self
            .bind_target(target, update, origin, action)
            .and_then(|()| {
                let mut pass = D3d11Pass {
                    gpu: self,
                    origin,
                    size: [target.width, target.height],
                    active_pipeline: None,
                };
                draw(&mut pass)
            });
        unsafe {
            self.gpu.context.OMSetRenderTargets(None, None);
            target.surface.EndDraw()
        }
        .context("failed to end DirectComposition draw")?;
        result?;
        unsafe { self.composition.Commit() }.context("failed to commit DirectComposition frame")
    }
}

impl RenderPass for D3d11Pass<'_> {
    fn size(&self) -> [u32; 2] {
        self.size
    }

    fn update_buffer(&mut self, id: BufferId, data: &[u8]) -> Result<()> {
        self.gpu.update_buffer(id, data)
    }

    fn apply_pipeline(&mut self, pipeline: PipelineId) -> Result<()> {
        let pipe = self
            .gpu
            .pipelines
            .get(pipeline.0)
            .context("invalid pipeline handle")?;
        let shader = self
            .gpu
            .shaders
            .get(pipe.shader.0)
            .context("invalid pipeline shader handle")?;
        let context = &self.gpu.gpu.context;
        unsafe {
            match &pipe.blend {
                Some(blend) => context.OMSetBlendState(blend, None, u32::MAX),
                None => context.OMSetBlendState(None, None, u32::MAX),
            }
            match &pipe.input_layout {
                Some(layout) => context.IASetInputLayout(layout),
                None => context.IASetInputLayout(None),
            }
            context.VSSetShader(&shader.vs, None);
            context.PSSetShader(&shader.ps, None);
        }
        self.active_pipeline = Some(pipeline);
        Ok(())
    }

    fn apply_bindings(&mut self, bindings: &Bindings<'_>) -> Result<()> {
        let pipe_id = self
            .active_pipeline
            .context("apply_bindings called without an active pipeline")?;
        let pipe = self
            .gpu
            .pipelines
            .get(pipe_id.0)
            .context("invalid active pipeline handle")?;
        if bindings.vertex_buffers.len() != pipe.vertex_strides.len() {
            bail!(
                "expected {} vertex buffers for pipeline, got {}",
                pipe.vertex_strides.len(),
                bindings.vertex_buffers.len()
            );
        }

        let context = &self.gpu.gpu.context;
        if !bindings.vertex_buffers.is_empty() {
            let mut bufs = Vec::with_capacity(bindings.vertex_buffers.len());
            for &buf_id in bindings.vertex_buffers {
                let entry = self
                    .gpu
                    .buffers
                    .get(buf_id.0)
                    .context("invalid vertex buffer handle")?;
                let buf = entry
                    .buffer
                    .as_ref()
                    .context("vertex buffer has not been uploaded")?;
                bufs.push(Some(buf.clone()));
            }
            let offsets = vec![0u32; bufs.len()];
            unsafe {
                context.IASetVertexBuffers(
                    0,
                    bufs.len() as u32,
                    Some(bufs.as_ptr()),
                    Some(pipe.vertex_strides.as_ptr()),
                    Some(offsets.as_ptr()),
                );
            }
        }

        if let Some(ib_id) = bindings.index_buffer {
            let entry = self
                .gpu
                .buffers
                .get(ib_id.0)
                .context("invalid index buffer handle")?;
            let buf = entry
                .buffer
                .as_ref()
                .context("index buffer has not been uploaded")?;
            unsafe {
                context.IASetIndexBuffer(buf, pipe.index_format, 0);
            }
        }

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
                context.PSSetShaderResources(slot as u32, Some(&[Some(tex.srv.clone())]));
                context.PSSetSamplers(slot as u32, Some(&[Some(sampler.clone())]));
            }
        }
        Ok(())
    }

    fn apply_uniforms(&mut self, stage: ShaderStage, slot: u32, data: &[u8]) -> Result<()> {
        let pipe_id = self
            .active_pipeline
            .context("apply_uniforms called without an active pipeline")?;
        let shader_id = self
            .gpu
            .pipelines
            .get(pipe_id.0)
            .context("invalid active pipeline handle")?
            .shader;
        let shader = self
            .gpu
            .shaders
            .get(shader_id.0)
            .context("invalid shader handle")?;
        let ub = shader
            .uniforms
            .iter()
            .find(|u| u.stage == stage && u.slot == slot)
            .with_context(|| format!("missing uniform block for {stage:?} slot {slot}"))?;
        if data.len() > ub.size {
            bail!(
                "uniform upload {} bytes exceeds declared block size {} bytes",
                data.len(),
                ub.size
            );
        }

        let context = &self.gpu.gpu.context;
        write_dynamic_buffer(context, &ub.buffer, data, ub.aligned_size)?;
        let binding = [Some(ub.buffer.clone())];
        unsafe {
            match stage {
                ShaderStage::Vertex => context.VSSetConstantBuffers(slot, Some(&binding)),
                ShaderStage::Fragment => context.PSSetConstantBuffers(slot, Some(&binding)),
            }
        }
        Ok(())
    }

    fn apply_scissor(&mut self, rect: ScissorRect) {
        let clamped = clamp_scissor(rect, self.size);
        let scissor = RECT {
            left: self.origin.x + clamped.x as i32,
            top: self.origin.y + clamped.y as i32,
            right: self.origin.x + (clamped.x + clamped.width) as i32,
            bottom: self.origin.y + (clamped.y + clamped.height) as i32,
        };
        unsafe { self.gpu.gpu.context.RSSetScissorRects(Some(&[scissor])) };
    }

    fn draw(&mut self, base_vertex: u32, vertex_count: u32) -> Result<()> {
        if self.active_pipeline.is_none() {
            bail!("draw called without an active pipeline");
        }
        unsafe { self.gpu.gpu.context.Draw(vertex_count, base_vertex) };
        Ok(())
    }

    fn draw_indexed(&mut self, base_index: u32, index_count: u32, base_vertex: i32) -> Result<()> {
        if self.active_pipeline.is_none() {
            bail!("draw_indexed called without an active pipeline");
        }
        unsafe {
            self.gpu
                .gpu
                .context
                .DrawIndexed(index_count, base_index, base_vertex);
        }
        Ok(())
    }
}

fn create_vs(device: &ID3D11Device, bytecode: &[u8]) -> Result<ID3D11VertexShader> {
    let mut shader = None;
    unsafe { device.CreateVertexShader(bytecode, None, Some(&mut shader)) }
        .context("failed to create D3D11 vertex shader")?;
    shader.context("D3D11 vertex shader missing")
}

fn create_ps(device: &ID3D11Device, bytecode: &[u8]) -> Result<ID3D11PixelShader> {
    let mut shader = None;
    unsafe { device.CreatePixelShader(bytecode, None, Some(&mut shader)) }
        .context("failed to create D3D11 pixel shader")?;
    shader.context("D3D11 pixel shader missing")
}

fn create_constant_buffer(device: &ID3D11Device, byte_width: u32) -> Result<ID3D11Buffer> {
    create_dynamic_buffer(device, D3D11_BIND_CONSTANT_BUFFER.0 as u32, byte_width)
}

fn create_dynamic_buffer(
    device: &ID3D11Device,
    bind_flags: u32,
    byte_width: u32,
) -> Result<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: byte_width,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: bind_flags,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        ..Default::default()
    };
    let mut buf = None;
    unsafe { device.CreateBuffer(&desc, None, Some(&mut buf)) }
        .context("failed to create dynamic D3D11 buffer")?;
    buf.context("dynamic D3D11 buffer missing")
}

fn create_immutable_buffer(
    device: &ID3D11Device,
    bind_flags: u32,
    bytes: &[u8],
) -> Result<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: bytes.len() as u32,
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: bind_flags,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: bytes.as_ptr().cast(),
        ..Default::default()
    };
    let mut buf = None;
    unsafe { device.CreateBuffer(&desc, Some(&init), Some(&mut buf)) }
        .context("failed to create immutable D3D11 buffer")?;
    buf.context("immutable D3D11 buffer missing")
}

fn write_dynamic_buffer(
    context: &ID3D11DeviceContext,
    buffer: &ID3D11Buffer,
    data: &[u8],
    zero_pad_to: usize,
) -> Result<()> {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        context
            .Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
            .context("failed to map D3D11 buffer")?;
        let dst = mapped.pData.cast::<u8>();
        std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
        if zero_pad_to > data.len() {
            std::ptr::write_bytes(dst.add(data.len()), 0, zero_pad_to - data.len());
        }
        context.Unmap(buffer, 0);
    }
    Ok(())
}

fn map_buffer_bind_flags(kind: BufferType) -> u32 {
    match kind {
        BufferType::Vertex => D3D11_BIND_VERTEX_BUFFER.0 as u32,
        BufferType::Index => D3D11_BIND_INDEX_BUFFER.0 as u32,
    }
}

fn map_pixel_format(format: PixelFormat) -> DXGI_FORMAT {
    match format {
        PixelFormat::Rgba8Unorm => DXGI_FORMAT_R8G8B8A8_UNORM,
        PixelFormat::Bgra8Unorm => DXGI_FORMAT_B8G8R8A8_UNORM,
    }
}

fn map_address(address: AddressMode) -> D3D11_TEXTURE_ADDRESS_MODE {
    match address {
        AddressMode::ClampToEdge => D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressMode::Repeat => D3D11_TEXTURE_ADDRESS_WRAP,
        AddressMode::MirroredRepeat => D3D11_TEXTURE_ADDRESS_MIRROR,
    }
}

fn map_vertex_format(format: VertexFormat) -> DXGI_FORMAT {
    match format {
        VertexFormat::Float2 => DXGI_FORMAT_R32G32_FLOAT,
        VertexFormat::Float3 => DXGI_FORMAT_R32G32B32_FLOAT,
        VertexFormat::Float4 => DXGI_FORMAT_R32G32B32A32_FLOAT,
        VertexFormat::UByte4Norm => DXGI_FORMAT_R8G8B8A8_UNORM,
    }
}

fn map_blend_factor(factor: BlendFactor) -> D3D11_BLEND {
    match factor {
        BlendFactor::Zero => D3D11_BLEND_ZERO,
        BlendFactor::One => D3D11_BLEND_ONE,
        BlendFactor::SrcAlpha => D3D11_BLEND_SRC_ALPHA,
        BlendFactor::OneMinusSrcAlpha => D3D11_BLEND_INV_SRC_ALPHA,
        BlendFactor::DstAlpha => D3D11_BLEND_DEST_ALPHA,
        BlendFactor::OneMinusDstAlpha => D3D11_BLEND_INV_DEST_ALPHA,
    }
}

fn map_blend_op(op: BlendOp) -> D3D11_BLEND_OP {
    match op {
        BlendOp::Add => D3D11_BLEND_OP_ADD,
    }
}
