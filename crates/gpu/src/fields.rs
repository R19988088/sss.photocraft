//! Neighbour-reading adjustments' cached fields: line art's `maxDiff` (`C2AdjustmentGPU.ensureLineArtField`)
//! and 细节's parameter-independent luma-blur field.
//!
//! Both adjustments need neighbour work once per ROI into a texture that every appearance slider
//! then reads pointwise. Two things follow, and both matter for the chunked compositor:
//!
//! - no chunk boundary can cut a pixel's neighbours, because the read never leaves the pixel;
//! - dragging the sliders costs one `textureLoad`, not a ring of taps per pixel each frame.
//!
//! The field only covers the drawn region (C3 does the same for its ROI fields), so a render of
//! one screen never pays for the whole canvas. A document too large for one field texture falls
//! back to the per-chunk pass (`fs_adjust_near`).
//!
//! 细节's field is built from the layers below rendered on the GPU through a sibling compositor
//! (sharing the pipelines) into a reused backdrop texture, then one GPU field pass produces the
//! luma blurs. This avoids compositing the backdrop on the CPU and uploading the whole RGBA32F
//! region on every backdrop edit (the previous path took ~100 ms on a 3000×2000 canvas).
//!
//! 细节's field is also *persistent and incremental*: its texture grows to cover every region
//! drawn so far and remembers which sub-rects are stale. A refresh after an edit only rebuilds
//! the field pixels within the edit's damage (grown by the blur margin), so lifting a brush over
//! a 细节 layer no longer rebuilds the field for the whole stroke or canvas — the live dabs
//! already updated it. Slider changes never touch the field.

use photocraft_doc::Document;
use photocraft_geom::Rect;

use crate::consts::STRIDE;
use crate::convert::{W, words};
use crate::kit::{texture_group, uniform_group};
use crate::plan::{FieldKind, FieldSpec};
use crate::textures::{CachedField, Tex};
use crate::{F, I, Kernel, Plan, U};

/// Most pixels one line-art field texture may hold (4 MiB of R32F); a bigger drawn region keeps
/// the per-chunk ring pass instead of paging the field.
pub(crate) const MAX_FIELD_PIXELS: u64 = 4 << 20;

/// Most pixels one details field texture may hold (the same cap the planner uses to decide
/// whether a pass reads the field at all).
pub(crate) const MAX_DETAILS_FIELD_PIXELS: u64 = 16 << 20;

impl super::Compositor {
    /// Uploads the fields `plan` asks for, reusing the cached ones whose backdrop still holds.
    /// `changed` is the lowest root layer this render changed: a field describes the layers
    /// *below* its adjustment layer, so a change at the adjustment layer's own index (its
    /// sliders, its mask) or above it leaves the field valid. `damage` is the document region this
    /// refresh is known to repaint (`None` = the whole region), used to update 细节's persistent
    /// field incrementally. Returns how many fields were built, how many of those the CPU had to
    /// compute because no field pipeline exists, and the pixels they cover (rebuilt for 细节).
    pub(crate) fn sync_fields(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        doc: &Document,
        plan: &mut Plan<'_>,
        changed: Option<usize>,
        damage: Option<Rect>,
    ) -> (usize, usize, u64) {
        self.field_views.clear();
        self.field_views.resize(plan.fields.len(), None);
        if plan.fields.is_empty() {
            self.line_fields.clear();
            return (0, 0, 0);
        }
        let specs: Vec<FieldSpec> = plan.fields.clone();
        let mut cached: Vec<Option<CachedField>> = std::mem::take(&mut self.line_fields).into_iter().map(Some).collect();
        let mut out = Vec::new();
        let (mut built, mut on_cpu, mut px) = (0, 0, 0);
        for (slot, spec) in specs.iter().enumerate() {
            match spec.kind {
                FieldKind::Details => {
                    let at = cached
                        .iter()
                        .position(|f| matches!(f, Some(f) if f.layer_index == spec.layer_index && f.kind == spec.kind && f.doc == Some(doc.id)))
                        .and_then(|at| cached[at].take());
                    let below_changed = changed.is_some_and(|ch| ch < spec.layer_index);
                    let (field, b, cpu, pixels) = self.update_details_field(device, queue, doc, spec, at, changed, below_changed, damage);
                    built += usize::from(b);
                    on_cpu += usize::from(cpu);
                    px += pixels;
                    // The persistent field's logical rect can be larger than the planned one:
                    // point every pass that reads this field at the cached field's rect.
                    for pass in &mut plan.passes {
                        if pass.field == Some(slot) && pass.adjust_kind == 32 {
                            pass.params[3] = [field.rect.x0 as f32, field.rect.y0 as f32, field.rect.width() as f32, field.rect.height() as f32];
                        }
                    }
                    self.field_views[slot] = Some(field.texture.view.clone());
                    out.push(field);
                }
                FieldKind::LineArt { .. } => {
                    // `changed >= spec.layer_index`: the edit is at or above this layer, so
                    // everything the field was computed from is untouched. (`changed < layer_index`
                    // was the old test, and it rebuilt the field on every appearance-slider tick.)
                    let reusable = if changed.is_none_or(|ch| ch >= spec.layer_index) {
                        cached.iter().position(|f| matches!(f, Some(f) if f.layer_index == spec.layer_index && f.kind == spec.kind && f.rect == spec.rect))
                    } else {
                        None
                    };
                    let fresh = if let Some(f) = reusable.and_then(|at| cached[at].take()) {
                        f
                    } else {
                        built += 1;
                        px += u64::from(spec.rect.width()) * u64::from(spec.rect.height());
                        self.build_line_field(device, queue, doc, spec)
                    };
                    self.field_views[slot] = Some(fresh.texture.view.clone());
                    out.push(fresh);
                }
            }
        }
        self.line_fields = out;
        (built, on_cpu, px)
    }

    /// The line-art field for `spec` (computed whole for its rect).
    fn build_line_field(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, doc: &Document, spec: &FieldSpec) -> CachedField {
        let log = std::env::var_os("PHOTOCRAFT_STAGE_LOG").is_some();
        let t_all = std::time::Instant::now();
        let (w, h) = (spec.rect.width(), spec.rect.height());
        let FieldKind::LineArt { thickness } = spec.kind else {
            let tex = details_tex(device, spec.rect, self.acc_format);
            return CachedField { layer_index: spec.layer_index, kind: spec.kind, rect: spec.rect, texture: tex, dirty: vec![spec.rect], doc: Some(doc.id), bytes: 0 };
        };
        let kernel = Kernel::LineField;
        let gpu = self.kit.pipelines.contains_key(&(kernel, self.acc_format));
        let mut below = doc.clone();
        below.layers.truncate(spec.layer_index);
        let buf = photocraft_compose::render(&below, spec.rect);
        let t_cpu = t_all.elapsed().as_secs_f64() * 1000.0;
        let tex = if gpu {
            let field = Tex::new(device, "pc_line_field", w, h, self.acc_format, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT);
            let src = upload_rgba(device, queue, "pc_field_src", &buf.px, w, h);
            let op = field_op(thickness);
            self.render_field_on(device, queue, &src, &field, kernel, &op, "pc_line_field", Rect::new(0, 0, w as i32, h as i32), (w, h), true);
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
        let texel = if self.acc_format == wgpu::TextureFormat::Rgba16Float { 8 } else { 16 };
        let bytes = u64::from(tex.texture.width()) * u64::from(tex.texture.height()) * if gpu { texel } else { 4 };
        if log {
            eprintln!(
                "[field] line {}x{} (tex {}x{}) layers {} gpu {gpu}: cpu backdrop {t_cpu:.1} ms, total {:.1} ms",
                w,
                h,
                tex.texture.width(),
                tex.texture.height(),
                spec.layer_index,
                t_all.elapsed().as_secs_f64() * 1000.0
            );
        }
        CachedField { layer_index: spec.layer_index, kind: spec.kind, rect: spec.rect, texture: tex, dirty: Vec::new(), doc: None, bytes }
    }

    /// Create or update the persistent 细节 field for `spec`: covers `spec.rect`, marks the
    /// blur-neighbourhood of the changed backdrop stale and rebuilds only the stale part this
    /// render needs. Returns the field, whether anything was built, whether the CPU built it and
    /// how many field pixels were (re)computed.
    #[allow(clippy::too_many_arguments)]
    fn update_details_field(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        doc: &Document,
        spec: &FieldSpec,
        existing: Option<CachedField>,
        changed: Option<usize>,
        below_changed: bool,
        damage: Option<Rect>,
    ) -> (CachedField, bool, bool, u64) {
        let log = std::env::var_os("PHOTOCRAFT_STAGE_LOG").is_some();
        let t_all = std::time::Instant::now();
        let canvas = doc.bounds();
        let req = spec.rect.intersect(&canvas);
        let margin = photocraft_compose::adjust::details_field_margin(canvas);
        let gpu = self.kit.pipelines.contains_key(&(Kernel::DetailsField, self.acc_format));
        if gpu && !req.is_empty() {
            return self.update_details_field_gpu(device, queue, doc, spec, existing, below_changed, damage, log, t_all);
        }
        // CPU field (no float render target, or an empty rect): whole-field rebuild, reused while
        // the rect is unchanged and nothing below changed.
        let reusable = changed.is_none_or(|ch| ch >= spec.layer_index) && existing.as_ref().is_some_and(|f| f.rect == req);
        let existing = match existing {
            Some(f) if reusable => return (f, false, false, 0),
            other => other,
        };
        let mut field = match existing {
            Some(mut f) => {
                f.texture = details_tex(device, req, self.acc_format);
                f.dirty.clear();
                f
            }
            None => CachedField {
                layer_index: spec.layer_index,
                kind: spec.kind,
                rect: req,
                texture: details_tex(device, req, self.acc_format),
                dirty: Vec::new(),
                doc: Some(doc.id),
                bytes: 0,
            },
        };
        field.layer_index = spec.layer_index;
        field.kind = spec.kind;
        field.rect = req;
        field.doc = Some(doc.id);
        field.dirty.clear();
        let mut px = 0u64;
        if !req.is_empty() {
            let below = below_doc(doc, spec.layer_index);
            let source = req.inflate(margin).intersect(&canvas);
            let buf = photocraft_compose::render(&below, source);
            let built = photocraft_compose::adjust::details_build_field(&buf, req, canvas);
            let texels = built.texels();
            field.texture = upload_details_field(device, queue, req.width(), req.height(), &texels);
            px = u64::from(req.width()) * u64::from(req.height());
        }
        let texel = if self.acc_format == wgpu::TextureFormat::Rgba16Float { 8 } else { 16 };
        let gpu_bytes = u64::from(field.texture.texture.width()) * u64::from(field.texture.texture.height()) * texel;
        let cpu_bytes = u64::from(field.texture.texture.width()) * u64::from(field.texture.texture.height()) * 16;
        field.bytes = if px > 0 { cpu_bytes.max(gpu_bytes) } else { 0 };
        let built = px > 0;
        if log && built {
            eprintln!(
                "[field] details(cpu) {}x{} layers {}: total {:.1} ms",
                req.width(),
                req.height(),
                spec.layer_index,
                t_all.elapsed().as_secs_f64() * 1000.0
            );
        }
        (field, built, built, px)
    }

    #[allow(clippy::too_many_arguments)]
    fn update_details_field_gpu(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        doc: &Document,
        spec: &FieldSpec,
        existing: Option<CachedField>,
        below_changed: bool,
        damage: Option<Rect>,
        log: bool,
        t_all: std::time::Instant,
    ) -> (CachedField, bool, bool, u64) {
        let canvas = doc.bounds();
        let req = spec.rect.intersect(&canvas);
        let margin = photocraft_compose::adjust::details_field_margin(canvas);
        let max_dim = device.limits().max_texture_dimension_2d;
        let fits = |r: Rect| {
            !r.is_empty()
                && u64::from(r.width()) * u64::from(r.height()) <= MAX_DETAILS_FIELD_PIXELS
                && field_capacity(r.width()) <= max_dim
                && field_capacity(r.height()) <= max_dim
        };
        let mut field = match existing {
            Some(mut f) if !f.rect.is_empty() => {
                if below_changed {
                    match damage {
                        Some(d) => {
                            let g = d.intersect(&canvas).inflate(margin).intersect(&f.rect);
                            push_dirty(&mut f.dirty, g);
                        }
                        None => {
                            f.dirty.clear();
                            push_dirty(&mut f.dirty, f.rect);
                        }
                    }
                }
                if !f.rect.contains_rect(&req) {
                    let grown = f.rect.union(&req).intersect(&canvas);
                    let cap_ok = fits(grown)
                        && f.texture.texture.width() >= field_capacity(grown.width())
                        && f.texture.texture.height() >= field_capacity(grown.height());
                    if cap_ok {
                        for strip in rect_minus(grown, f.rect) {
                            push_dirty(&mut f.dirty, strip);
                        }
                        f.rect = grown;
                    } else {
                        f.texture = details_tex(device, req, self.acc_format);
                        f.rect = req;
                        f.dirty.clear();
                        push_dirty(&mut f.dirty, req);
                    }
                }
                f
            }
            _ => {
                let tex = details_tex(device, req, self.acc_format);
                let mut f = CachedField {
                    layer_index: spec.layer_index,
                    kind: spec.kind,
                    rect: req,
                    texture: tex,
                    dirty: Vec::new(),
                    doc: Some(doc.id),
                    bytes: 0,
                };
                push_dirty(&mut f.dirty, req);
                f
            }
        };
        field.layer_index = spec.layer_index;
        field.kind = spec.kind;
        field.doc = Some(doc.id);

        let req_clip = req.intersect(&field.rect);
        let need: Vec<Rect> = if req_clip.is_empty() {
            Vec::new()
        } else {
            field
                .dirty
                .iter()
                .filter_map(|d| {
                    let r = d.intersect(&req_clip);
                    (!r.is_empty()).then_some(r)
                })
                .collect()
        };
        let mut built = false;
        let mut on_cpu = false;
        let mut px = 0u64;
        if let Some(bbox) = bbox(&need) {
            let target = bbox.intersect(&field.rect).intersect(&canvas);
            if !target.is_empty() {
                let below = below_doc(doc, spec.layer_index);
                let source = target.inflate(margin).intersect(&canvas);
                let need_w = field_capacity(source.width());
                let need_h = field_capacity(source.height());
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
                let below_for_sink = &mut src;
                let rendered = helper.render_dirty(device, queue, &below, source, damage, |enc, out| {
                    if out.write.is_empty() {
                        return;
                    }
                    let w = out.write;
                    let dx = (w.x0 - source.x0) as u32;
                    let dy = (w.y0 - source.y0) as u32;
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
                self.field_renderer = Some(helper);
                if rendered.is_ok() {
                    let ox = (target.x0 - field.rect.x0) as u32;
                    let oy = (target.y0 - field.rect.y0) as u32;
                    let op = details_field_op(source, field.rect, canvas);
                    self.render_field_on(
                        device,
                        queue,
                        &src,
                        &field.texture,
                        Kernel::DetailsField,
                        &op,
                        "pc_details_field",
                        Rect::new(ox as i32, oy as i32, ox as i32 + target.width() as i32, oy as i32 + target.height() as i32),
                        (source.width(), source.height()),
                        false,
                    );
                    self.field_source = Some(src);
                    subtract_rect(&mut field.dirty, target);
                    built = true;
                    px = u64::from(target.width()) * u64::from(target.height());
                } else {
                    self.field_source = Some(src);
                    // The sibling could not render the backdrop: rebuild the whole field on the CPU.
                    let whole = field.rect;
                    let src_rect = whole.inflate(margin).intersect(&canvas);
                    let buf = photocraft_compose::render(&below, src_rect);
                    let built_field = photocraft_compose::adjust::details_build_field(&buf, whole, canvas);
                    let texels = built_field.texels();
                    field.texture = upload_details_field(device, queue, whole.width(), whole.height(), &texels);
                    field.dirty.clear();
                    built = true;
                    on_cpu = true;
                    px = u64::from(whole.width()) * u64::from(whole.height());
                }
            }
        }
        let texel = if self.acc_format == wgpu::TextureFormat::Rgba16Float { 8 } else { 16 };
        field.bytes = u64::from(field.texture.texture.width()) * u64::from(field.texture.texture.height()) * if on_cpu { 16 } else { texel };
        if log && built {
            eprintln!(
                "[field] details built {px} px of field {}x{} (tex {}x{}) layers {} gpu {}: total {:.1} ms",
                field.rect.width(),
                field.rect.height(),
                field.texture.texture.width(),
                field.texture.texture.height(),
                spec.layer_index,
                !on_cpu,
                t_all.elapsed().as_secs_f64() * 1000.0
            );
        }
        (field, built, on_cpu, px)
    }

    /// Draw a field kernel over `field` at sub-rect `dst` (in the field texture's texels): `src`
    /// holds the source region's composited artwork. Run `kernel` with the `Op` record `op`.
    /// `clear` wipes the whole attachment first (line fields); otherwise existing texels stay.
    #[allow(clippy::too_many_arguments)]
    fn render_field_on(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        src: &Tex,
        field: &Tex,
        kernel: Kernel,
        op: &[u8],
        label: &str,
        dst: Rect,
        chunk_size: (u32, u32),
        clear: bool,
    ) {
        if dst.is_empty() {
            return;
        }
        let ox = dst.x0.max(0) as u32;
        let oy = dst.y0.max(0) as u32;
        let w = dst.width().max(1);
        let h = dst.height().max(1);
        let mut data = vec![0u8; 2 * STRIDE as usize];
        let chunk = words(&[I(0), I(0), I(chunk_size.0 as i32), I(chunk_size.1 as i32)]);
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
            let load = if clear { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &field.view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bg0, &[0, STRIDE as u32]);
            pass.set_bind_group(1, &bg1, &[]);
            pass.set_viewport(ox as f32, oy as f32, w as f32, h as f32, 0.0, 1.0);
            pass.set_scissor_rect(ox, oy, w, h);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
    }
}

/// A fresh details field texture with `rect`'s capacity in 256-pixel multiples.
fn details_tex(device: &wgpu::Device, rect: Rect, format: wgpu::TextureFormat) -> Tex {
    Tex::new(
        device,
        "pc_details_field",
        field_capacity(rect.width()),
        field_capacity(rect.height()),
        format,
        wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
    )
}

/// The document up to (not including) `layer_index` — the backdrop a field describes.
fn below_doc(doc: &Document, layer_index: usize) -> Document {
    let mut below = doc.clone();
    below.layers.truncate(layer_index);
    below
}

/// Bounding box of non-empty rects.
fn bbox(rects: &[Rect]) -> Option<Rect> {
    let mut it = rects.iter().filter(|r| !r.is_empty());
    let first = *it.next()?;
    Some(it.fold(first, |a, b| a.union(b)))
}

/// `outer \ inner`, as up to four non-overlapping rects.
fn rect_minus(outer: Rect, inner: Rect) -> Vec<Rect> {
    let cut = outer.intersect(&inner);
    if cut.is_empty() {
        return vec![outer];
    }
    let mut out = Vec::new();
    if outer.y0 < cut.y0 {
        out.push(Rect::new(outer.x0, outer.y0, outer.x1, cut.y0));
    }
    if cut.y1 < outer.y1 {
        out.push(Rect::new(outer.x0, cut.y1, outer.x1, outer.y1));
    }
    if outer.x0 < cut.x0 {
        out.push(Rect::new(outer.x0, cut.y0, cut.x0, cut.y1));
    }
    if cut.x1 < outer.x1 {
        out.push(Rect::new(cut.x1, cut.y0, outer.x1, cut.y1));
    }
    out.into_iter().filter(|r| !r.is_empty()).collect()
}

const MAX_DIRTY_RECTS: usize = 16;

fn collapse_dirty(v: &mut Vec<Rect>) {
    if v.len() > MAX_DIRTY_RECTS {
        if let Some(b) = bbox(v) {
            v.clear();
            v.push(b);
        } else {
            v.clear();
        }
    }
}

fn push_dirty(v: &mut Vec<Rect>, r: Rect) {
    if r.is_empty() {
        return;
    }
    v.push(r);
    collapse_dirty(v);
}

fn subtract_rect(v: &mut Vec<Rect>, cut: Rect) {
    let mut out = Vec::new();
    for r in v.drain(..) {
        if r.intersect(&cut).is_empty() {
            out.push(r);
        } else {
            out.extend(rect_minus(r, cut));
        }
    }
    *v = out;
    collapse_dirty(v);
}

/// 细节's field textures are allocated in 256-pixel multiples so small changes to the drawn
/// region can reuse the previous texture instead of reallocating a 96 MB texture every frame.
fn field_capacity(side: u32) -> u32 {
    let side = side.max(1);
    side.div_ceil(256) * 256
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

fn upload_details_field(device: &wgpu::Device, queue: &wgpu::Queue, w: u32, h: u32, texels: &[[f32; 4]]) -> Tex {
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

/// The `Op` record of the `fs_details_field` pass: `p0` = source rect `[x0, y0, w, h]` in
/// document pixels, `p1` = field origin `[x0, y0]` + canvas `[w, h]`, `p3` = logical field
/// `[w, h]`. The pass computes parameter-independent luma blurs `(micro, clarity, structure)` in
/// `.xyz`; `.w` is unused (浮雕 lighting comes from micro's neighbours in the adjust pass).
pub(crate) fn details_field_op(source: Rect, field: Rect, canvas: Rect) -> Vec<u8> {
    let mut v: Vec<W> = vec![I(0), I(0), U(0), U(0), F(1.0), F(0.0), F(1.0), F(1.0)];
    v.extend((0..8).map(|_| I(0)));
    v.extend((0..4).map(|_| F(0.0)));
    v.extend([F(source.x0 as f32), F(source.y0 as f32), F(source.width() as f32), F(source.height() as f32)]);
    v.extend([F(field.x0 as f32), F(field.y0 as f32), F(canvas.width() as f32), F(canvas.height() as f32)]);
    v.extend([F(0.0), F(0.0), F(0.0), F(0.0)]);
    v.extend([F(field.width() as f32), F(field.height() as f32), F(0.0), F(0.0)]);
    v.extend((0..4).map(|_| I(0)));
    v.extend((0..24).map(|_| F(0.0)));
    words(&v)
}

/// Whether a drawn region is small enough to build one line-art field texture for.
pub(crate) fn field_fits(rect: Rect) -> bool {
    !rect.is_empty() && u64::from(rect.width()) * u64::from(rect.height()) <= MAX_FIELD_PIXELS
}

/// 细节's field is small and reused across slider drags; allow larger regions (up to 16M pixels)
/// so 4K documents take the cached field path instead of falling back to per-pixel inline taps.
pub(crate) fn details_field_fits(rect: Rect) -> bool {
    !rect.is_empty() && u64::from(rect.width()) * u64::from(rect.height()) <= MAX_DETAILS_FIELD_PIXELS
}
