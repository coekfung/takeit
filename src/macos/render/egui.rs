use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::mem::{size_of, size_of_val};
use std::ptr::NonNull;

use anyhow::{Context, Result};
use egui::epaint::Vertex;
use egui::{ImageData, TextureId, TextureOptions, TexturesDelta};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLBuffer, MTLDevice, MTLIndexType, MTLLibrary, MTLPrimitiveType, MTLRenderCommandEncoder,
    MTLRenderPipelineState, MTLResourceOptions, MTLSamplerState, MTLScissorRect, MTLTexture,
};

use super::{build_pipeline, create_rgba_texture, create_sampler, upload_region};
use crate::ui::frame::{EguiFrame, color32_as_bytes};

#[repr(C)]
#[derive(Clone, Copy)]
struct EguiUniforms {
    screen_size: [f32; 2],
}

struct EguiTexture {
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    options: TextureOptions,
}

/// Owns the pipeline and the textures referenced by egui meshes.
pub(super) struct EguiPipeline {
    state: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    samplers: HashMap<TextureOptions, Retained<ProtocolObject<dyn MTLSamplerState>>>,
    textures: HashMap<TextureId, EguiTexture>,
}

impl EguiPipeline {
    pub(super) fn new(
        device: &ProtocolObject<dyn MTLDevice>,
        library: &ProtocolObject<dyn MTLLibrary>,
    ) -> Result<Self> {
        Ok(Self {
            state: build_pipeline(device, library, "egui_vs", "egui_fs", true)?,
            samplers: HashMap::new(),
            textures: HashMap::new(),
        })
    }

    pub(super) fn update_textures(
        &mut self,
        device: &ProtocolObject<dyn MTLDevice>,
        delta: &mut TexturesDelta,
    ) -> Result<()> {
        for (id, deltas) in delta.set.drain() {
            for image_delta in deltas {
                let ImageData::Color(image) = image_delta.image;
                let [width, height] = image.resolution();
                let bytes = color32_as_bytes(image.pixels());
                let options = image_delta.options;
                if let Entry::Vacant(entry) = self.samplers.entry(options) {
                    entry.insert(create_sampler(device, options)?);
                }

                if let Some([x, y]) = image_delta.pos
                    && let Some(existing) = self.textures.get_mut(&id)
                {
                    upload_region(&existing.texture, x, y, width, height, bytes);
                    existing.options = options;
                } else {
                    let texture = create_rgba_texture(device, width, height)?;
                    upload_region(&texture, 0, 0, width, height, bytes);
                    self.textures.insert(id, EguiTexture { texture, options });
                }
            }
        }
        Ok(())
    }

    pub(super) fn draw(
        &self,
        device: &ProtocolObject<dyn MTLDevice>,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        size: [u32; 2],
        frame: &EguiFrame,
    ) -> Result<()> {
        let batch = frame.batch(size);
        if batch.draws.is_empty() {
            return Ok(());
        }

        let vertex_buf = upload_buffer(device, &batch.vertices, "vertex")?;
        let index_buf = upload_buffer(device, &batch.indices, "index")?;
        let uniforms = EguiUniforms {
            screen_size: frame.screen_size,
        };

        encoder.setRenderPipelineState(&self.state);
        unsafe {
            encoder.setVertexBytes_length_atIndex(
                NonNull::from(&uniforms).cast(),
                size_of::<EguiUniforms>(),
                1,
            );
        }

        for cmd in batch.draws {
            let Some(entry) = self.textures.get(&cmd.texture_id) else {
                continue;
            };
            let Some(sampler) = self.samplers.get(&entry.options) else {
                continue;
            };
            let [min_x, min_y, max_x, max_y] = cmd.scissor;
            encoder.setScissorRect(MTLScissorRect {
                x: min_x as usize,
                y: min_y as usize,
                width: (max_x - min_x) as usize,
                height: (max_y - min_y) as usize,
            });
            unsafe {
                encoder.setVertexBuffer_offset_atIndex(
                    Some(&vertex_buf),
                    cmd.vertex_offset * size_of::<Vertex>(),
                    0,
                );
                encoder.setFragmentTexture_atIndex(Some(&entry.texture), 0);
                encoder.setFragmentSamplerState_atIndex(Some(sampler), 0);
                encoder.drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset(
                    MTLPrimitiveType::Triangle,
                    cmd.index_count,
                    MTLIndexType::UInt32,
                    &index_buf,
                    cmd.index_offset * size_of::<u32>(),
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

fn upload_buffer<T>(
    device: &ProtocolObject<dyn MTLDevice>,
    data: &[T],
    kind: &str,
) -> Result<Retained<ProtocolObject<dyn MTLBuffer>>> {
    unsafe {
        device.newBufferWithBytes_length_options(
            NonNull::new(data.as_ptr().cast_mut().cast()).unwrap(),
            size_of_val(data),
            MTLResourceOptions::StorageModeShared,
        )
    }
    .with_context(|| format!("failed to allocate Metal {kind} buffer"))
}
