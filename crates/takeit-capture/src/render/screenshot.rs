use anyhow::{Context, Result};
use takeit_gfx::{
    Bindings, Gpu, IndexType, PipelineDesc, PipelineId, RenderPass, SamplerDesc, SamplerId,
    ShaderDesc, TextureId, shader_program,
};

/// Fullscreen triangle pass displaying the captured screen texture.
pub(super) struct ScreenshotPipeline {
    pipeline: PipelineId,
    sampler: SamplerId,
    texture: Option<TextureId>,
}

impl ScreenshotPipeline {
    pub(super) fn new<G: Gpu>(gpu: &mut G) -> Result<Self> {
        let shader = gpu.create_shader(ShaderDesc {
            program: shader_program!(name: "screenshot", vs: "bg_vs", fs: "bg_fs"),
            uniforms: &[],
        })?;
        let pipeline = gpu.create_pipeline(PipelineDesc {
            shader,
            vertex_buffers: &[],
            vertex_attrs: &[],
            blend: None,
            index_type: IndexType::U32,
        })?;
        let sampler = gpu.create_sampler(SamplerDesc::NEAREST_CLAMP)?;
        Ok(Self {
            pipeline,
            sampler,
            texture: None,
        })
    }

    pub(super) fn set_texture<G: Gpu>(&mut self, gpu: &mut G, texture: TextureId) {
        if let Some(previous) = self.texture.replace(texture) {
            gpu.delete_texture(previous);
        }
    }

    pub(super) fn draw(&self, pass: &mut impl RenderPass) -> Result<()> {
        let texture = self.texture.context("screenshot not bound")?;
        pass.apply_pipeline(self.pipeline)?;
        pass.apply_bindings(&Bindings {
            vertex_buffers: &[],
            index_buffer: None,
            textures: &[(texture, self.sampler)],
        })?;
        pass.draw(0, 3)
    }
}
