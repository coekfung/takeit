use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, size_of_val};

use anyhow::{Context, Result, bail};
use egui::{ImageData, TextureFilter, TextureId, TextureWrapMode, TexturesDelta};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_INDEX_BUFFER, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BIND_VERTEX_BUFFER, D3D11_BLEND_DESC, D3D11_BLEND_INV_DEST_ALPHA,
    D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BOX, D3D11_BUFFER_DESC,
    D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_NONE,
    D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_FILTER_MIN_MAG_MIP_POINT,
    D3D11_INPUT_ELEMENT_DESC, D3D11_INPUT_PER_VERTEX_DATA, D3D11_MAP_WRITE_DISCARD,
    D3D11_MAPPED_SUBRESOURCE, D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_BLEND_DESC,
    D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_TEXTURE_ADDRESS_MIRROR, D3D11_TEXTURE_ADDRESS_WRAP, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT, D3D11CreateDevice, ID3D11BlendState,
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11InputLayout, ID3D11PixelShader,
    ID3D11RasterizerState, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionSurface, IDCompositionTarget,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice3, IDXGIFactory, IDXGIOutput, IDXGISurface,
};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows::core::{Interface, PCSTR, s};

use crate::capture::MonitorGeometry;
use crate::overlay::OverlayFrame;
use crate::overlay::gpu::{BgUniforms, EguiBatch, GpuVertex, SamplerKey, color32_as_bytes};

const SHADER_SOURCE: &str = include_str!("shader.hlsl");

#[repr(C)]
#[derive(Clone, Copy)]
struct EguiUniforms {
    screen_size: [f32; 2],
    _pad: [f32; 2],
}

pub(super) struct D3d11Target {
    _target: IDCompositionTarget,
    surface: IDCompositionSurface,
    screenshot_srv: ID3D11ShaderResourceView,
    width: u32,
    height: u32,
}

struct EguiTexture {
    texture: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    sampler_key: SamplerKey,
}

pub(super) struct D3d11Renderer {
    composition: IDCompositionDevice,
    bg_vs: ID3D11VertexShader,
    bg_ps: ID3D11PixelShader,
    egui_vs: ID3D11VertexShader,
    egui_ps: ID3D11PixelShader,
    egui_layout: ID3D11InputLayout,
    blend_state: ID3D11BlendState,
    rasterizer: ID3D11RasterizerState,
    bg_cb: ID3D11Buffer,
    egui_cb: ID3D11Buffer,
    nearest_sampler: ID3D11SamplerState,
    samplers: HashMap<SamplerKey, ID3D11SamplerState>,
    textures: HashMap<TextureId, EguiTexture>,
    // Drop the pipeline and textures before trimming the device.
    gpu: D3d11Device,
}

pub(super) type DeviceCache = Option<(ID3D11Device, ID3D11DeviceContext)>;

struct D3d11Device {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
}

impl D3d11Device {
    fn acquire(cache: &mut DeviceCache) -> Result<Self> {
        if let Some((device, context)) = cache.clone() {
            match unsafe { device.GetDeviceRemovedReason() } {
                Ok(()) => {
                    tracing::trace!("reusing D3D11 device");
                    return Ok(Self { device, context });
                }
                Err(err) => {
                    tracing::warn!("recreating lost D3D11 device: {err}");
                    *cache = None;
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
            *cache = Some((device.clone(), context.clone()));
        }
        tracing::trace!("created D3D11 hardware device");
        Ok(Self { device, context })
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

impl Drop for D3d11Renderer {
    fn drop(&mut self) {
        // Commit the released targets before trimming the cached D3D11 device.
        if let Err(err) = unsafe { self.composition.Commit() } {
            tracing::warn!("failed to release DirectComposition targets: {err}");
        }
    }
}

impl D3d11Renderer {
    pub(super) fn new(cache: &mut DeviceCache) -> Result<Self> {
        let gpu = D3d11Device::acquire(cache)?;
        let device = &gpu.device;

        let dxgi_device: IDXGIDevice = device.cast().context("failed to query IDXGIDevice")?;
        let composition: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi_device) }
            .context("failed to create DirectComposition device")?;

        let bg_vs_blob = compile_shader("bg_vs\0", "vs_5_0\0")?;
        let bg_ps_blob = compile_shader("bg_fs\0", "ps_5_0\0")?;
        let egui_vs_blob = compile_shader("egui_vs\0", "vs_5_0\0")?;
        let egui_ps_blob = compile_shader("egui_fs\0", "ps_5_0\0")?;

        let bg_vs = create_vs(device, &bg_vs_blob)?;
        let bg_ps = create_ps(device, &bg_ps_blob)?;
        let egui_vs = create_vs(device, &egui_vs_blob)?;
        let egui_ps = create_ps(device, &egui_ps_blob)?;

        let input_desc = [
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: s!("POSITION"),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 0,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: s!("TEXCOORD"),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: 8,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: s!("COLOR"),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                InputSlot: 0,
                AlignedByteOffset: 16,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
        ];
        let mut egui_layout = None;
        unsafe {
            device.CreateInputLayout(
                &input_desc,
                blob_slice(&egui_vs_blob),
                Some(&mut egui_layout),
            )
        }
        .context("failed to create D3D11 input layout")?;
        let egui_layout = egui_layout.context("D3D11 input layout missing")?;

        let mut blend_desc = D3D11_BLEND_DESC::default();
        blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_INV_DEST_ALPHA,
            DestBlendAlpha: D3D11_BLEND_ONE,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let mut blend_state = None;
        unsafe { device.CreateBlendState(&blend_desc, Some(&mut blend_state)) }
            .context("failed to create D3D11 blend state")?;
        let blend_state = blend_state.context("D3D11 blend state missing")?;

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

        let bg_cb = create_constant_buffer(device, size_of::<BgUniforms>() as u32)?;
        let egui_cb = create_constant_buffer(device, size_of::<EguiUniforms>() as u32)?;
        let nearest_sampler = create_sampler(device, SamplerKey::NEAREST_CLAMP)?;

        Ok(Self {
            composition,
            bg_vs,
            bg_ps,
            egui_vs,
            egui_ps,
            egui_layout,
            blend_state,
            rasterizer,
            bg_cb,
            egui_cb,
            nearest_sampler,
            samplers: HashMap::new(),
            textures: HashMap::new(),
            gpu,
        })
    }

    pub(super) fn find_output(&self, geometry: MonitorGeometry) -> Option<IDXGIOutput> {
        let pt = POINT {
            x: geometry.x + (geometry.pixel_width as i32) / 2,
            y: geometry.y + (geometry.pixel_height as i32) / 2,
        };
        let hmonitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        let dxgi_device: IDXGIDevice = self.gpu.device.cast().ok()?;
        let adapter = unsafe { dxgi_device.GetAdapter() }.ok()?;
        let factory: IDXGIFactory = unsafe { adapter.GetParent() }.ok()?;
        let mut adapter_idx = 0;
        while let Ok(adapter) = unsafe { factory.EnumAdapters(adapter_idx) } {
            let mut output_idx = 0;
            while let Ok(output) = unsafe { adapter.EnumOutputs(output_idx) } {
                if let Ok(desc) = unsafe { output.GetDesc() }
                    && desc.Monitor == hmonitor
                {
                    return Some(output);
                }
                output_idx += 1;
            }
            adapter_idx += 1;
        }
        None
    }

    pub(super) fn create_target(
        &self,
        hwnd: HWND,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<D3d11Target> {
        let device = &self.gpu.device;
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

        let (_, screenshot_srv) = create_rgba_texture(device, width, height, rgba)?;

        Ok(D3d11Target {
            _target: target,
            surface,
            screenshot_srv,
            width,
            height,
        })
    }

    fn draw_surface(
        &self,
        surface: &IDCompositionSurface,
        draw: impl FnOnce(IDXGISurface, POINT) -> Result<()>,
    ) -> Result<()> {
        let mut origin = POINT::default();
        let update = unsafe { surface.BeginDraw(None, &mut origin) }
            .context("failed to begin DirectComposition draw")?;
        let result = draw(update, origin);
        unsafe {
            self.gpu.context.OMSetRenderTargets(None, None);
            surface.EndDraw()
        }
        .context("failed to end DirectComposition draw")?;
        result?;
        unsafe { self.composition.Commit() }.context("failed to commit DirectComposition frame")
    }

    pub(super) fn render(
        &mut self,
        target: &D3d11Target,
        geometry: MonitorGeometry,
        mut frame: OverlayFrame,
    ) -> Result<()> {
        if let Err(err) = self.apply_textures_delta(&mut frame.textures_delta) {
            frame.textures_delta.clear();
            return Err(err);
        }

        let result = self.draw_surface(&target.surface, |update, origin| {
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
            let (logical_w, logical_h) = geometry.logical_size();
            let bg_uniforms = BgUniforms::new(
                [logical_w, logical_h],
                frame.dim_opacity,
                frame.selection_rect,
            );
            update_dynamic_buffer(context, &self.bg_cb, &bg_uniforms)?;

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

            unsafe {
                context.OMSetRenderTargets(Some(&[Some(rtv)]), None);
                context.RSSetViewports(Some(&[viewport]));
                context.RSSetState(&self.rasterizer);
                context.RSSetScissorRects(Some(&[full_scissor]));
                context.OMSetBlendState(None, None, u32::MAX);
                context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                context.IASetInputLayout(None);
                context.VSSetShader(&self.bg_vs, None);
                context.PSSetShader(&self.bg_ps, None);
                context.PSSetConstantBuffers(0, Some(&[Some(self.bg_cb.clone())]));
                context.PSSetShaderResources(0, Some(&[Some(target.screenshot_srv.clone())]));
                context.PSSetSamplers(0, Some(&[Some(self.nearest_sampler.clone())]));
                context.Draw(3, 0);
            }

            self.draw_egui(target, [logical_w, logical_h], &frame, origin)
        });

        for id in frame.textures_delta.free.drain() {
            self.textures.remove(&id);
        }
        result
    }

    fn draw_egui(
        &self,
        target: &D3d11Target,
        screen_size: [f32; 2],
        frame: &OverlayFrame,
        origin: POINT,
    ) -> Result<()> {
        let batch = EguiBatch::build(
            &frame.primitives,
            frame.pixels_per_point,
            target.width,
            target.height,
        );
        if batch.draws.is_empty() {
            return Ok(());
        }

        let context = &self.gpu.context;
        let vb = create_immutable_buffer(
            &self.gpu.device,
            D3D11_BIND_VERTEX_BUFFER.0 as u32,
            &batch.vertices,
        )?;
        let ib = create_immutable_buffer(
            &self.gpu.device,
            D3D11_BIND_INDEX_BUFFER.0 as u32,
            &batch.indices,
        )?;

        let uniforms = EguiUniforms {
            screen_size,
            _pad: [0.0; 2],
        };
        update_dynamic_buffer(context, &self.egui_cb, &uniforms)?;

        let stride = size_of::<GpuVertex>() as u32;
        let offset = 0u32;
        unsafe {
            context.OMSetBlendState(&self.blend_state, None, u32::MAX);
            context.IASetInputLayout(&self.egui_layout);
            context.IASetVertexBuffers(0, 1, Some(&Some(vb)), Some(&stride), Some(&offset));
            context.IASetIndexBuffer(&ib, DXGI_FORMAT_R32_UINT, 0);
            context.VSSetShader(&self.egui_vs, None);
            context.VSSetConstantBuffers(0, Some(&[Some(self.egui_cb.clone())]));
            context.PSSetShader(&self.egui_ps, None);
        }

        for cmd in batch.draws {
            let Some(entry) = self.textures.get(&cmd.texture_id) else {
                continue;
            };
            let Some(sampler) = self.samplers.get(&entry.sampler_key) else {
                continue;
            };
            let [min_x, min_y, max_x, max_y] = cmd.scissor;
            let scissor = RECT {
                left: origin.x + min_x as i32,
                top: origin.y + min_y as i32,
                right: origin.x + max_x as i32,
                bottom: origin.y + max_y as i32,
            };
            unsafe {
                context.RSSetScissorRects(Some(&[scissor]));
                context.PSSetShaderResources(0, Some(&[Some(entry.srv.clone())]));
                context.PSSetSamplers(0, Some(&[Some(sampler.clone())]));
                context.DrawIndexed(
                    cmd.index_count as u32,
                    cmd.index_offset as u32,
                    cmd.vertex_offset as i32,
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
                    let sampler = create_sampler(&self.gpu.device, sampler_key)?;
                    self.samplers.insert(sampler_key, sampler);
                }

                if let Some([x, y]) = image_delta.pos
                    && let Some(existing) = self.textures.get_mut(&id)
                {
                    let region = D3D11_BOX {
                        left: x as u32,
                        top: y as u32,
                        front: 0,
                        right: (x + width) as u32,
                        bottom: (y + height) as u32,
                        back: 1,
                    };
                    unsafe {
                        self.gpu.context.UpdateSubresource(
                            &existing.texture,
                            0,
                            Some(&region),
                            bytes.as_ptr().cast(),
                            (width * 4) as u32,
                            0,
                        );
                    }
                    existing.sampler_key = sampler_key;
                } else {
                    let (texture, srv) =
                        create_rgba_texture(&self.gpu.device, width as u32, height as u32, bytes)?;
                    self.textures.insert(
                        id,
                        EguiTexture {
                            texture,
                            srv,
                            sampler_key,
                        },
                    );
                }
            }
        }
        Ok(())
    }
}

fn compile_shader(entry: &str, target: &str) -> Result<ID3DBlob> {
    let mut code = None;
    let mut err = None;
    let res = unsafe {
        D3DCompile(
            SHADER_SOURCE.as_ptr().cast(),
            SHADER_SOURCE.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr()),
            PCSTR(target.as_ptr()),
            0,
            0,
            &mut code,
            Some(&mut err),
        )
    };
    if let Err(hr) = res {
        let detail = err
            .map(|b| String::from_utf8_lossy(blob_slice(&b)).into_owned())
            .unwrap_or_default();
        bail!("HLSL compile failed for {entry}: {hr} {detail}");
    }
    code.context("D3DCompile succeeded without bytecode")
}

fn blob_slice(blob: &ID3DBlob) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    }
}

fn create_vs(device: &ID3D11Device, blob: &ID3DBlob) -> Result<ID3D11VertexShader> {
    let mut shader = None;
    unsafe { device.CreateVertexShader(blob_slice(blob), None, Some(&mut shader)) }
        .context("failed to create D3D11 vertex shader")?;
    shader.context("D3D11 vertex shader missing")
}

fn create_ps(device: &ID3D11Device, blob: &ID3DBlob) -> Result<ID3D11PixelShader> {
    let mut shader = None;
    unsafe { device.CreatePixelShader(blob_slice(blob), None, Some(&mut shader)) }
        .context("failed to create D3D11 pixel shader")?;
    shader.context("D3D11 pixel shader missing")
}

fn create_constant_buffer(device: &ID3D11Device, byte_width: u32) -> Result<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: byte_width,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: 0x10000, // D3D11_CPU_ACCESS_WRITE
        ..Default::default()
    };
    let mut buf = None;
    unsafe { device.CreateBuffer(&desc, None, Some(&mut buf)) }
        .context("failed to create D3D11 constant buffer")?;
    buf.context("D3D11 constant buffer missing")
}

fn create_immutable_buffer<T>(
    device: &ID3D11Device,
    bind_flags: u32,
    data: &[T],
) -> Result<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: size_of_val(data) as u32,
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind_flags,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: data.as_ptr().cast(),
        ..Default::default()
    };
    let mut buf = None;
    unsafe { device.CreateBuffer(&desc, Some(&init), Some(&mut buf)) }
        .context("failed to create D3D11 geometry buffer")?;
    buf.context("D3D11 geometry buffer missing")
}

fn update_dynamic_buffer<T>(
    context: &ID3D11DeviceContext,
    buffer: &ID3D11Buffer,
    value: &T,
) -> Result<()> {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        context
            .Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
            .context("failed to map D3D11 buffer")?;
        std::ptr::copy_nonoverlapping(
            (value as *const T).cast::<u8>(),
            mapped.pData.cast::<u8>(),
            size_of::<T>(),
        );
        context.Unmap(buffer, 0);
    }
    Ok(())
}

fn create_rgba_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: rgba.as_ptr().cast::<c_void>(),
        SysMemPitch: width * 4,
        ..Default::default()
    };
    let mut texture = None;
    unsafe { device.CreateTexture2D(&desc, Some(&init), Some(&mut texture)) }
        .context("failed to create D3D11 texture")?;
    let texture = texture.context("D3D11 texture missing")?;

    let mut srv = None;
    unsafe { device.CreateShaderResourceView(&texture, None, Some(&mut srv)) }
        .context("failed to create D3D11 shader resource view")?;
    let srv = srv.context("D3D11 shader resource view missing")?;
    Ok((texture, srv))
}

fn create_sampler(device: &ID3D11Device, key: SamplerKey) -> Result<ID3D11SamplerState> {
    let filter = match (key.min_filter, key.mag_filter) {
        (TextureFilter::Nearest, TextureFilter::Nearest) => D3D11_FILTER_MIN_MAG_MIP_POINT,
        _ => D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    };
    let address = match key.wrap_mode {
        TextureWrapMode::ClampToEdge => D3D11_TEXTURE_ADDRESS_CLAMP,
        TextureWrapMode::Repeat => D3D11_TEXTURE_ADDRESS_WRAP,
        TextureWrapMode::MirroredRepeat => D3D11_TEXTURE_ADDRESS_MIRROR,
    };
    let desc = D3D11_SAMPLER_DESC {
        Filter: filter,
        AddressU: address,
        AddressV: address,
        AddressW: address,
        MaxLOD: f32::MAX,
        ..Default::default()
    };
    let mut sampler = None;
    unsafe { device.CreateSamplerState(&desc, Some(&mut sampler)) }
        .context("failed to create D3D11 sampler state")?;
    sampler.context("D3D11 sampler state missing")
}
