use std::ffi::c_void;
use std::mem::size_of;

use anyhow::{Context, Result, bail};
use egui::{TextureFilter, TextureOptions, TextureWrapMode};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_NONE, D3D11_FILL_SOLID,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_MAP_WRITE_DISCARD,
    D3D11_MAPPED_SUBRESOURCE, D3D11_RASTERIZER_DESC, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE_ADDRESS_MIRROR,
    D3D11_TEXTURE_ADDRESS_WRAP, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_VIEWPORT, D3D11CreateDevice, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11SamplerState, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionSurface, IDCompositionTarget,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice3, IDXGIFactory, IDXGIOutput, IDXGISurface,
};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows::core::{Interface, PCSTR};

use super::EguiFrame;
use super::egui::d3d11::EguiPipeline;
use super::screenshot::d3d11::ScreenshotPipeline;
use crate::capture::{CapturedMonitor, MonitorGeometry};

pub struct D3d11Target {
    _target: IDCompositionTarget,
    surface: IDCompositionSurface,
    width: u32,
    height: u32,
}

pub struct D3d11Renderer {
    composition: IDCompositionDevice,
    rasterizer: ID3D11RasterizerState,
    screenshot: ScreenshotPipeline,
    egui: EguiPipeline,
    // Drop both pipelines and their textures before trimming the device.
    gpu: D3d11Device,
}

pub type DeviceCache = Option<(ID3D11Device, ID3D11DeviceContext)>;

pub(super) struct D3d11Device {
    pub(super) device: ID3D11Device,
    pub(super) context: ID3D11DeviceContext,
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
    pub fn new(cache: &mut DeviceCache) -> Result<Self> {
        let gpu = D3d11Device::acquire(cache)?;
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
            screenshot: ScreenshotPipeline::new(device)?,
            egui: EguiPipeline::new(device)?,
            gpu,
        })
    }

    pub fn upload_screenshot(&mut self, monitor: &CapturedMonitor) -> Result<()> {
        self.screenshot.upload(&self.gpu.device, monitor)
    }

    pub fn find_output(&self, geometry: MonitorGeometry) -> Option<IDXGIOutput> {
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

    pub fn render(&mut self, target: &D3d11Target, mut frame: EguiFrame) -> Result<()> {
        let size = [target.width, target.height];
        let result = self
            .egui
            .update_textures(&self.gpu, &mut frame.textures_delta)
            .and_then(|()| {
                self.draw_surface(target, |origin| {
                    self.screenshot.draw(&self.gpu.context)?;
                    self.egui.draw(&self.gpu, size, &frame, origin)
                })
            });
        self.egui.free_textures(&mut frame.textures_delta);
        result
    }

    /// Pair every successful BeginDraw with EndDraw, even if a pipeline fails.
    fn draw_surface(
        &self,
        target: &D3d11Target,
        draw: impl FnOnce(POINT) -> Result<()>,
    ) -> Result<()> {
        let mut origin = POINT::default();
        let update = unsafe { target.surface.BeginDraw(None, &mut origin) }
            .context("failed to begin DirectComposition draw")?;
        let result = self
            .bind_target(target, update, origin)
            .and_then(|()| draw(origin));
        unsafe {
            self.gpu.context.OMSetRenderTargets(None, None);
            target.surface.EndDraw()
        }
        .context("failed to end DirectComposition draw")?;
        result?;
        unsafe { self.composition.Commit() }.context("failed to commit DirectComposition frame")
    }

    fn bind_target(&self, target: &D3d11Target, update: IDXGISurface, origin: POINT) -> Result<()> {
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

pub(super) fn compile_shader(source: &str, entry: &str, target: &str) -> Result<ID3DBlob> {
    let mut code = None;
    let mut err = None;
    let res = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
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

pub(super) fn blob_slice(blob: &ID3DBlob) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    }
}

pub(super) fn create_vs(device: &ID3D11Device, blob: &ID3DBlob) -> Result<ID3D11VertexShader> {
    let mut shader = None;
    unsafe { device.CreateVertexShader(blob_slice(blob), None, Some(&mut shader)) }
        .context("failed to create D3D11 vertex shader")?;
    shader.context("D3D11 vertex shader missing")
}

pub(super) fn create_ps(device: &ID3D11Device, blob: &ID3DBlob) -> Result<ID3D11PixelShader> {
    let mut shader = None;
    unsafe { device.CreatePixelShader(blob_slice(blob), None, Some(&mut shader)) }
        .context("failed to create D3D11 pixel shader")?;
    shader.context("D3D11 pixel shader missing")
}

pub(super) fn create_constant_buffer(
    device: &ID3D11Device,
    byte_width: u32,
) -> Result<ID3D11Buffer> {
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

pub(super) fn update_dynamic_buffer<T>(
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

pub(super) fn create_rgba_texture(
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

pub(super) fn create_sampler(
    device: &ID3D11Device,
    options: TextureOptions,
) -> Result<ID3D11SamplerState> {
    let filter = match (options.minification, options.magnification) {
        (TextureFilter::Nearest, TextureFilter::Nearest) => D3D11_FILTER_MIN_MAG_MIP_POINT,
        _ => D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    };
    let address = match options.wrap_mode {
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
