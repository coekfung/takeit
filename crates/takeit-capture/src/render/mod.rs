mod screenshot;

use anyhow::Result;
use takeit_egui::{EguiFrame, EguiRenderer};
use takeit_gfx::{Gpu, PassAction, SamplerDesc, TextureId};

use screenshot::ScreenshotPipeline;

const SCREENSHOT_TEXTURE_ID: u64 = 0;

/// Platform-agnostic two-pass overlay renderer (screenshot background + egui HUD).
pub(crate) struct OverlayRenderer<G: Gpu> {
    gpu: G,
    screenshot: ScreenshotPipeline,
    egui: EguiRenderer,
}

impl<G: Gpu> OverlayRenderer<G> {
    pub(crate) fn new(mut gpu: G) -> Result<Self> {
        let screenshot = ScreenshotPipeline::new(&mut gpu)?;
        let egui = EguiRenderer::new(&mut gpu)?;
        Ok(Self {
            gpu,
            screenshot,
            egui,
        })
    }

    pub(crate) fn gpu(&self) -> &G {
        &self.gpu
    }

    pub(crate) fn gpu_mut(&mut self) -> &mut G {
        &mut self.gpu
    }

    pub(crate) fn set_screenshot(&mut self, texture: TextureId) -> Result<egui::TextureId> {
        self.screenshot.set_texture(&mut self.gpu, texture);
        self.egui.register_user_texture(
            &mut self.gpu,
            SCREENSHOT_TEXTURE_ID,
            texture,
            SamplerDesc::NEAREST_CLAMP,
        )
    }

    pub(crate) fn render(&mut self, target: &G::Target, mut frame: EguiFrame) -> Result<()> {
        let result = self
            .egui
            .update_textures(&mut self.gpu, &mut frame.textures_delta)
            .and_then(|()| {
                self.gpu.render_pass(target, PassAction::DontCare, |pass| {
                    self.screenshot.draw(pass)?;
                    self.egui.draw(pass, &frame)
                })
            });
        self.egui
            .free_textures(&mut self.gpu, &mut frame.textures_delta);
        result
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use takeit_gfx::MetalGpu;

    use super::*;

    #[test]
    fn metal_overlay_pipelines_compile() {
        if let Ok(gpu) = MetalGpu::new() {
            OverlayRenderer::new(gpu).expect("Metal shaders and pipelines should compile");
        }
    }
}
