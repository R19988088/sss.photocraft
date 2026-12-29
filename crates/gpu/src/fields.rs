//! Neighbour-reading adjustments' cached fields: line art's `maxDiff` (`C2AdjustmentGPU.ensureLineArtField`)
//! and 细节's parameter-independent luma-blur field.
//!
//! Both adjustments need neighbour work once per ROI into a texture that every appearance slider
//! then reads pointwise. Two things follow, and both matter for the chunked compositor:
//!
//! - no chunk boundary can cut a pixel's neighbours, because the read never leaves the pixel;
//! - dragging the sliders costs one `textureLoad`, not a ring of taps per pixel.
//!
//! The field only covers the drawn region (C3 does the same for its ROI fields), so a render of
//! one screen never pays for the whole canvas. A document too large for one field texture falls
//! back to the per-chunk pass (`fs_adjust_near`).
//!
//! 细节's field is built from the layers below rendered on the GPU through a sibling compositor
//! (sharing the pipelines) into a reused backdrop texture, then one GPU field pass produces the
//! luma blurs. This avoids compositing the backdrop on the CPU and uploading the whole RGBA32F
//! region on every backdrop edit (the previous path took ~100 ms on a 3000×2000 canvas).

use photocraft_doc::Document;
use photocraft_geom::Rect;

use crate::consts::STRIDE;
use crate::convert::{W, words};
use crate::kit::{texture_group, uniform_group};
use crate::plan::{FieldKind, FieldSpec};
use crate::textures::{CachedField, Tex};
use crate::{F, I, Kernel, Plan, U};

/// Most pixels one field texture may hold (16 MiB of R32F); a bigger drawn region keeps the
/// per-chunk ring pass instead of paging the field.
pub(crate) const MAX_FIELD_PIXELS: u64 = 4 << 20;

impl super::Compositor {
    /// Uploads the fields `plan` asks for, reusing the cached ones whose backdrop still holds.
    /// `changed` is the lowest root layer this render changed: a field describes the layers
    /// *below* its adjustment layer, so a change at the adjustment layer's own index (its
    /// sliders, its mask) or above it leaves the field valid, and only a change below it rebuilds
    /// the field. Returns how many fields were built, how many of those the CPU had to compute
    /// because no field pipeline exists, and the pixels they cover.
    pub(crate) fn sync_fields(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        doc: &Document,
        plan: &Plan<'_>,
        changed: Option<usize>,
    ) -> (usize, usize, u64) {
        self.field_views.clear();
        self.field_views.resize(plan.fields.len(), None);
        if plan.fields.is_empty() {
            self.line_fields.clear();
            return (0, 0, 0);
        }
        let mut cached: Vec<Option<CachedField>> = std::mem::take(&mut self.line_fields).into_iter().map(Some).collect();
        let mut out = Vec::new();
        let (mut built, mut on_cpu, mut px) = (0, 0, 0);
        for (slot, spec) in plan.fields.iter().enumerate() {
            // `changed >= spec.layer_index`: the edit is at or above this layer, so everything the
            // field was computed from is untouched. (`changed < layer_index` was the old test, and
            // it rebuilt the field on every appearance-slider tick — a ring of hundreds of taps
            // per pixel each frame, which is what made the panel unusable.)
            let reusable = if changed.is_none_or(|ch| ch >= spec.layer_index) {
                cached.iter().position(|f| matches!(f, Some(f) if f.layer_index == spec.layer_index && f.kind == spec.kind && f.rect == spec.rect))
            } else {
                None
            };
            let fresh = if let Some(at) = reusable {
                cached[at].take().expect("reusable field slot")
            } else {
                built += 1;
                px += u64::from(spec.rect.width()) * u64::from(spec.rect.height());
                // 细节's field holds only parameter-independent luma blurs, so a texture from an
                // earlier (possibly larger) field can be overwritten in place instead of churning
                // a 96 MB allocation every time the layers below change.
                let reuse = cached
                    .iter()
                    .position(|f| matches!(f, Some(f) if field_recyclable(f, spec)))
                    .and_then(|at| cached[at].take())
                    .map(|f| f.texture);
                let (field, cpu) = self.build_field(device, queue, doc, spec, reuse);
                on_cpu += usize::from(cpu);
                field
            };
            self.field_views[slot] = Some(fresh.texture.view.clone());
            out.push(fresh);
        }
        self.line_fields = out;
        (built, on_cpu, px)
    }

    /// The field for `spec`: `true` alongside it when the CPU had to compute it (no pipeline that
    /// renders to a float target).
    fn build_field(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, doc: &Document, spec: &FieldSpec, recycle: Option<Tex>) -> (CachedField, bool) {
        let log = std::env::var_os("PHOTOCRAFT_STAGE_LOG").is_some();
        let t_all = std::time::Instant::now();
        let (w, h) = (spec.rect.width(), spec.rect.height());
        let canvas = doc.bounds();
        let kernel = match spec.kind {
            FieldKind::LineArt { .. } => Kernel::LineField,
            FieldKind::Details => Kernel::DetailsField,
        };
        // Fields run as one GPU pass over the region. Adapters that can't render to a float target
        // keep the CPU field, uploaded as a float texture (`case 29`/`case 32` read it either way).
        let gpu = self.kit.pipelines.contains_key(&(kernel, self.acc_format));
        let t_cpu;
        let (tex, cpu) = match spec.kind {
            FieldKind::LineArt { thickness } => {
                let mut below = doc.clone();
                below.layers.truncate(spec.layer_index);
                let buf = photocraft_compose::render(&below, spec.rect);
                t_cpu = t_all.elapsed().as_secs_f64() * 1000.0;
                let tex = if gpu {
                    let field = Tex::new(device, "pc_line_field", w, h, self.acc_format, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT);
                    let src = upload_rgba(device, queue, "pc_field_src", &buf.px, w, h);
                    let op = field_op(thickness);
                    self.render_field_on(device, queue, &src, w, h, &field, kernel, &op, "pc_line_field");
                    field
                } else {
                    let field = photocraft_compose::adjust::line_art_field(&buf, thickness);
                    let bytes: Vec<u8> = field.max_diff.iter().flat_map(|v| v.to_le_bytes()).collect();
                    let tex = Tex::new(
                        device,
                        "pc_line_field",
                        w,
                        h,
                        wgpu::TextureFormat::R32Float,
                        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    );
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo { texture: &tex.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                        &bytes,
                        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
                        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    );
                    tex
                };
                (tex, !gpu)
            }
            FieldKind::Details => {
                let mut below = doc.clone();
                below.layers.truncate(spec.layer_index);
                if gpu {
                    // Render the backdrop on the GPU through a sibling compositor into a reused
                    // source texture: no CPU composite, no 96 MB RGBA32F upload per edit.
                    let need_w = field_capacity(w);
                    let need_h = field_capacity(h);
                    let mut src = match self.field_source.take() {
                        Some(t) if t.texture.width() >= need_w && t.texture.height() >= need_h => t,
                        _ => Tex::new(
                            device,
                            "pc_field_src",
                            need_w,
                            need_h,
                            self.acc_format,
                            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
                        ),
                    };
                    let mut helper = match self.field_renderer.take() {
                        Some(h) => h,
                        None => Box::new(self.sibling()),
                    };
                    let region = spec.rect;
                    let below_for_sink = &mut src;
                    let rendered = helper.render(device, queue, &below, region, |enc, out| {
                        if out.write.is_empty() {
                            return;
                        }
                        let w = out.write;
                        let dx = (w.x0 - region.x0) as u32;
                        let dy = (w.y0 - region.y0) as u32;
                        enc.copy_texture_to_texture(
                            wgpu::TexelCopyTextureInfo {
                                texture: &out.texture,
                                mip_level: 0,
                                origin: wgpu::Origin3d { x: (w.x0 - out.rect.x0) as u32, y: (w.y0 - out.rect.y0) as u32, z: 0 },
                                aspect: wgpu::TextureAspect::All,
                            },
                            wgpu::TexelCopyTextureInfo {
                                texture: &below_for_sink.texture,
                                mip_level: 0,
                                origin: wgpu::Origin3d { x: dx, y: dy, z: 0 },
                                aspect: wgpu::TextureAspect::All,
                            },
                            wgpu::Extent3d { width: w.width(), height: w.height(), depth_or_array_layers: 1 },
                        );
                    });
                    if rendered.is_ok() {
                        t_cpu = t_all.elapsed().as_secs_f64() * 1000.0;
                        let field = match recycle {
                            Some(t) if t.texture.width() >= need_w && t.texture.height() >= need_h => t,
                            _ => Tex::new(
                                device,
                                "pc_details_field",
                                need_w,
                                need_h,
                                self.acc_format,
                                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
                            ),
                        };
                        let op = details_field_op(canvas, spec.rect);
                        self.render_field_on(device, queue, &src, w, h, &field, Kernel::DetailsField, &op, "pc_details_field");
                        self.field_source = Some(src);
                        self.field_renderer = Some(helper);
                        (field, false)
                    } else {
                        // The sibling could not render the backdrop (e.g. an unsupported layer):
                        // fall back to the CPU field exactly like an adapter without the pass.
                        self.field_source = Some(src);
                        self.field_renderer = Some(helper);
                        let buf = photocraft_compose::render(&below, spec.rect);
                        t_cpu = t_all.elapsed().as_secs_f64() * 1000.0;
                        let tex = upload_details_field(device, queue, recycle, w, h, &photocraft_compose::adjust::details_blur_texels(&buf));
                        (tex, true)
                    }
                } else {
                    let buf = photocraft_compose::render(&below, spec.rect);
                    t_cpu = t_all.elapsed().as_secs_f64() * 1000.0;
                    let tex = upload_details_field(device, queue, recycle, w, h, &photocraft_compose::adjust::details_blur_texels(&buf));
                    (tex, true)
                }
            }
        };
        let texel = if self.acc_format == wgpu::TextureFormat::Rgba16Float { 8 } else { 16 };
        let cpu_texel = match spec.kind {
            FieldKind::LineArt { .. } => 4,
            FieldKind::Details => 16,
        };
        let bytes = u64::from(tex.texture.width()) * u64::from(tex.texture.height()) * if gpu { texel } else { cpu_texel };
        if log {
            eprintln!(
                "[field] {}x{} (tex {}x{}) layers {} gpu {gpu}: cpu backdrop {t_cpu:.1} ms, total {:.1} ms",
                w,
                h,
                tex.texture.width(),
                tex.texture.height(),
                spec.layer_index,
                t_all.elapsed().as_secs_f64() * 1000.0
            );
        }
        (CachedField { layer_index: spec.layer_index, kind: spec.kind, rect: spec.rect, texture: tex, bytes }, cpu)
    }

    /// Draw a field kernel over `field`: `src` holds the region's composited artwork. Run `kernel`
    /// with the `Op` record `op`. The pass is scissored to `w×h`, so a recycled field texture may
    /// be larger than the field rect.
    #[allow(clippy::too_many_arguments)]
    fn render_field_on(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        src: &Tex,
        w: u32,
        h: u32,
        field: &Tex,
        kernel: Kernel,
        op: &[u8],
        label: &str,
    ) {
        let mut data = vec![0u8; 2 * STRIDE as usize];
        let chunk = words(&[I(0), I(0), I(w as i32), I(h as i32)]);
        data[..chunk.len()].copy_from_slice(&chunk);
        data[STRIDE as usize..][..op.len()].copy_from_slice(op);
        let ubuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pc_field_uniforms"),
            size: data.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&ubuf, 0, &data);
        let bg0 = uniform_group(device, &self.kit.bgl0, &ubuf);
        let mut views: Vec<&wgpu::TextureView> = (0..9).map(|_| &self.kit.dummy).collect();
        views[0] = &src.view;
        let bg1 = texture_group(device, &self.kit.bgl1, &views);
        let Some(pipeline) = self.kit.pipelines.get(&(kernel, self.acc_format)) else { return };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &field.view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bg0, &[0, STRIDE as u32]);
            pass.set_bind_group(1, &bg1, &[]);
            pass.set_scissor_rect(0, 0, w, h);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
    }
}

/// 细节's field textures are allocated in 256-pixel multiples so small changes to the drawn
/// region can reuse the previous texture instead of reallocating a 96 MB texture every frame.
fn field_capacity(side: u32) -> u32 {
    let side = side.max(1);
    side.div_ceil(256) * 256
}

fn field_recyclable(old: &CachedField, spec: &FieldSpec) -> bool {
    matches!(spec.kind, FieldKind::Details)
        && old.kind == spec.kind
        && old.texture.texture.width() >= field_capacity(spec.rect.width())
        && old.texture.texture.height() >= field_capacity(spec.rect.height())
}

fn upload_rgba(device: &wgpu::Device, queue: &wgpu::Queue, label: &str, px: &[[f32; 4]], w: u32, h: u32) -> Tex {
    let src = Tex::new(
        device,
        label,
        w,
        h,
        wgpu::TextureFormat::Rgba32Float,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    // Rgba32Float texels are exactly `[f32; 4]` little-endian, so the upload borrows the
    // composite instead of converting it byte by byte.
    let src_bytes: &[u8] = bytemuck::cast_slice(px);
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &src.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        src_bytes,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 16), rows_per_image: Some(h) },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    src
}

fn upload_details_field(device: &wgpu::Device, queue: &wgpu::Queue, _recycle: Option<Tex>, w: u32, h: u32, texels: &[[f32; 4]]) -> Tex {
    // CPU fallback (no float render target): allocate the exact field size like the original
    // path so `write_texture`'s row layout matches the texture width.
    let tex = Tex::new(
        device,
        "pc_details_field",
        w,
        h,
        wgpu::TextureFormat::Rgba32Float,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
    );
    let bytes: Vec<u8> = texels.iter().flat_map(|px| px.iter().flat_map(|v| v.to_le_bytes())).collect();
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &tex.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        &bytes,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 16), rows_per_image: Some(h) },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    tex
}

/// The `Op` record of the `fs_line_field` pass: `p0.z` is the thickness, `p0.w` the ring's
/// weight sum (see `ring_weight_sum`). Every other field is zero — the pass reads `tex_a` and
/// nothing else.
pub(crate) fn field_op(thickness: f32) -> Vec<u8> {
    let mut v: Vec<W> = vec![I(0), I(0), U(0), U(0), F(1.0), F(0.0), F(1.0), F(1.0)];
    v.extend((0..8).map(|_| I(0)));
    v.extend((0..4).map(|_| F(0.0)));
    v.extend([F(0.0), F(0.0), F(thickness), F(photocraft_compose::adjust::line_art_ring_weight_sum(thickness))]);
    v.extend((0..12).map(|_| F(0.0)));
    v.extend((0..4).map(|_| I(0)));
    v.extend((0..24).map(|_| F(0.0)));
    words(&v)
}

/// The `Op` record of the `fs_details_field` pass: the pass computes parameter-independent luma
/// blurs `(micro, clarity, structure)`, so it only needs `p1.yz` = canvas width, canvas height.
/// `p2` = canvas x0, canvas y0, field x0, field y0; `p3` = field width, field height (the field's
/// logical size, independent of the texture capacity).
pub(crate) fn details_field_op(canvas: Rect, rect: Rect) -> Vec<u8> {
    let mut v: Vec<W> = vec![I(0), I(0), U(0), U(0), F(1.0), F(0.0), F(1.0), F(1.0)];
    v.extend((0..8).map(|_| I(0)));
    v.extend((0..4).map(|_| F(0.0)));
    v.extend([F(0.0), F(0.0), F(0.0), F(0.0)]);
    v.extend([F(0.0), F(canvas.width() as f32), F(canvas.height() as f32), F(0.0)]);
    v.extend([F(canvas.x0 as f32), F(canvas.y0 as f32), F(rect.x0 as f32), F(rect.y0 as f32)]);
    v.extend([F(rect.width() as f32), F(rect.height() as f32), F(0.0), F(0.0)]);
    v.extend((0..4).map(|_| I(0)));
    v.extend((0..24).map(|_| F(0.0)));
    words(&v)
}

/// Whether a drawn region is small enough to build one field texture for.
pub(crate) fn field_fits(rect: Rect) -> bool {
    !rect.is_empty() && u64::from(rect.width()) * u64::from(rect.height()) <= MAX_FIELD_PIXELS
}

/// 细节's field is small and reused across slider drags; allow larger regions (up to 16M pixels)
/// so 4K documents take the cached field path instead of falling back to per-pixel inline taps.
pub(crate) fn details_field_fits(rect: Rect) -> bool {
    !rect.is_empty() && u64::from(rect.width()) * u64::from(rect.height()) <= (16 << 20)
}