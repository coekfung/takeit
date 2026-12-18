use egui::epaint::Primitive;
use egui::{
    ClippedPrimitive, Color32, Rect, TextureFilter, TextureId, TextureOptions, TextureWrapMode,
};

const MAX_DIM_ALPHA: f32 = 96.0 / 255.0;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct BgUniforms {
    pub screen_size: [f32; 2],
    _pad0: [f32; 2],
    pub selection: [f32; 4],
    pub dim_alpha: f32,
    pub has_selection: u32,
    _pad1: [f32; 2],
}

impl BgUniforms {
    pub(super) fn new(
        screen_size: [f32; 2],
        dim_opacity: f32,
        selection_rect: Option<Rect>,
    ) -> Self {
        let (selection, has_selection) = match selection_rect {
            Some(r) => ([r.min.x, r.min.y, r.max.x, r.max.y], 1),
            None => ([0.0; 4], 0),
        };
        Self {
            screen_size,
            _pad0: [0.0; 2],
            selection,
            dim_alpha: dim_opacity.clamp(0.0, 1.0) * MAX_DIM_ALPHA,
            has_selection,
            _pad1: [0.0; 2],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct GpuVertex {
    pub pos: [f32; 2],
    pub uv: [f32; 2],
    pub color: [u8; 4],
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct SamplerKey {
    pub min_filter: TextureFilter,
    pub mag_filter: TextureFilter,
    pub wrap_mode: TextureWrapMode,
}

impl SamplerKey {
    pub(super) const NEAREST_CLAMP: Self = Self {
        min_filter: TextureFilter::Nearest,
        mag_filter: TextureFilter::Nearest,
        wrap_mode: TextureWrapMode::ClampToEdge,
    };
}

impl From<TextureOptions> for SamplerKey {
    fn from(options: TextureOptions) -> Self {
        Self {
            min_filter: options.minification,
            mag_filter: options.magnification,
            wrap_mode: options.wrap_mode,
        }
    }
}

pub(super) struct DrawCmd {
    /// `[min_x, min_y, max_x, max_y]` in framebuffer pixels.
    pub scissor: [u32; 4],
    pub texture_id: TextureId,
    pub vertex_offset: usize,
    pub index_offset: usize,
    pub index_count: usize,
}

pub(super) struct EguiBatch {
    pub vertices: Vec<GpuVertex>,
    pub indices: Vec<u32>,
    pub draws: Vec<DrawCmd>,
}

impl EguiBatch {
    pub(super) fn build(
        primitives: &[ClippedPrimitive],
        pixels_per_point: f32,
        fb_width: u32,
        fb_height: u32,
    ) -> Self {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        let mut draws = Vec::new();

        for clipped in primitives {
            let Primitive::Mesh(mesh) = &clipped.primitive else {
                continue;
            };
            if mesh.vertices.is_empty() || mesh.indices.is_empty() {
                continue;
            }
            let Some(scissor) =
                compute_scissor(clipped.clip_rect, pixels_per_point, fb_width, fb_height)
            else {
                continue;
            };
            let vertex_offset = vertices.len();
            let index_offset = indices.len();
            vertices.extend(mesh.vertices.iter().map(|v| GpuVertex {
                pos: [v.pos.x, v.pos.y],
                uv: [v.uv.x, v.uv.y],
                color: v.color.to_array(),
            }));
            indices.extend_from_slice(&mesh.indices);
            draws.push(DrawCmd {
                scissor,
                texture_id: mesh.texture_id,
                vertex_offset,
                index_offset,
                index_count: mesh.indices.len(),
            });
        }

        Self {
            vertices,
            indices,
            draws,
        }
    }
}

pub(super) fn color32_as_bytes(pixels: &[Color32]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(pixels.as_ptr().cast::<u8>(), pixels.len() * 4) }
}

fn compute_scissor(
    clip_rect: Rect,
    pixels_per_point: f32,
    fb_width: u32,
    fb_height: u32,
) -> Option<[u32; 4]> {
    let min_x = (clip_rect.min.x * pixels_per_point)
        .floor()
        .clamp(0.0, fb_width as f32) as u32;
    let min_y = (clip_rect.min.y * pixels_per_point)
        .floor()
        .clamp(0.0, fb_height as f32) as u32;
    let max_x = (clip_rect.max.x * pixels_per_point)
        .ceil()
        .clamp(min_x as f32, fb_width as f32) as u32;
    let max_y = (clip_rect.max.y * pixels_per_point)
        .ceil()
        .clamp(min_y as f32, fb_height as f32) as u32;
    (max_x > min_x && max_y > min_y).then_some([min_x, min_y, max_x, max_y])
}

#[cfg(test)]
mod tests {
    use std::mem::size_of;

    use super::*;

    #[test]
    fn gpu_struct_layouts_match_shaders() {
        assert_eq!(size_of::<BgUniforms>(), 48);
        assert_eq!(size_of::<GpuVertex>(), 20);
    }
}
