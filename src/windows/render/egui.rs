use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::mem::{offset_of, size_of, size_of_val};

use anyhow::{Context, Result};
use egui::epaint::Vertex;
use egui::{ImageData, TextureId, TextureOptions, TexturesDelta};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_INDEX_BUFFER, D3D11_BIND_VERTEX_BUFFER, D3D11_BLEND_DESC,
    D3D11_BLEND_INV_DEST_ALPHA, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD,
    D3D11_BOX, D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_INPUT_ELEMENT_DESC,
    D3D11_INPUT_PER_VERTEX_DATA, D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SUBRESOURCE_DATA,
    D3D11_USAGE_DEFAULT, ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11InputLayout,
    ID3D11PixelShader, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32_FLOAT,
};
use windows::core::s;

use super::{
    D3d11Device, blob_slice, compile_shader, create_constant_buffer, create_ps,
    create_rgba_texture, create_sampler, create_vs, update_dynamic_buffer,
};
use crate::ui::frame::{EguiFrame, color32_as_bytes};

const SHADER_SOURCE: &str = include_str!("egui.hlsl");

#[repr(C)]
#[derive(Clone, Copy)]
struct EguiUniforms {
    screen_size: [f32; 2],
    _pad: [f32; 2],
}

struct EguiTexture {
    texture: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    options: TextureOptions,
}

/// Owns the pipeline and the textures referenced by egui meshes.
pub(super) struct EguiPipeline {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    blend_state: ID3D11BlendState,
    uniforms: ID3D11Buffer,
    samplers: HashMap<TextureOptions, ID3D11SamplerState>,
    textures: HashMap<TextureId, EguiTexture>,
}

impl EguiPipeline {
    pub(super) fn new(device: &ID3D11Device) -> Result<Self> {
        let vs_blob = compile_shader(SHADER_SOURCE, "egui_vs\0", "vs_5_0\0")?;
        let ps_blob = compile_shader(SHADER_SOURCE, "egui_fs\0", "ps_5_0\0")?;

        let vs = create_vs(device, &vs_blob)?;
        let ps = create_ps(device, &ps_blob)?;

        let input_desc = [
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: s!("POSITION"),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: offset_of!(Vertex, pos) as u32,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: s!("TEXCOORD"),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: offset_of!(Vertex, uv) as u32,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
            D3D11_INPUT_ELEMENT_DESC {
                SemanticName: s!("COLOR"),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                InputSlot: 0,
                AlignedByteOffset: offset_of!(Vertex, color) as u32,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            },
        ];
        let mut layout = None;
        unsafe { device.CreateInputLayout(&input_desc, blob_slice(&vs_blob), Some(&mut layout)) }
            .context("failed to create D3D11 input layout")?;
        let layout = layout.context("D3D11 input layout missing")?;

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

        Ok(Self {
            vs,
            ps,
            layout,
            blend_state,
            uniforms: create_constant_buffer(device, size_of::<EguiUniforms>() as u32)?,
            samplers: HashMap::new(),
            textures: HashMap::new(),
        })
    }

    pub(super) fn update_textures(
        &mut self,
        gpu: &D3d11Device,
        delta: &mut TexturesDelta,
    ) -> Result<()> {
        for (id, deltas) in delta.set.drain() {
            for image_delta in deltas {
                let ImageData::Color(image) = image_delta.image;
                let [width, height] = image.resolution();
                let bytes = color32_as_bytes(image.pixels());
                let options = image_delta.options;
                if let Entry::Vacant(entry) = self.samplers.entry(options) {
                    entry.insert(create_sampler(&gpu.device, options)?);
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
                        gpu.context.UpdateSubresource(
                            &existing.texture,
                            0,
                            Some(&region),
                            bytes.as_ptr().cast(),
                            (width * 4) as u32,
                            0,
                        );
                    }
                    existing.options = options;
                } else {
                    let (texture, srv) =
                        create_rgba_texture(&gpu.device, width as u32, height as u32, bytes)?;
                    self.textures.insert(
                        id,
                        EguiTexture {
                            texture,
                            srv,
                            options,
                        },
                    );
                }
            }
        }
        Ok(())
    }

    pub(super) fn draw(
        &self,
        gpu: &D3d11Device,
        size: [u32; 2],
        frame: &EguiFrame,
        origin: POINT,
    ) -> Result<()> {
        let batch = frame.batch(size);
        if batch.draws.is_empty() {
            return Ok(());
        }

        let context = &gpu.context;
        let vb = create_immutable_buffer(
            &gpu.device,
            D3D11_BIND_VERTEX_BUFFER.0 as u32,
            &batch.vertices,
        )?;
        let ib = create_immutable_buffer(
            &gpu.device,
            D3D11_BIND_INDEX_BUFFER.0 as u32,
            &batch.indices,
        )?;

        let uniforms = EguiUniforms {
            screen_size: frame.screen_size,
            _pad: [0.0; 2],
        };
        update_dynamic_buffer(context, &self.uniforms, &uniforms)?;

        let stride = size_of::<Vertex>() as u32;
        let offset = 0u32;
        unsafe {
            context.OMSetBlendState(&self.blend_state, None, u32::MAX);
            context.IASetInputLayout(&self.layout);
            context.IASetVertexBuffers(0, 1, Some(&Some(vb)), Some(&stride), Some(&offset));
            context.IASetIndexBuffer(&ib, DXGI_FORMAT_R32_UINT, 0);
            context.VSSetShader(&self.vs, None);
            context.VSSetConstantBuffers(0, Some(&[Some(self.uniforms.clone())]));
            context.PSSetShader(&self.ps, None);
        }

        for cmd in batch.draws {
            let Some(entry) = self.textures.get(&cmd.texture_id) else {
                continue;
            };
            let Some(sampler) = self.samplers.get(&entry.options) else {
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

    pub(super) fn free_textures(&mut self, delta: &mut TexturesDelta) {
        for id in delta.free.drain() {
            self.textures.remove(&id);
        }
    }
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
