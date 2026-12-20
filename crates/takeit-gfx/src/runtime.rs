use anyhow::{Context, Result, bail};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Handle {
    index: u32,
    generation: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BufferId(pub(crate) Handle);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureId(pub(crate) Handle);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SamplerId(pub(crate) Handle);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShaderId(pub(crate) Handle);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PipelineId(pub(crate) Handle);

struct Slot<T> {
    generation: u32,
    value: Option<T>,
}

/// Generational slot arena backing GPU resource handles.
pub(crate) struct Pool<T> {
    slots: Vec<Slot<T>>,
    free: Vec<u32>,
}

impl<T> Pool<T> {
    pub(crate) fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
        }
    }

    pub(crate) fn insert(&mut self, value: T) -> Handle {
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index as usize];
            slot.value = Some(value);
            Handle {
                index,
                generation: slot.generation,
            }
        } else {
            let index = self.slots.len() as u32;
            self.slots.push(Slot {
                generation: 1,
                value: Some(value),
            });
            Handle {
                index,
                generation: 1,
            }
        }
    }

    pub(crate) fn get(&self, handle: Handle) -> Option<&T> {
        let slot = self.slots.get(handle.index as usize)?;
        (slot.generation == handle.generation)
            .then_some(slot.value.as_ref())
            .flatten()
    }

    pub(crate) fn get_mut(&mut self, handle: Handle) -> Option<&mut T> {
        let slot = self.slots.get_mut(handle.index as usize)?;
        (slot.generation == handle.generation)
            .then_some(slot.value.as_mut())
            .flatten()
    }

    pub(crate) fn remove(&mut self, handle: Handle) -> Option<T> {
        let slot = self.slots.get_mut(handle.index as usize)?;
        if slot.generation != handle.generation {
            return None;
        }
        let value = slot.value.take()?;
        slot.generation = slot.generation.wrapping_add(1).max(1);
        self.free.push(handle.index);
        Some(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    Rgba8Unorm,
    Bgra8Unorm,
}

impl PixelFormat {
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgba8Unorm | Self::Bgra8Unorm => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureDesc {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FilterMode {
    Nearest,
    Linear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AddressMode {
    ClampToEdge,
    Repeat,
    MirroredRepeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SamplerDesc {
    pub min_filter: FilterMode,
    pub mag_filter: FilterMode,
    pub address_u: AddressMode,
    pub address_v: AddressMode,
}

impl SamplerDesc {
    pub const NEAREST_CLAMP: Self = Self {
        min_filter: FilterMode::Nearest,
        mag_filter: FilterMode::Nearest,
        address_u: AddressMode::ClampToEdge,
        address_v: AddressMode::ClampToEdge,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BufferType {
    Vertex,
    Index,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BufferUsage {
    Immutable,
    Stream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BufferDesc {
    pub kind: BufferType,
    pub usage: BufferUsage,
    /// Initial byte capacity for `Stream` buffers (ignored when initial data is provided).
    pub size: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndexType {
    U16,
    U32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VertexFormat {
    Float2,
    Float3,
    Float4,
    UByte4Norm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VertexBufferLayout {
    pub stride: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VertexAttr {
    /// HLSL semantic name (e.g. `"POSITION"`, `"TEXCOORD"`, `"COLOR"`).
    /// Metal binds attributes sequentially by index (`[[attribute(0)]]`, ...).
    pub name: &'static str,
    pub semantic_index: u32,
    pub format: VertexFormat,
    pub offset: usize,
    pub buffer_slot: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlendFactor {
    Zero,
    One,
    SrcAlpha,
    OneMinusSrcAlpha,
    DstAlpha,
    OneMinusDstAlpha,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlendOp {
    Add,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlendEquation {
    pub src: BlendFactor,
    pub dst: BlendFactor,
    pub op: BlendOp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlendState {
    pub color: BlendEquation,
    pub alpha: BlendEquation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShaderStage {
    Vertex,
    Fragment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UniformBlockDesc {
    pub stage: ShaderStage,
    pub slot: u32,
    pub size: usize,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug)]
pub struct ShaderProgram<'a> {
    pub source: &'a str,
    pub vs_entry: &'a str,
    pub fs_entry: &'a str,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug)]
pub struct ShaderProgram<'a> {
    pub vs_dxbc: &'a [u8],
    pub ps_dxbc: &'a [u8],
}

/// Build a platform-native [`ShaderProgram`] without `#[cfg]` boilerplate at call sites.
///
/// On macOS this embeds the Metal shader source at `metal`. On Windows it embeds
/// `<name>.vs.dxbc` and `<name>.ps.dxbc` generated in `OUT_DIR` by `build.rs`.
#[cfg(target_os = "macos")]
#[macro_export]
macro_rules! shader_program {
    (name: $name:literal, metal: $metal_path:literal, vs: $vs:literal, fs: $fs:literal $(,)?) => {
        $crate::ShaderProgram {
            source: include_str!($metal_path),
            vs_entry: $vs,
            fs_entry: $fs,
        }
    };
}

/// Build a platform-native [`ShaderProgram`] without `#[cfg]` boilerplate at call sites.
///
/// On macOS this embeds the Metal shader source at `metal`. On Windows it embeds
/// `<name>.vs.dxbc` and `<name>.ps.dxbc` generated in `OUT_DIR` by `build.rs`.
#[cfg(target_os = "windows")]
#[macro_export]
macro_rules! shader_program {
    (name: $name:literal, metal: $metal_path:literal, vs: $vs:literal, fs: $fs:literal $(,)?) => {
        $crate::ShaderProgram {
            vs_dxbc: include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".vs.dxbc")),
            ps_dxbc: include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".ps.dxbc")),
        }
    };
}

#[derive(Clone, Copy, Debug)]
pub struct ShaderDesc<'a> {
    pub program: ShaderProgram<'a>,
    pub uniforms: &'a [UniformBlockDesc],
}

#[derive(Clone, Copy, Debug)]
pub struct PipelineDesc<'a> {
    pub shader: ShaderId,
    pub vertex_buffers: &'a [VertexBufferLayout],
    pub vertex_attrs: &'a [VertexAttr],
    pub blend: Option<BlendState>,
    pub index_type: IndexType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScissorRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug)]
pub enum PassAction {
    DontCare,
    Clear([f32; 4]),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Bindings<'a> {
    pub vertex_buffers: &'a [BufferId],
    pub index_buffer: Option<BufferId>,
    pub textures: &'a [(TextureId, SamplerId)],
}

/// Session-scoped minimal GPU backend modeled after `sokol_gfx` / `miniquad`.
///
/// Resource binding contract across both backends:
/// - Uniform blocks bind at `slot` (`[[buffer(slot)]]` in MSL, `register(b<slot>)` in HLSL).
/// - Fragment textures & samplers bind at `slot` (`[[texture(slot)]]`/`[[sampler(slot)]]` in MSL,
///   `register(t<slot>)`/`register(s<slot>)` in HLSL).
/// - Vertex attributes bind via `[[stage_in]]` `[[attribute(i)]]` in MSL and HLSL semantics in D3D11.
pub trait Gpu {
    type Target: ?Sized;
    type Pass<'a>: RenderPass
    where
        Self: 'a;

    fn create_shader(&mut self, desc: ShaderDesc<'_>) -> Result<ShaderId>;
    fn create_pipeline(&mut self, desc: PipelineDesc<'_>) -> Result<PipelineId>;

    fn create_buffer(&mut self, desc: BufferDesc, data: Option<&[u8]>) -> Result<BufferId>;
    fn update_buffer(&mut self, id: BufferId, data: &[u8]) -> Result<()>;
    fn delete_buffer(&mut self, id: BufferId);

    fn create_texture(&mut self, desc: TextureDesc, data: Option<&[u8]>) -> Result<TextureId>;
    fn update_texture_region(
        &mut self,
        id: TextureId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        data: &[u8],
    ) -> Result<()>;
    fn delete_texture(&mut self, id: TextureId);

    fn create_sampler(&mut self, desc: SamplerDesc) -> Result<SamplerId>;

    /// Begin a render pass on `target`, run `draw`, always close encoding, and present on success.
    fn render_pass(
        &mut self,
        target: &Self::Target,
        action: PassAction,
        draw: impl FnOnce(&mut Self::Pass<'_>) -> Result<()>,
    ) -> Result<()>;
}

/// Active render pass encoder. Call `apply_pipeline` before `apply_bindings`, `apply_uniforms`, or `draw*`.
pub trait RenderPass {
    fn size(&self) -> [u32; 2];
    fn update_buffer(&mut self, id: BufferId, data: &[u8]) -> Result<()>;
    fn apply_pipeline(&mut self, pipeline: PipelineId) -> Result<()>;
    fn apply_bindings(&mut self, bindings: &Bindings<'_>) -> Result<()>;
    fn apply_uniforms(&mut self, stage: ShaderStage, slot: u32, data: &[u8]) -> Result<()>;
    fn apply_scissor(&mut self, rect: ScissorRect);
    fn draw(&mut self, base_vertex: u32, vertex_count: u32) -> Result<()>;
    fn draw_indexed(&mut self, base_index: u32, index_count: u32, base_vertex: i32) -> Result<()>;
}

pub(crate) fn validate_texture_bytes(
    width: u32,
    height: u32,
    format: PixelFormat,
    data: &[u8],
) -> Result<usize> {
    if width == 0 || height == 0 {
        bail!("cannot upload empty texture region ({width}x{height})");
    }
    let row_bytes = (width as usize)
        .checked_mul(format.bytes_per_pixel())
        .context("texture row byte size overflow")?;
    let expected = row_bytes
        .checked_mul(height as usize)
        .context("texture byte size overflow")?;
    if data.len() != expected {
        bail!(
            "texture data length {} does not match {width}x{height} ({expected} bytes)",
            data.len()
        );
    }
    Ok(row_bytes)
}

pub(crate) fn validate_texture_bounds(
    tex_w: u32,
    tex_h: u32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Result<()> {
    let end_x = x.checked_add(width).context("texture update x overflow")?;
    let end_y = y.checked_add(height).context("texture update y overflow")?;
    if end_x > tex_w || end_y > tex_h {
        bail!(
            "texture update region ({x}, {y}, {width}x{height}) exceeds texture bounds {tex_w}x{tex_h}"
        );
    }
    Ok(())
}

pub(crate) fn clamp_scissor(rect: ScissorRect, [fb_w, fb_h]: [u32; 2]) -> ScissorRect {
    let x = rect.x.min(fb_w);
    let y = rect.y.min(fb_h);
    let width = rect.width.min(fb_w - x);
    let height = rect.height.min(fb_h - y);
    ScissorRect {
        x,
        y,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_reuses_slots_and_rejects_stale_handles() {
        let mut pool = Pool::new();
        let a = pool.insert(10);
        let b = pool.insert(20);
        assert_eq!(pool.get(a), Some(&10));
        assert_eq!(pool.get(b), Some(&20));

        assert_eq!(pool.remove(a), Some(10));
        assert_eq!(pool.get(a), None);
        assert_eq!(pool.remove(a), None);

        let c = pool.insert(30);
        assert_eq!(c.index, a.index);
        assert_ne!(c.generation, a.generation);
        assert_eq!(pool.get(a), None);
        assert_eq!(pool.get(c), Some(&30));
    }

    #[test]
    fn clamp_scissor_keeps_rect_within_framebuffer() {
        assert_eq!(
            clamp_scissor(
                ScissorRect {
                    x: 90,
                    y: 40,
                    width: 50,
                    height: 30,
                },
                [100, 60]
            ),
            ScissorRect {
                x: 90,
                y: 40,
                width: 10,
                height: 20,
            }
        );
        assert_eq!(
            clamp_scissor(
                ScissorRect {
                    x: 200,
                    y: 100,
                    width: 10,
                    height: 10,
                },
                [100, 60]
            ),
            ScissorRect {
                x: 100,
                y: 60,
                width: 0,
                height: 0,
            }
        );
    }
}
