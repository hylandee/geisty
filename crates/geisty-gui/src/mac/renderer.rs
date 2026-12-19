//! Metal renderer: two instanced draw calls per frame (quads, then glyphs)
//! into a `CAMetalLayer` drawable, with three frames in flight.

use std::ffi::c_void;
use std::ops::Range;
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBlendFactor, MTLBuffer, MTLClearColor, MTLCommandBuffer, MTLCommandBufferStatus,
    MTLCommandEncoder, MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable,
    MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType, MTLRegion,
    MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState, MTLResourceOptions, MTLSize, MTLStorageMode, MTLStoreAction,
    MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};

use super::atlas::{Atlas, AtlasChange};
use crate::scene::Scene;
use crate::theme::Rgba;

const SHADERS: &str = include_str!("shaders.metal");
const FRAMES_IN_FLIGHT: usize = 3;

type Device = ProtocolObject<dyn MTLDevice>;
type Buffer = Retained<ProtocolObject<dyn MTLBuffer>>;

/// Per-frame instance buffers, grown on demand and reused.
#[derive(Default)]
struct FrameSlot {
    quads: Option<Buffer>,
    glyphs: Option<Buffer>,
    in_flight: Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>>,
}

/// Owns the Metal device, pipelines, glyph atlas texture and frame buffers.
pub(crate) struct Renderer {
    device: Retained<Device>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    layer: Retained<CAMetalLayer>,
    quad_pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    glyph_pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    atlas: Retained<ProtocolObject<dyn MTLTexture>>,
    slots: [FrameSlot; FRAMES_IN_FLIGHT],
    frame: usize,
}

/// Errors that stop the renderer from starting.
#[derive(Debug)]
pub(crate) enum RendererError {
    /// No Metal device (or command queue) is available.
    NoDevice,
    /// A shader failed to compile or link.
    Shader(String),
}

impl std::fmt::Display for RendererError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoDevice => f.write_str("no Metal device available"),
            Self::Shader(msg) => write!(f, "shader error: {msg}"),
        }
    }
}

impl Renderer {
    /// Creates the device, layer, pipelines and uploads the glyph atlas.
    pub(crate) fn new(atlas: &Atlas) -> Result<Self, RendererError> {
        let device = MTLCreateSystemDefaultDevice().ok_or(RendererError::NoDevice)?;
        let queue = device.newCommandQueue().ok_or(RendererError::NoDevice)?;

        let layer = CAMetalLayer::new();
        layer.setDevice(Some(&device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        layer.setFramebufferOnly(true);
        layer.setMaximumDrawableCount(3);
        layer.setDisplaySyncEnabled(true);

        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADERS), None)
            .map_err(|e| RendererError::Shader(e.localizedDescription().to_string()))?;
        let quad_pipeline = pipeline(&device, &library, "quad_vs", "quad_fs")?;
        let glyph_pipeline = pipeline(&device, &library, "glyph_vs", "glyph_fs")?;
        let atlas = upload_atlas(&device, atlas);

        Ok(Self {
            device,
            queue,
            layer,
            quad_pipeline,
            glyph_pipeline,
            atlas,
            slots: Default::default(),
            frame: 0,
        })
    }

    /// Replaces the glyph atlas (after a display scale change).
    pub(crate) fn set_atlas(&mut self, atlas: &Atlas) {
        self.atlas = upload_atlas(&self.device, atlas);
    }

    /// Brings the GPU copy of the atlas up to date after glyphs were added.
    ///
    /// New glyphs only ever go into space no earlier glyph used, so frames
    /// still in flight never sample the texels this rewrites.
    pub(crate) fn update_atlas(&mut self, atlas: &Atlas, change: &AtlasChange) {
        match change {
            AtlasChange::None => {}
            AtlasChange::Resized => self.set_atlas(atlas),
            AtlasChange::Rows(rows) => copy_rows(&self.atlas, atlas, rows.clone()),
        }
    }

    /// The layer to host in the view.
    pub(crate) fn layer(&self) -> &CAMetalLayer {
        &self.layer
    }

    /// Encodes and presents one frame. Blocks only if the GPU is three frames
    /// behind, or the compositor has no free drawable.
    pub(crate) fn render(&mut self, scene: &Scene, surface: [f32; 2], clear: Rgba) {
        let slot = &mut self.slots[self.frame % FRAMES_IN_FLIGHT];
        self.frame = self.frame.wrapping_add(1);
        if let Some(cb) = slot.in_flight.take()
            && cb.status() != MTLCommandBufferStatus::Completed
        {
            cb.waitUntilCompleted();
        }
        let quads = upload(&self.device, &mut slot.quads, &scene.quads);
        let glyphs = upload(&self.device, &mut slot.glyphs, &scene.glyphs);

        let Some(drawable) = self.layer.nextDrawable() else {
            return;
        };
        let Some(cb) = self.queue.commandBuffer() else {
            return;
        };

        let pass = MTLRenderPassDescriptor::new();
        // SAFETY: index 0 always exists on a render pass descriptor.
        let color = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        color.setTexture(Some(&drawable.texture()));
        color.setLoadAction(MTLLoadAction::Clear);
        color.setStoreAction(MTLStoreAction::Store);
        color.setClearColor(MTLClearColor {
            red: f64::from(clear[0]),
            green: f64::from(clear[1]),
            blue: f64::from(clear[2]),
            alpha: f64::from(clear[3]),
        });
        let Some(enc) = cb.renderCommandEncoderWithDescriptor(&pass) else {
            return;
        };

        let uniforms = surface;
        let draws = [
            (&self.quad_pipeline, quads, scene.quads.len()),
            (&self.glyph_pipeline, glyphs, scene.glyphs.len()),
        ];
        for (pipeline, buffer, count) in draws {
            let Some(buffer) = buffer else { continue };
            enc.setRenderPipelineState(pipeline);
            // SAFETY: buffer index 0 holds `count` instances of the struct
            // this pipeline's vertex shader reads.
            unsafe { enc.setVertexBuffer_offset_atIndex(Some(buffer), 0, 0) };
            // SAFETY: index 1 is the 8-byte `Uniforms` (float2) both vertex
            // shaders read; Metal copies the bytes before returning.
            unsafe {
                enc.setVertexBytes_length_atIndex(
                    NonNull::from(&uniforms).cast::<c_void>(),
                    size_of_val(&uniforms),
                    1,
                );
            };
            // SAFETY: the atlas is the R8 texture `glyph_fs` samples at index 0
            // (unused by `quad_fs`).
            unsafe { enc.setFragmentTexture_atIndex(Some(&self.atlas), 0) };
            // SAFETY: 4 strip vertices x `count` instances, all within the
            // buffer bound above.
            unsafe {
                enc.drawPrimitives_vertexStart_vertexCount_instanceCount(
                    MTLPrimitiveType::TriangleStrip,
                    0,
                    4,
                    count,
                );
            };
        }
        enc.endEncoding();
        let drawable: &ProtocolObject<dyn MTLDrawable> = ProtocolObject::from_ref(&*drawable);
        cb.presentDrawable(drawable);
        cb.commit();
        slot.in_flight = Some(cb);
    }
}

/// Copies `items` into the slot's buffer, growing it (to the next power of two)
/// if needed. Returns `None` for an empty list.
fn upload<'a, T: Copy>(
    device: &Device,
    buffer: &'a mut Option<Buffer>,
    items: &[T],
) -> Option<&'a ProtocolObject<dyn MTLBuffer>> {
    if items.is_empty() {
        return None;
    }
    let bytes = size_of_val(items);
    if buffer.as_ref().is_none_or(|b| b.length() < bytes) {
        let options =
            MTLResourceOptions::StorageModeShared | MTLResourceOptions::CPUCacheModeWriteCombined;
        *buffer = device.newBufferWithLength_options(bytes.next_power_of_two(), options);
    }
    let buffer = buffer.as_deref()?;
    // SAFETY: the buffer is shared-storage, at least `bytes` long, and not in
    // use by the GPU (its frame slot's previous command buffer completed).
    unsafe {
        std::ptr::copy_nonoverlapping(
            items.as_ptr().cast::<u8>(),
            buffer.contents().as_ptr().cast::<u8>(),
            bytes,
        );
    }
    Some(buffer)
}

fn pipeline(
    device: &Device,
    library: &ProtocolObject<dyn MTLLibrary>,
    vertex: &str,
    fragment: &str,
) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, RendererError> {
    let missing = |name: &str| RendererError::Shader(format!("missing shader function {name}"));
    let vs = library
        .newFunctionWithName(&NSString::from_str(vertex))
        .ok_or_else(|| missing(vertex))?;
    let fs = library
        .newFunctionWithName(&NSString::from_str(fragment))
        .ok_or_else(|| missing(fragment))?;
    let desc = MTLRenderPipelineDescriptor::new();
    desc.setVertexFunction(Some(&vs));
    desc.setFragmentFunction(Some(&fs));
    // SAFETY: index 0 always exists on a pipeline descriptor.
    let color = unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) };
    color.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    color.setBlendingEnabled(true);
    color.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
    color.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    color.setSourceAlphaBlendFactor(MTLBlendFactor::One);
    color.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    device
        .newRenderPipelineStateWithDescriptor_error(&desc)
        .map_err(|e| RendererError::Shader(e.localizedDescription().to_string()))
}

fn upload_atlas(device: &Device, atlas: &Atlas) -> Retained<ProtocolObject<dyn MTLTexture>> {
    // SAFETY: valid pixel format and non-zero dimensions.
    let desc = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            MTLPixelFormat::R8Unorm,
            atlas.width,
            atlas.height,
            false,
        )
    };
    desc.setUsage(MTLTextureUsage::ShaderRead);
    desc.setStorageMode(MTLStorageMode::Shared);
    let texture = device
        .newTextureWithDescriptor(&desc)
        .expect("allocating the glyph atlas");
    copy_rows(&texture, atlas, 0..atlas.height);
    texture
}

/// Copies rows `rows` of the atlas bitmap into `texture`.
fn copy_rows(texture: &ProtocolObject<dyn MTLTexture>, atlas: &Atlas, rows: Range<usize>) {
    let rows = rows.start..rows.end.min(atlas.height);
    if rows.is_empty() {
        return;
    }
    let region = MTLRegion {
        origin: MTLOrigin {
            x: 0,
            y: rows.start,
            z: 0,
        },
        size: MTLSize {
            width: atlas.width,
            height: rows.len(),
            depth: 1,
        },
    };
    let bytes = &atlas.pixels[rows.start * atlas.width..rows.end * atlas.width];
    // SAFETY: `bytes` holds `rows.len()` rows of `width` bytes, matching the
    // R8 region, and the texture is at least as tall as the bitmap.
    unsafe {
        texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
            region,
            0,
            NonNull::new(bytes.as_ptr().cast_mut().cast::<c_void>())
                .expect("slice pointer is non-null"),
            atlas.width,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shaders_compile_and_pipelines_link() {
        // CI virtual machines may have no GPU; the shaders are still checked locally.
        if MTLCreateSystemDefaultDevice().is_none() {
            return;
        }
        let atlas = Atlas::system_mono(26.0);
        if let Err(e) = Renderer::new(&atlas) {
            panic!("renderer failed to start: {e}");
        }
    }
}
