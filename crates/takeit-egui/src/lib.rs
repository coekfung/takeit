mod frame;

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::mem::{offset_of, size_of, size_of_val};

use anyhow::Result;
use egui::epaint::Vertex;
use egui::{ImageData, TextureFilter, TextureOptions, TextureWrapMode, TexturesDelta};
use takeit_gfx::{
    AddressMode, Bindings, BlendEquation, BlendFactor, BlendOp, BlendState, BufferDesc, BufferId,
    BufferType, BufferUsage, FilterMode, Gpu, IndexType, PipelineDesc, PipelineId, PixelFormat,
    RenderPass, SamplerDesc, SamplerId, ShaderDesc, ShaderStage, TextureDesc,
    TextureId as GfxTextureId, UniformBlockDesc, VertexAttr, VertexBufferLayout, VertexFormat,
    shader_program,
};

pub use frame::EguiFrame;
use frame::color32_as_bytes;

#[repr(C)]
#[derive(Clone, Copy)]
struct EguiUniforms {
    screen_size: [f32; 2],
}

/// Renders `egui` paint primitives into an active [`RenderPass`] on top of [`Gpu`].
pub struct EguiRenderer {
    pipeline: PipelineId,
    vertex_buf: BufferId,
    index_buf: BufferId,
    samplers: HashMap<SamplerDesc, SamplerId>,
    textures: HashMap<egui::TextureId, (GfxTextureId, SamplerDesc)>,
}

impl EguiRenderer {
    pub fn new<G: Gpu>(gpu: &mut G) -> Result<Self> {
        let shader = gpu.create_shader(ShaderDesc {
            program: shader_program!(name: "egui", vs: "egui_vs", fs: "egui_fs"),
            uniforms: &[UniformBlockDesc {
                stage: ShaderStage::Vertex,
                slot: 0,
                size: size_of::<EguiUniforms>(),
            }],
        })?;

        let pipeline = gpu.create_pipeline(PipelineDesc {
            shader,
            vertex_buffers: &[VertexBufferLayout {
                stride: size_of::<Vertex>(),
            }],
            vertex_attrs: &[
                VertexAttr {
                    name: "POSITION",
                    semantic_index: 0,
                    format: VertexFormat::Float2,
                    offset: offset_of!(Vertex, pos),
                    buffer_slot: 0,
                },
                VertexAttr {
                    name: "TEXCOORD",
                    semantic_index: 0,
                    format: VertexFormat::Float2,
                    offset: offset_of!(Vertex, uv),
                    buffer_slot: 0,
                },
                VertexAttr {
                    name: "COLOR",
                    semantic_index: 0,
                    format: VertexFormat::UByte4Norm,
                    offset: offset_of!(Vertex, color),
                    buffer_slot: 0,
                },
            ],
            blend: Some(BlendState {
                color: BlendEquation {
                    src: BlendFactor::One,
                    dst: BlendFactor::OneMinusSrcAlpha,
                    op: BlendOp::Add,
                },
                alpha: BlendEquation {
                    src: BlendFactor::OneMinusDstAlpha,
                    dst: BlendFactor::One,
                    op: BlendOp::Add,
                },
            }),
            index_type: IndexType::U32,
        })?;

        let vertex_buf = gpu.create_buffer(
            BufferDesc {
                kind: BufferType::Vertex,
                usage: BufferUsage::Stream,
                size: 0,
            },
            None,
        )?;
        let index_buf = gpu.create_buffer(
            BufferDesc {
                kind: BufferType::Index,
                usage: BufferUsage::Stream,
                size: 0,
            },
            None,
        )?;

        Ok(Self {
            pipeline,
            vertex_buf,
            index_buf,
            samplers: HashMap::new(),
            textures: HashMap::new(),
        })
    }

    pub fn register_user_texture<G: Gpu>(
        &mut self,
        gpu: &mut G,
        id: u64,
        texture: GfxTextureId,
        sampler: SamplerDesc,
    ) -> Result<egui::TextureId> {
        if let Entry::Vacant(entry) = self.samplers.entry(sampler) {
            entry.insert(gpu.create_sampler(sampler)?);
        }
        let tex_id = egui::TextureId::User(id);
        self.textures.insert(tex_id, (texture, sampler));
        Ok(tex_id)
    }

    pub fn update_textures<G: Gpu>(
        &mut self,
        gpu: &mut G,
        delta: &mut TexturesDelta,
    ) -> Result<()> {
        for (id, deltas) in delta.set.drain() {
            for image_delta in deltas {
                let ImageData::Color(image) = image_delta.image;
                let [width, height] = image.resolution();
                let bytes = color32_as_bytes(image.pixels());
                let sampler = map_sampler_desc(image_delta.options);
                if let Entry::Vacant(entry) = self.samplers.entry(sampler) {
                    entry.insert(gpu.create_sampler(sampler)?);
                }

                if let Some([x, y]) = image_delta.pos
                    && let Some(&mut (tex_id, ref mut current_sampler)) = self.textures.get_mut(&id)
                {
                    gpu.update_texture_region(
                        tex_id,
                        x as u32,
                        y as u32,
                        width as u32,
                        height as u32,
                        bytes,
                    )?;
                    *current_sampler = sampler;
                } else {
                    let tex_id = gpu.create_texture(
                        TextureDesc {
                            width: width as u32,
                            height: height as u32,
                            format: PixelFormat::Rgba8Unorm,
                        },
                        Some(bytes),
                    )?;
                    if let Some((old, _)) = self.textures.insert(id, (tex_id, sampler)) {
                        gpu.delete_texture(old);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn draw(&self, pass: &mut impl RenderPass, frame: &EguiFrame) -> Result<()> {
        let batch = frame.batch(pass.size());
        if batch.draws.is_empty() {
            return Ok(());
        }

        pass.update_buffer(self.vertex_buf, slice_as_bytes(&batch.vertices))?;
        pass.update_buffer(self.index_buf, slice_as_bytes(&batch.indices))?;

        let uniforms = EguiUniforms {
            screen_size: frame.screen_size,
        };
        pass.apply_pipeline(self.pipeline)?;
        pass.apply_uniforms(
            ShaderStage::Vertex,
            0,
            slice_as_bytes(std::slice::from_ref(&uniforms)),
        )?;

        for cmd in batch.draws {
            let Some(&(tex_id, sampler_desc)) = self.textures.get(&cmd.texture_id) else {
                continue;
            };
            let Some(&sampler_id) = self.samplers.get(&sampler_desc) else {
                continue;
            };
            pass.apply_scissor(cmd.scissor);
            pass.apply_bindings(&Bindings {
                vertex_buffers: &[self.vertex_buf],
                index_buffer: Some(self.index_buf),
                textures: &[(tex_id, sampler_id)],
            })?;
            pass.draw_indexed(
                cmd.index_offset as u32,
                cmd.index_count as u32,
                cmd.vertex_offset as i32,
            )?;
        }
        Ok(())
    }

    pub fn free_textures<G: Gpu>(&mut self, gpu: &mut G, delta: &mut TexturesDelta) {
        for id in delta.free.drain() {
            if matches!(id, egui::TextureId::Managed(_))
                && let Some((tex_id, _)) = self.textures.remove(&id)
            {
                gpu.delete_texture(tex_id);
            }
        }
    }
}

fn map_sampler_desc(options: TextureOptions) -> SamplerDesc {
    let filter = |f| match f {
        TextureFilter::Nearest => FilterMode::Nearest,
        TextureFilter::Linear => FilterMode::Linear,
    };
    let address = match options.wrap_mode {
        TextureWrapMode::ClampToEdge => AddressMode::ClampToEdge,
        TextureWrapMode::Repeat => AddressMode::Repeat,
        TextureWrapMode::MirroredRepeat => AddressMode::MirroredRepeat,
    };
    SamplerDesc {
        min_filter: filter(options.minification),
        mag_filter: filter(options.magnification),
        address_u: address,
        address_v: address,
    }
}

fn slice_as_bytes<T>(slice: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), size_of_val(slice)) }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use takeit_gfx::MetalGpu;

    use super::*;

    #[test]
    fn metal_egui_pipeline_compiles() {
        if let Ok(mut gpu) = MetalGpu::new() {
            EguiRenderer::new(&mut gpu).expect("Metal egui shader and pipeline should compile");
        }
    }
}
