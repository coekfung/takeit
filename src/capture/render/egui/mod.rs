#[cfg(target_os = "windows")]
pub(super) mod d3d11;
#[cfg(target_os = "macos")]
pub(super) mod metal;

use egui::epaint::{Primitive, Vertex};
use egui::{ClippedPrimitive, Color32, Rect, TextureId, TexturesDelta};

/// One egui pass in logical points. The render target supplies the physical pixel size.
pub struct EguiFrame {
    pub screen_size: [f32; 2],
    pub pixels_per_point: f32,
    pub primitives: Vec<ClippedPrimitive>,
    pub textures_delta: TexturesDelta,
}

struct DrawCmd {
    /// `[min_x, min_y, max_x, max_y]` in framebuffer pixels.
    scissor: [u32; 4],
    texture_id: TextureId,
    vertex_offset: usize,
    index_offset: usize,
    index_count: usize,
}

struct EguiBatch {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
    draws: Vec<DrawCmd>,
}

impl EguiFrame {
    /// Pack meshes in paint order, keeping each mesh's indices relative to its first vertex.
    fn batch(&self, [width, height]: [u32; 2]) -> EguiBatch {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        let mut draws = Vec::new();

        for clipped in &self.primitives {
            let Primitive::Mesh(mesh) = &clipped.primitive else {
                continue;
            };
            if mesh.vertices.is_empty() || mesh.indices.is_empty() {
                continue;
            }
            let Some(scissor) =
                compute_scissor(clipped.clip_rect, self.pixels_per_point, width, height)
            else {
                continue;
            };
            let vertex_offset = vertices.len();
            let index_offset = indices.len();
            vertices.extend_from_slice(&mesh.vertices);
            indices.extend_from_slice(&mesh.indices);
            draws.push(DrawCmd {
                scissor,
                texture_id: mesh.texture_id,
                vertex_offset,
                index_offset,
                index_count: mesh.indices.len(),
            });
        }

        EguiBatch {
            vertices,
            indices,
            draws,
        }
    }
}

fn color32_as_bytes(pixels: &[Color32]) -> &[u8] {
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
    use std::mem::{offset_of, size_of};

    use super::*;

    #[test]
    fn vertex_layout_matches_shaders() {
        // Both backends upload egui vertices directly.
        assert_eq!(size_of::<Vertex>(), 20);
        assert_eq!(offset_of!(Vertex, pos), 0);
        assert_eq!(offset_of!(Vertex, uv), 8);
        assert_eq!(offset_of!(Vertex, color), 16);
    }
}
