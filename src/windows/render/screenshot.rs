use anyhow::{Context, Result};
use egui::TextureOptions;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11VertexShader,
};

use super::{compile_shader, create_ps, create_rgba_texture, create_sampler, create_vs};
use crate::windows::capture::CapturedMonitor;

const SHADER_SOURCE: &str = include_str!("screenshot.hlsl");

/// Compiled while capture runs. The texture arrives when the monitor is attached.
pub(super) struct ScreenshotPipeline {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    texture: Option<ID3D11ShaderResourceView>,
}

impl ScreenshotPipeline {
    pub(super) fn new(device: &ID3D11Device) -> Result<Self> {
        let vs = compile_shader(SHADER_SOURCE, "bg_vs\0", "vs_5_0\0")?;
        let ps = compile_shader(SHADER_SOURCE, "bg_fs\0", "ps_5_0\0")?;
        Ok(Self {
            vs: create_vs(device, &vs)?,
            ps: create_ps(device, &ps)?,
            sampler: create_sampler(device, TextureOptions::NEAREST)?,
            texture: None,
        })
    }

    pub(super) fn upload(
        &mut self,
        device: &ID3D11Device,
        monitor: &CapturedMonitor,
    ) -> Result<()> {
        let geom = monitor.geometry;
        let (_, srv) =
            create_rgba_texture(device, geom.pixel_width, geom.pixel_height, &monitor.rgba)?;
        self.texture = Some(srv);
        Ok(())
    }

    pub(super) fn draw(&self, context: &ID3D11DeviceContext) -> Result<()> {
        let texture = self.texture.as_ref().context("screenshot not uploaded")?;
        unsafe {
            context.OMSetBlendState(None, None, u32::MAX);
            context.IASetInputLayout(None);
            context.VSSetShader(&self.vs, None);
            context.PSSetShader(&self.ps, None);
            context.PSSetShaderResources(0, Some(&[Some(texture.clone())]));
            context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            context.Draw(3, 0);
        }
        Ok(())
    }
}
