use super::display::{canvas_display, display_image};
use super::drag::Drag;
use super::textures::{canvas_texture_options, shown_as_document};
use super::view_xform::ViewXform;
use super::{Color32, DRect, PhotocraftApp, Pos2, Stroke, Tool, json, pos2};

pub(crate) struct ClonePreviewCache {
    pub(super) key: String,
    /// The brush a clipped overlay took its coverage from: a hardness or tip change redraws it.
    pub(super) brush: Option<photocraft_paint::BrushSettings>,
    /// The document area the texture covers.
    pub(super) rect: DRect,
    pub(super) texture: egui::TextureHandle,
}

/// The most document pixels one dab's coverage is rendered over for the overlay: a 1000 px brush,
/// the largest the overlay draws, at hardness 0 reaches about 1.73 × its radius (`tip_reach`).
const CLONE_PREVIEW_MAX_PIXELS: u64 = 1800 * 1800;

/// The largest side `retouch_cmds::clone_preview_periodic` samples, for the overlay's area and for
/// the source area it reads (`Mapping::source_rect`: the overlay's, mapped, with a 2 px apron).
const CLONE_PREVIEW_MAX_SIDE: u32 = 1024;

/// The coverage of one dab of `brush` at `at`, as the brush engine paints it with opacity and flow
/// at full: its tip, angle, roundness and hardness (a soft tip reaches past its radius). The area
/// it covers and its `width × height` coverage values in 0..1. A very large soft tip, or a source
/// the Clone Source panel scales down (which reads a larger area than it covers), is cropped
/// around `at` to the sampling budget, keeping the middle of the dab.
fn clone_dab_coverage(
    brush: &photocraft_paint::BrushSettings,
    at: [f64; 2],
    map: &photocraft_engine::presets::clone_source::Mapping,
) -> Option<(DRect, Vec<f32>)> {
    let brush = photocraft_paint::BrushSettings { opacity: 1.0, flow: 1.0, erase: false, ..brush.clone() };
    let stroke = photocraft_paint::Stroke { brush, points: vec![photocraft_paint::StrokePoint::new(at[0], at[1], 1.0)] };
    let (rect, cov) = photocraft_paint::retouch::stroke_coverage_within(&stroke, CLONE_PREVIEW_MAX_PIXELS)?;
    let fits = |r: DRect| r.width() <= CLONE_PREVIEW_MAX_SIDE && r.height() <= CLONE_PREVIEW_MAX_SIDE;
    let (cx, cy) = (at[0].floor() as i32, at[1].floor() as i32);
    let around = |half: i32| rect.intersect(&DRect::new(cx.saturating_sub(half), cy.saturating_sub(half), cx.saturating_add(half), cy.saturating_add(half)));
    // The source area scales with the overlay's: shrink by what overflows, a few times for the
    // apron's rounding.
    let mut half = i32::try_from((CLONE_PREVIEW_MAX_SIDE - 4) / 2).unwrap_or(510);
    let mut window = around(half);
    for _ in 0..8 {
        let src = map.source_rect(window);
        if fits(window) && fits(src) {
            break;
        }
        let over = f64::from(src.width().max(src.height())) / f64::from(CLONE_PREVIEW_MAX_SIDE - 4);
        half = ((f64::from(half) / over.max(1.0)).floor() as i32).saturating_sub(2).max(1);
        window = around(half);
    }
    if window.is_empty() || !fits(window) || !fits(map.source_rect(window)) {
        return None;
    }
    if window == rect {
        return Some((rect, cov));
    }
    let stride = rect.width() as usize;
    let mut cropped = Vec::with_capacity(window.width() as usize * window.height() as usize);
    for y in window.y0..window.y1 {
        let row = (y - rect.y0) as usize * stride;
        let from = row + (window.x0 - rect.x0) as usize;
        cropped.extend_from_slice(cov.get(from..from + window.width() as usize)?);
    }
    Some((window, cropped))
}

/// A transient source image beneath the brush outline; never part of the document render. The
/// Clone Source panel drives the Clone Stamp and the Healing Brush alike, so both show it.
pub(super) fn draw_clone_preview(app: &mut PhotocraftApp, painter: &egui::Painter, xf: &ViewXform, at: [f64; 2], output: Option<u32>) {
    use photocraft_engine::presets::clone_source::{Mapping, overlay_blend, transform_matrix};
    let overlay = app.session.presets.clone.overlay.clone();
    let tool = app.ui.tool;
    if !matches!(tool, Tool::CloneStamp | Tool::Healing) || !overlay.show || (overlay.auto_hide && app.drag.is_some()) {
        return;
    }
    let slot = app.session.presets.clone.active().clone();
    let Some(source) = slot.source else { return };
    let radius = f64::from(app.session.tools.brush.size) / 2.0;
    if !radius.is_finite() || radius <= 0.0 || radius > 500.0 || !at.iter().all(|v| v.is_finite() && v.abs() < 1_000_000.0) {
        return;
    }
    // View › Pattern Preview repeats the source for the Clone Stamp only (`paint.cloneStamp`'s
    // `wrap`); the Healing Brush samples it as it is.
    let wrap = tool == Tool::CloneStamp && app.ui.view.pattern_preview;
    let stroke_start = app.drag.as_ref().map(|d| d.start);
    let anchor = if app.ui.tool_options.clone_aligned { slot.anchor.or(stroke_start) } else { stroke_start }.unwrap_or(at);
    let map =
        Mapping { source: (source[0], source[1]), anchor: (anchor[0], anchor[1]), m: transform_matrix(slot.scale, slot.rotation, slot.flip_h, slot.flip_v) };
    let Some(st) = app.session.active() else { return };
    let (display, display_key) = canvas_display(app, &st.doc, output);
    let key = format!(
        "{:?}:{}:{:?}:{:?}:{map:?}:{}:{}:{}:{}:{wrap}:{}:{}",
        st.doc.id,
        st.revision,
        st.active_layer,
        at.map(f64::to_bits),
        app.ui.tool_options.clone_sample,
        display_key,
        overlay.invert,
        overlay.blend,
        overlay.clipped,
        radius.to_bits()
    );
    let brush = overlay.clipped.then_some(&app.session.tools.brush);
    if app.clone_preview.as_ref().is_none_or(|c| c.key != key || c.brush.as_ref() != brush) {
        // Clipped (Photoshop's default): the dab the tool paints here, so a soft brush previews
        // soft and a shaped tip keeps its outline. Unclipped: the brush's whole square.
        let (rect, coverage) = match brush {
            Some(b) => {
                let Some((rect, coverage)) = clone_dab_coverage(b, at, &map) else { return };
                (rect, Some(coverage))
            }
            None => (
                DRect::new((at[0] - radius).floor() as i32, (at[1] - radius).floor() as i32, (at[0] + radius).ceil() as i32, (at[1] + radius).ceil() as i32),
                None,
            ),
        };
        let Ok(mut buf) = photocraft_engine::retouch_cmds::clone_preview_periodic(&app.session, rect, &map, &app.ui.tool_options.clone_sample, wrap) else {
            return;
        };
        if overlay.invert {
            for px in &mut buf.px {
                for c in px.iter_mut().take(3) {
                    *c = 1.0 - *c;
                }
            }
        }
        // Darken, Lighten and Difference mix the source with the image under the brush (the
        // composite, whatever Sample reads), so Difference turns black where they line up.
        if overlay.blend != "normal" {
            let here = Mapping { source: (0.0, 0.0), anchor: (0.0, 0.0), m: [1.0, 0.0, 0.0, 1.0] };
            let Ok(under) = photocraft_engine::retouch_cmds::clone_preview_periodic(&app.session, rect, &here, "all", wrap) else {
                return;
            };
            for (px, d) in buf.px.iter_mut().zip(&under.px) {
                *px = overlay_blend(&overlay.blend, *px, *d);
            }
        }
        if let Some(coverage) = &coverage {
            for (px, c) in buf.px.iter_mut().zip(coverage) {
                px[3] *= c.clamp(0.0, 1.0);
            }
        }
        let image = display_image(display.as_deref(), &buf);
        let brush = brush.cloned();
        match app.clone_preview.as_mut() {
            Some(cache) => {
                cache.texture.set(image, canvas_texture_options(1));
                cache.key = key;
                cache.brush = brush;
                cache.rect = rect;
            }
            None => {
                let texture = painter.ctx().load_texture("clone-preview", image, canvas_texture_options(1));
                app.clone_preview = Some(ClonePreviewCache { key, brush, rect, texture });
            }
        }
    }
    let Some(cache) = &app.clone_preview else { return };
    let rect = cache.rect;
    let tint = Color32::from_white_alpha((overlay.opacity.clamp(0.0, 100.0) * 2.55).round() as u8);
    // A textured quad over the covered area: its texels carry the clip, in mirrored and rotated
    // canvas views too.
    let mut mesh = egui::Mesh::with_texture(cache.texture.id());
    for (x, y, u, v) in [(rect.x0, rect.y0, 0.0, 0.0), (rect.x1, rect.y0, 1.0, 0.0), (rect.x1, rect.y1, 1.0, 1.0), (rect.x0, rect.y1, 0.0, 1.0)] {
        mesh.vertices.push(egui::epaint::Vertex { pos: xf.to_screen(x as f32, y as f32), uv: pos2(u, v), color: tint });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
}

/// The engine's live stroke of a tool: the Brush, Pencil and Eraser paint dabs; the Clone Stamp,
/// Healing Brush and History Brush composite their source.
pub(super) enum EngineStroke {
    Brush(Box<photocraft_engine::brush_cmds::LiveStroke>),
    Retouch(Box<photocraft_engine::retouch_cmds::LiveRetouch>),
    Dab(Box<photocraft_engine::retouch_cmds::LiveDab>),
    Mixer(Box<photocraft_engine::brush_cmds::mixer_live::LiveMixer>),
}

impl EngineStroke {
    /// The brush engine's strokes can change while the pointer is held still (see
    /// `LiveStroke::wants_time`); the retouch strokes don't.
    pub(super) fn wants_time(&self) -> bool {
        match self {
            EngineStroke::Brush(l) => l.wants_time(),
            EngineStroke::Mixer(l) => l.wants_time(),
            EngineStroke::Retouch(_) | EngineStroke::Dab(_) => false,
        }
    }

    pub(super) fn doc(&self) -> &std::sync::Arc<photocraft_doc::Document> {
        match self {
            Self::Brush(s) => &s.doc,
            Self::Retouch(s) => &s.doc,
            Self::Dab(s) => &s.doc,
            Self::Mixer(s) => &s.doc,
        }
    }
    fn bounds(&self) -> DRect {
        match self {
            Self::Brush(s) => s.bounds(),
            Self::Retouch(s) => s.bounds(),
            Self::Dab(s) => s.bounds(),
            Self::Mixer(s) => s.bounds(),
        }
    }
    fn push(&mut self, pts: &[photocraft_engine::paint::StrokePoint]) -> photocraft_engine::Result<DRect> {
        match self {
            Self::Brush(s) => s.push(pts),
            Self::Retouch(s) => s.push(pts),
            Self::Dab(s) => s.push(pts),
            Self::Mixer(s) => s.push(pts),
        }
    }
    /// The jitter seed the commit must reuse (the Clone Stamp's comes from the session brush).
    fn seed(&self) -> Option<u64> {
        match self {
            Self::Brush(s) => Some(s.seed),
            Self::Mixer(s) => Some(s.seed),
            Self::Retouch(_) => None,
            Self::Dab(_) => None,
        }
    }
}

/// A stroke shown while it is drawn: the engine renders the real result onto a copy of the
/// document, and the canvas redraws only what each step changed.
pub(crate) struct LiveStroke {
    pub(super) preview_failed: bool,
    pub(super) stroke: EngineStroke,
    pub(super) doc: photocraft_doc::DocId,
    revision: u64,
    /// Preview key of the stroke; step `n` displays as `key + n`.
    pub(super) key: u64,
    /// Damage of each step (step 0 = the document before the stroke).
    pub(super) damage: Vec<DRect>,
    /// Drag points rendered so far.
    fed: usize,
    /// A GPU page for the common topmost plain-layer case. `None` means the CPU preview is the
    /// only exact path (the brush uses pigment, mixing, patterns, or the layer is not a plain top).
    pub(super) gpu: Option<GpuPreview>,
    /// The page was refused after some preview-only dabs had been stamped; those dabs must be
    /// rendered on the CPU once and the stroke must not try a fresh page again.
    pub(super) gpu_failed: bool,
}

/// A live stroke's GPU page: it holds the same dabs the engine is rasterising, so the canvas can
/// show them without waiting for the CPU coverage/composite.
pub(super) struct GpuPreview {
    page: photocraft_gpu::PaintTiles,
    opacity: f32,
    color_alpha: f32,
    /// The brush colour: with no pattern, every dab carries it, so the page needn't keep a paint
    /// lane and the pen-up readback is coverage alone.
    color: [f32; 3],
    pattern: Option<photocraft_paint::ColorPattern>,
}

impl LiveStroke {
    pub(super) fn display_key(&self) -> u64 {
        self.key + self.damage.len() as u64
    }

    /// What changed since the canvas showed preview `key` (0 = the document before the stroke).
    pub(super) fn since(&self, key: u64) -> Option<DRect> {
        let seen = if key == 0 { 0 } else { usize::try_from(key.checked_sub(self.key)?).ok()? };
        Some(self.damage.get(seen..)?.iter().fold(DRect::EMPTY, |a, r| a.union(r)))
    }
}

/// A live stroke whose pixels its commit took over (`"fromLive"`): document `doc` at `revision`
/// holds exactly the live stroke's last step, so a cache that showed step `n` of it only misses
/// the steps after `n` (step 0 = the document before the stroke: everything).
pub(crate) struct CommittedStroke {
    pub(crate) doc: photocraft_doc::DocId,
    pub(crate) revision: u64,
    key: u64,
    damage: Vec<DRect>,
    /// What the commit repaints beyond the stroke whatever a cache showed: the layer's whole
    /// composite when effects laid out over its frame moved with it (a Gradient Overlay spans the
    /// grown layer, #4053; `photocraft_compose::relayout_damage`).
    pub(super) relayout: DRect,
}

impl CommittedStroke {
    #[cfg(test)]
    pub(crate) fn for_test(key: u64, damage: Vec<DRect>) -> Self {
        Self { doc: photocraft_doc::DocId(0), revision: 0, key, damage, relayout: DRect::EMPTY }
    }

    /// The raw preview key of the live stroke's last step: what a cache showed at release.
    #[cfg(test)]
    pub(crate) fn last_key(&self) -> u64 {
        self.key + self.damage.len() as u64
    }

    /// What a cache that showed raw preview `key` of this stroke at the revision before misses.
    pub(crate) fn since(&self, key: u64) -> Option<DRect> {
        let seen = if key == 0 { 0 } else { usize::try_from(key.checked_sub(self.key)?).ok()? };
        Some(self.damage.get(seen..)?.iter().fold(DRect::EMPTY, |a, r| a.union(r)))
    }
}

/// The live stroke on document `idx`, while it is current.
pub(super) fn live_stroke(app: &PhotocraftApp, idx: usize) -> Option<&LiveStroke> {
    let st = app.session.documents().get(idx)?;
    app.live_stroke.as_ref().filter(|l| app.drag.is_some() && l.doc == st.doc.id && l.revision == st.revision)
}

/// The live stroke on document `idx`, mutable, while it is current.
pub(super) fn live_stroke_mut(app: &mut PhotocraftApp, idx: usize) -> Option<&mut LiveStroke> {
    let st = app.session.documents().get(idx)?;
    let id = st.doc.id;
    let revision = st.revision;
    app.live_stroke.as_mut().filter(|l| app.drag.is_some() && l.doc == id && l.revision == revision)
}

/// The GPU page to draw over `doc` for this stroke, if the stroke and its layer are the case the
/// overlay pass is exact for: a plain or sampled-pattern stroke on the topmost visible layer,
/// Normal, opacity 1, fill 1, unmasked, unclipped and effect-free, without features the page
/// shader does not reproduce (pigment, mixer transport, wet edges, dual brush, colour attributes,
/// symmetry or selections). Locked transparency is allowed: `update_gpu_preview` then checks the
/// pixels the stroke grows over are opaque, where a locked composite lands the same pixels.
fn gpu_preview_for(l: &LiveStroke) -> Option<GpuPreview> {
    macro_rules! refuse {
        ($why:expr) => {{
            log::info!("gpu preview: not for this stroke: {}", $why);
            return None;
        }};
    }
    let EngineStroke::Brush(s) = &l.stroke else { return None };
    if s.has_symmetry() {
        refuse!("symmetry");
    }
    if s.has_union() {
        refuse!("a union");
    }
    if s.has_selection() {
        refuse!("a selection");
    }
    let doc = s.doc.as_ref();
    let layer_id = s.target_layer()?;
    let index = doc.layers.iter().position(|layer| layer.id == layer_id)?;
    if doc.layers.iter().rposition(|layer| layer.visible) != Some(index) {
        refuse!("the target is not the topmost visible layer");
    }
    let layer = doc.layers.get(index)?;
    if !layer.visible
        || layer.clipped
        || layer.mask.is_some()
        || layer.vector_mask.is_some()
        || layer.blend != photocraft_color::BlendMode::Normal
        || layer.opacity < 0.999_99
        || layer.fill_opacity < 0.999_99
        || layer.excluded_channels != 0
        || layer.blend_if != photocraft_doc::BlendIf::default()
        || layer.advanced != photocraft_doc::AdvancedBlending::default()
        || photocraft_compose::effects::has_effects(layer)
        || !matches!(layer.content, photocraft_doc::LayerContent::Raster(_))
    {
        let mut why: Vec<&str> = Vec::new();
        if !layer.visible { why.push("hidden"); }
        if layer.clipped { why.push("clipped"); }
        if layer.mask.is_some() { why.push("masked"); }
        if layer.vector_mask.is_some() { why.push("vector-masked"); }
        if layer.blend != photocraft_color::BlendMode::Normal { why.push("non-Normal blend"); }
        if layer.opacity < 0.999_99 { why.push("layer opacity"); }
        if layer.fill_opacity < 0.999_99 { why.push("fill opacity"); }
        if layer.excluded_channels != 0 { why.push("excluded channels"); }
        if layer.blend_if != photocraft_doc::BlendIf::default() { why.push("blend if"); }
        if layer.advanced != photocraft_doc::AdvancedBlending::default() { why.push("advanced blending"); }
        if photocraft_compose::effects::has_effects(layer) { why.push("layer effects"); }
        if !matches!(layer.content, photocraft_doc::LayerContent::Raster(_)) { why.push("not raster"); }
        refuse!(&format!("the layer is {}", why.join(", ")));
    }
    let brush = &s.brush_context().brush;
    {
        let mut why: Vec<&str> = Vec::new();
        if brush.erase { why.push("erase"); }
        if brush.behind { why.push("behind"); }
        if brush.mode != photocraft_color::BlendMode::Normal { why.push("mode"); }
        if brush.texture.enabled { why.push("texture"); }
        if brush.dual_brush.enabled { why.push("dual brush"); }
        if brush.wet_edges { why.push("wet edges"); }
        if brush.wet_edge.is_some() { why.push("wet edge"); }
        if brush.smoothing.enabled
            && (brush.smoothing.amount > 0.0 || brush.smoothing.pulled_string || brush.smoothing.realtime > 0.0)
        {
            why.push("smoothing");
        }
        if brush.pigment.is_some() { why.push("pigment"); }
        if brush.pigment_mix_strength > 0.0 { why.push("pigment mix"); }
        if brush.canvas_material.is_some() { why.push("canvas material"); }
        if brush.color_attributes.enabled { why.push("colour attributes"); }
        // The page's shader stamps plain dabs and carries no transport, so a mixing brush previewed
        // there would show paint without the mix, then jump to the mixed colour on pen-up. The
        // stroke itself still mixes on the GPU (`paint_transport.wgsl`); only this preview stays on
        // the CPU until the page learns the pickup.
        if brush.mix_settings.enabled { why.push("mixing"); }
        if brush.paints_in_place() { why.push("paints in place"); }
        if !why.is_empty() {
            refuse!(&format!("the brush {}", why.join(", ")));
        }
    }
    let pattern = brush.paints_pattern().then(|| brush.sampled_pattern.clone()).flatten();
    if pattern.as_ref().is_some_and(|p| !p.is_valid()) {
        refuse!("the sampled pattern is not valid");
    }
    // A document without an alpha channel composites a translucent colour at full strength on the
    // CPU (the layer has nowhere to put its alpha), while the page's shader applies it: keep such a
    // stroke on the CPU rather than preview one thing and commit another.
    if !doc.pixel_format().alpha && brush.color[3] < 0.999_99 {
        refuse!("the document has no alpha and the colour is translucent");
    }
    let (width, height) = (doc.size.width as i32, doc.size.height as i32);
    Some(GpuPreview {
        page: photocraft_gpu::PaintTiles::new(width, height),
        opacity: brush.opacity,
        color_alpha: brush.color[3],
        color: [brush.color[0], brush.color[1], brush.color[2]],
        pattern,
    })
}

/// Feed the dabs the engine just generated into the page. On any refusal, drop the page and leave
/// the next frame to the CPU preview (the document copy the engine already maintains is untouched).
fn update_gpu_preview(gpu: &crate::gpu_canvas::GpuCanvas, l: &mut LiveStroke) {
    if l.gpu_failed {
        if let EngineStroke::Brush(s) = &mut l.stroke {
            let _ = s.take_preview_dabs();
        }
        return;
    }
    let mut fresh = if l.gpu.is_none() { gpu_preview_for(l) } else { None };
    let mut page_reset = false;
    if let Some(preview) = fresh.as_mut() {
        let (w, h) = preview.page.size();
        if preview.page.tile_count() == 0 {
            if let Some(page) = gpu.take_live_page(w, h) {
                preview.page = page;
                page_reset = true;
            }
        }
    }
    let EngineStroke::Brush(s) = &mut l.stroke else { return };
    let (dabs, dual) = s.take_preview_dabs();
    if dabs.is_empty() && dual.is_empty() {
        return;
    }
    if dabs.is_empty() || !dual.is_empty() || (fresh.is_none() && l.gpu.is_none()) {
        l.gpu = None;
        l.gpu_failed = true;
        return;
    }
    if let Some(preview) = fresh {
        l.gpu = Some(preview);
    }
    let Some(preview) = &mut l.gpu else { return };
    let ctx = s.brush_context();
    let stamps: Vec<_> = dabs
        .iter()
        .filter_map(|d| {
            let job = ctx.stamp_job(d, true)?;
            let rect = ctx.dab_rect(d, false);
            // The dab's own `Transfer › Opacity` ceiling: pressure thins a dab by lowering it, and
            // the page's coverage has to stop there exactly as `CoverageMap` does, or a soft press
            // would build up to the stroke's opacity while it is drawn and then commit that.
            Some(photocraft_gpu::DabStamp::of(&job, rect).with_ceil(d.opacity))
        })
        .collect();
    if stamps.is_empty() {
        l.gpu = None;
        l.gpu_failed = true;
        return;
    }
    // Locked transparency keeps the alpha under the stroke, while the page composites over it:
    // only the pixels that are already opaque take the same result either way. The band this frame
    // stamps is where the stroke grows, so checking it now covers every pixel the page paints.
    if s.has_lock() {
        let band = stamps.iter().fold(photocraft_geom::Rect::EMPTY, |acc, st| {
            let [x0, y0, x1, y1] = st.rect;
            let r = photocraft_geom::Rect::new(x0.floor() as i32, y0.floor() as i32, x1.ceil() as i32, y1.ceil() as i32);
            acc.union(&r)
        });
        let doc_size = s.document_size();
        if !s.paints_on_opaque_in(band) {
            log::info!(
                "gpu preview: the layer is transparent under the stroke (locked alpha) at {:?}, band {:?}, page {:?}, format {:?}, falling back to the CPU",
                s.first_transparent_in(band),
                band,
                doc_size,
                s.target_format()
            );
            l.gpu = None;
            l.gpu_failed = true;
            return;
        }
    }
    let opacity = preview.opacity;
    let pattern = preview.pattern.clone();
    let new_page = preview.page.tile_count() == 0;
    let stamped = gpu
        .with_gpu(|device, queue| {
            if page_reset {
                preview.page.clear(device, queue);
            }
            if new_page || page_reset {
                preview.page.set_pattern(device, queue, pattern.as_ref());
            }
            preview.page.set_ceiling(queue, opacity);
            preview.page.stamp(device, queue, &stamps)
        })
        .unwrap_or_else(|| Err(photocraft_gpu::Unsupported("no GPU canvas".into())));
    if stamped.is_err() {
        log::warn!("gpu preview: the page refused the stroke ({} dabs), falling back to the CPU", stamps.len());
        l.gpu = None;
        l.gpu_failed = true;
    } else if new_page || page_reset {
        log::info!(
            "gpu preview: live page {}x{} ({} px tiles), {} dabs this frame",
            preview.page.size().0,
            preview.page.size().1,
            preview.page.side(),
            stamps.len()
        );
    }
}

/// Hand the page's stroke pixels to the commit, once: the readback, the layer write and the damage
/// the canvas still has to refresh. False when there is no page or no usable readback, so the
/// caller runs the stroke command instead.
fn take_page_pixels(app: &PhotocraftApp, l: &mut LiveStroke) -> bool {
    let started = crate::gpu_canvas::now_ms();
    let (color_alpha, preview_opacity, uniform, tiles) = match (l.gpu.as_ref(), app.gpu.as_ref()) {
        (Some(p), Some(g)) => {
            let pattern = p.pattern.is_some();
            let uniform = (!pattern).then_some(p.color);
            (p.color_alpha, p.opacity, uniform, g.with_gpu(|device, queue| p.page.read_tiles(device, queue, pattern)))
        }
        _ => return false,
    };
    let Some(Ok(tiles)) = tiles else { return false };
    let count = tiles.len();
    let bytes: usize = tiles
        .iter()
        .map(|t| if t.packed.is_empty() { t.cov.len() * 4 + t.paint.len() * 4 } else { t.packed.len() })
        .sum();
    let lanes: Vec<_> = tiles
        .iter()
        .map(|t| {
            let packed = (!t.packed.is_empty()).then_some(photocraft_paint::PackedLanes { bytes: &t.packed, row: t.packed_row, paint: t.packed_paint });
            (t.rect, photocraft_paint::PageLanes { cov: &t.cov, paint: &t.paint, packed })
        })
        .collect();
    let EngineStroke::Brush(s) = &mut l.stroke else { return false };
    match s.take_page_pixels(&lanes, color_alpha, preview_opacity, uniform) {
        Ok(r) => {
            log::info!(
                "gpu preview: pen-up took {count} tiles ({:.1} MB, {} lanes) in {:.1} ms; nothing rendered again",
                bytes as f64 / (1024.0 * 1024.0),
                if uniform.is_some() { 1 } else { 2 },
                crate::gpu_canvas::now_ms() - started
            );
            l.damage.push(r);
            true
        }
        Err(_) => false,
    }
}

/// The live page a canvas refresh should draw, when the stroke's GPU preview is active.
pub(super) fn live_gpu_page(app: &PhotocraftApp, idx: usize) -> Option<(&photocraft_gpu::PaintTiles, f32, f32)> {
    let l = live_stroke(app, idx)?;
    let preview = l.gpu.as_ref()?;
    Some((&preview.page, preview.opacity, preview.color_alpha))
}

impl LiveStroke {
    /// Keep the page for the next stroke: clearing it costs less than allocating its tiles again.
    pub(super) fn park_gpu_page(&mut self, gpu: Option<&crate::gpu_canvas::GpuCanvas>) {
        if let Some(preview) = self.gpu.take()
            && let Some(gpu) = gpu
        {
            gpu.park_live_page(preview.page);
        }
    }
}

/// Drop the current live stroke, keeping its GPU page for the next one.
pub(super) fn discard_live_stroke(app: &mut PhotocraftApp) {
    if let Some(mut l) = app.live_stroke.take() {
        l.park_gpu_page(app.gpu.as_ref());
    }
}

/// `paint.stroke` params for a Brush/Eraser drag (shared by the live preview and the commit). The
/// stroke smoothing is the session brush's (the options bar's Smoothing %), except on a ⇧-click
/// line, which isn't smoothed (#11887).
pub(super) fn stroke_params(app: &PhotocraftApp, d: &Drag, points: &[Vec<f64>]) -> serde_json::Value {
    let tool = d.tool;
    let mut p = json!({ "points": points, "erase": d.erase, "zoom": app.point_zoom(), "target": paint_target(app) });
    unsmoothed_line(&mut p, d.line);
    if d.clear {
        p["mode"] = json!("clear");
    }
    if tool == Tool::Pencil {
        p["autoErase"] = json!(app.ui.tool_options.pencil_auto_erase);
    }
    // Block mode: the engine sizes the square from the stroke's zoom (16 / zoom px, #2770).
    if crate::eraser_ui::block_mode(app, tool) {
        p["block"] = json!(true);
    }
    p
}

/// A ⇧-click line isn't smoothed, so it ends at the click whatever Catch-up on Stroke End is set
/// to (#11887). Applied to the params of every painting tool's live preview and commit alike, so
/// a retouching stroke's commit still takes the pixels its preview drew.
pub(crate) fn unsmoothed_line(p: &mut serde_json::Value, line: bool) {
    if line && let Some(o) = p.as_object_mut() {
        o.insert("smoothing".into(), json!(0.0));
    }
}

/// Tools whose strokes the engine renders while they are drawn (`LiveStroke`).
pub(crate) fn strokes_live(tool: Tool) -> bool {
    matches!(
        tool,
        Tool::Brush
            | Tool::Pencil
            | Tool::MixerBrush
            | Tool::Eraser
            | Tool::ColorReplacement
            | Tool::Blur
            | Tool::Sharpen
            | Tool::Smudge
            | Tool::Dodge
            | Tool::Burn
            | Tool::Sponge
    ) || live_retouch_command(tool).is_some()
}

/// Tools a finger's touch must not paint with: every tool that lays a stroke down — the brush
/// family (Brush, Pencil, Mixer Brush, Color Replacement), the eraser family (Eraser, Background
/// Eraser), the smudge/blur family (Smudge, Blur, Sharpen, Dodge, Burn, Sponge) and the retouching
/// strokes (Clone Stamp, Healing, Spot Healing, History Brush, Pattern Stamp, Art History Brush).
/// A touch screen's finger is no pen, as in Photoshop: only a mouse or a pen strokes
/// (`Stylus::finger_paints`).
pub(crate) fn finger_paints(tool: Tool) -> bool {
    strokes_live(tool)
}

/// The Spot Healing Brush's stroke while dragging: Photoshop shows the area it will heal as a
/// semi-opaque dark overlay (an image overlay, the same in every UI theme) and heals on release.
pub(crate) const SPOT_HEALING_TRAIL: Color32 = Color32::from_black_alpha(128);

/// The retouching tools drawn live (`LiveRetouch`; the Background Eraser's and an Impressionist
/// Pattern Stamp's dabs are laid one by one, `LiveDab`), by the command their live stroke
/// previews. The Healing Brush shows its texture while drawing; the blend comes on release.
pub(super) fn live_retouch_command(tool: Tool) -> Option<&'static str> {
    match tool {
        Tool::CloneStamp => Some("paint.cloneStamp"),
        Tool::Healing => Some("paint.healingBrush"),
        Tool::HistoryBrush => Some("paint.historyBrush"),
        Tool::PatternStamp => Some("paint.patternStamp"),
        Tool::BackgroundEraser => Some("paint.backgroundEraser"),
        _ => None,
    }
}

/// The command a live-stroking tool commits: the Pencil's (and the Pencil- or Block-mode
/// Eraser's) `paint.pencil`, else `paint.stroke`.
pub(crate) fn stroke_command(app: &PhotocraftApp, tool: Tool) -> &'static str {
    if tool == Tool::Pencil || crate::eraser_ui::pencil_mode(app, tool) || crate::eraser_ui::block_mode(app, tool) { "paint.pencil" } else { "paint.stroke" }
}

pub(super) fn begin_live_stroke(app: &PhotocraftApp) -> Option<LiveStroke> {
    static STROKES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let st = app.session.active()?;
    let d = app.drag.as_ref()?;
    let stroke = if d.tool == Tool::MixerBrush {
        let points = app.stylus.stroke_points(&d.points);
        let p = stroke_params(app, d, points.get(..1)?);
        EngineStroke::Mixer(Box::new(photocraft_engine::brush_cmds::mixer_live::LiveMixer::begin(&app.session, &p).ok()?))
    } else if crate::retouch_ui::brush_mode(app, d.tool) == crate::retouch_ui::BrushMode::HistoryReplace {
        // The Brush with both switches: the params `retouch_ui::finish_stroke` commits.
        let mut p = crate::retouch_ui::history_replacement_params(app);
        p["points"] = json!(d.points);
        p["target"] = paint_target(app);
        unsmoothed_line(&mut p, d.line);
        EngineStroke::Dab(Box::new(photocraft_engine::brush_cmds::live_history_replacement(&app.session, &p).ok()?))
    } else if crate::retouch_ui::brush_mode(app, d.tool) == crate::retouch_ui::BrushMode::ColorReplace {
        // The params `retouch_ui::finish_stroke` commits.
        let mut p = crate::retouch_ui::color_replacement_params(app);
        p["points"] = json!(d.points);
        unsmoothed_line(&mut p, d.line);
        EngineStroke::Dab(Box::new(photocraft_engine::brush_cmds::live_color_replacement(&app.session, &p).ok()?))
    } else if crate::retouch_ui::brush_mode(app, d.tool) == crate::retouch_ui::BrushMode::History {
        // The Brush's History switch (or the History Brush tool): the params
        // `retouch_ui::finish_stroke` commits.
        let mut p = crate::retouch_ui::history_brush_params(app);
        p["points"] = json!(d.points);
        p["target"] = paint_target(app);
        unsmoothed_line(&mut p, d.line);
        EngineStroke::Retouch(Box::new(photocraft_engine::retouch_cmds::LiveRetouch::begin(&app.session, "paint.historyBrush", &p).ok()?))
    } else if let Some((cmd, mut p)) = crate::retouch_ui::dab_params(app, d.tool) {
        // The params `retouch_ui::finish_stroke` commits; Sample All Layers isn't previewed.
        p["points"] = json!(d.points);
        p["target"] = paint_target(app);
        unsmoothed_line(&mut p, d.line);
        EngineStroke::Dab(Box::new(photocraft_engine::retouch_cmds::LiveDab::begin(&app.session, cmd, &p).ok()?))
    } else if d.tool == Tool::PatternStamp {
        // The params `retouch_ui::finish_stroke` commits.
        let mut p = crate::retouch_ui::pattern_stamp_params(app, &d.points);
        p["points"] = json!(d.points);
        p["target"] = paint_target(app);
        unsmoothed_line(&mut p, d.line);
        if app.ui.tool_options.pattern_stamp_impressionist {
            EngineStroke::Dab(Box::new(photocraft_engine::retouch_cmds::live_pattern_impressionist(&app.session, &p).ok()?))
        } else {
            EngineStroke::Retouch(Box::new(photocraft_engine::retouch_cmds::LiveRetouch::begin(&app.session, "paint.patternStamp", &p).ok()?))
        }
    } else if d.tool == Tool::BackgroundEraser {
        // The params `eraser_ui::finish_stroke` commits (layer pixels only).
        let mut p = crate::eraser_ui::background_eraser_params(app, &d.points);
        unsmoothed_line(&mut p, d.line);
        EngineStroke::Dab(Box::new(photocraft_engine::eraser_cmds::live_background_eraser(&app.session, &p).ok()?))
    } else if let Some(cmd) = live_retouch_command(d.tool) {
        // The params `retouch_ui::finish_stroke` commits.
        let mut p = if d.tool == Tool::HistoryBrush { crate::retouch_ui::history_brush_params(app) } else { crate::retouch_ui::clone_params(app)? };
        p["points"] = json!(d.points);
        p["target"] = paint_target(app);
        unsmoothed_line(&mut p, d.line);
        EngineStroke::Retouch(Box::new(photocraft_engine::retouch_cmds::LiveRetouch::begin(&app.session, cmd, &p).ok()?))
    } else {
        let p = stroke_params(app, d, &app.stylus.stroke_points(&d.points));
        EngineStroke::Brush(Box::new(photocraft_engine::brush_cmds::LiveStroke::begin_with(&app.session, stroke_command(app, d.tool), &p).ok()?))
    };
    let n = STROKES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) & 0xff_ffff;
    let damage = vec![stroke.bounds()];
    let mut live = LiveStroke {
        stroke,
        doc: st.doc.id,
        revision: st.revision,
        key: (1 << 44) | (n << 20),
        damage,
        fed: if d.tool == Tool::MixerBrush { 1 } else { d.points.len() },
        preview_failed: false,
        gpu: None,
        gpu_failed: false,
    };
    if let Some(gpu) = app.gpu.as_ref() {
        update_gpu_preview(gpu, &mut live);
    }
    Some(live)
}

/// Cancel uncommitted mixer paint when its document, tool or input context goes away.
pub(crate) fn cancel_mixer_on_context_change(app: &mut PhotocraftApp, ctx: &egui::Context) -> bool {
    if !app.drag.as_ref().is_some_and(|drag| drag.tool == Tool::MixerBrush) {
        return false;
    }
    let changed = app.ui.tool != Tool::MixerBrush
        || app.live_stroke.as_ref().is_some_and(|live| !app.session.active().is_some_and(|st| st.doc.id == live.doc && st.revision == live.revision));
    if changed || ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        app.drag = None;
        if let Some(mut l) = app.live_stroke.take() {
            l.park_gpu_page(app.gpu.as_ref());
        }
        return true;
    }
    false
}

/// Render the drag points the live stroke hasn't seen yet, with the pen pressure, tilt and
/// rotation the commit's `paint.stroke` gets for them.
pub(super) fn feed_live_stroke(app: &mut PhotocraftApp) {
    // A batched move replays several samples in one frame and calls this once at the end, so the
    // per-sample calls from `tool_event` are skipped (see `canvas_view`).
    if app.defer_live_stroke {
        return;
    }
    let (Some(l), Some(d)) = (app.live_stroke.as_mut(), app.drag.as_ref()) else { return };
    if l.preview_failed {
        return;
    }
    let pose = &app.stylus.stroke;
    // The same times `stroke_points` gives the commit (from the drag's first point).
    let t0 = app.stylus.point_ms(0);
    let pts: Vec<_> = (l.fed..d.points.len())
        .filter_map(|i| {
            let p = d.points.get(i)?;
            let t = pose.get(i).or(pose.last()).copied().unwrap_or_default();
            let mut sp = photocraft_engine::paint::StrokePoint::new(p[0], p[1], p[2] as f32);
            (sp.tilt_x, sp.tilt_y, sp.rotation) = (t[0], t[1], t[2]);
            sp.time = app.stylus.point_ms(i) - t0;
            Some(sp)
        })
        .collect();
    if pts.is_empty() {
        return;
    }
    l.fed = d.points.len();
    let started = crate::gpu_canvas::now_ms();
    let mut drop_live = false;
    let gpu_active = l.gpu.is_some();
    if !gpu_active {
        // The page was dropped between frames (a layer change, a lost device): the dabs it had
        // stamped are still only in `points`, so lay them on the CPU before feeding this frame.
        if let EngineStroke::Brush(s) = &mut l.stroke
            && s.is_preview_only()
            && let Ok(r) = s.render_cpu_all()
        {
            l.damage.push(r);
        }
    }
    let pushed = if gpu_active {
        match &mut l.stroke {
            EngineStroke::Brush(s) => s.push_preview_only(&pts),
            _ => l.stroke.push(&pts),
        }
    } else {
        l.stroke.push(&pts)
    };
    match pushed {
        Ok(r) => l.damage.push(r),
        Err(e) => {
            if gpu_active {
                // A preview-only page could not take these points: fall back to the CPU renderer
                // for every dab the page had already stamped (the page is dropped, so its old
                // pixels are no longer shown).
                l.gpu = None;
                l.gpu_failed = true;
                let cpu = match &mut l.stroke {
                    EngineStroke::Brush(s) => s.render_cpu_all(),
                    _ => l.stroke.push(&pts),
                };
                cpu.map(|r| l.damage.push(r)).ok();
            }
            if d.tool == Tool::MixerBrush {
                // Keep the last valid preview and its document/revision guard. All input
                // stays in the drag; release replays it without the preview tile budget.
                l.preview_failed = true;
                app.ui.status = e.to_string();
                app.ui.status_error = true;
            } else {
                drop_live = true;
            }
        }
    }
    if let Some(gpu) = app.gpu.as_ref() {
        update_gpu_preview(gpu, l);
    }
    if l.gpu_failed && l.gpu.is_none() {
        if let EngineStroke::Brush(s) = &mut l.stroke
            && s.is_preview_only()
            && let Ok(r) = s.render_cpu_all()
        {
            l.damage.push(r);
        }
    }
    if drop_live {
        if let Some(mut l) = app.live_stroke.take() {
            l.park_gpu_page(app.gpu.as_ref());
        }
    }
    app.perf.stage.stroke_ms += crate::gpu_canvas::now_ms() - started;
}

/// The points the live retouching stroke has rendered.
#[cfg(test)]
pub(crate) fn live_retouch_points(app: &PhotocraftApp) -> Option<Vec<photocraft_engine::paint::StrokePoint>> {
    match &app.live_stroke.as_ref()?.stroke {
        EngineStroke::Retouch(l) => Some(l.points().to_vec()),
        _ => None,
    }
}

/// Offer the Clone Stamp's or History Brush's live stroke, or a Dodge, Burn, Sponge, Blur, Sharpen
/// or Smudge one, with the drag points it hasn't rendered yet, to the command
/// `retouch_ui::finish_stroke` commits, which then takes its pixels instead of rendering the
/// stroke again.
pub(super) fn offer_live_retouch(app: &mut PhotocraftApp, d: &Drag) {
    let dab = crate::retouch_ui::dab_params(app, d.tool).is_some();
    let retouch = matches!(d.tool, Tool::CloneStamp | Tool::HistoryBrush) || crate::retouch_ui::brush_mode(app, d.tool) == crate::retouch_ui::BrushMode::History;
    if !dab && !retouch {
        return;
    }
    let Some(LiveStroke { stroke, fed, .. }) = app.live_stroke.take() else { return };
    let rest: Vec<_> = d.points.get(fed..).unwrap_or_default().iter().map(|q| photocraft_engine::paint::StrokePoint::new(q[0], q[1], q[2] as f32)).collect();
    // A refused offer (the brush changed mid-stroke, say) leaves the commit to render the stroke.
    match stroke {
        EngineStroke::Retouch(mut live) if !dab => {
            if rest.is_empty() || live.push(&rest).is_ok() {
                let _ = app.session.offer_live_retouch(*live);
            }
        }
        EngineStroke::Dab(mut live) if dab => {
            if rest.is_empty() || live.push(&rest).is_ok() {
                let _ = app.session.offer_live_dab(*live);
            }
        }
        _ => {}
    }
}

/// A pen tap (a drag still at its one press point when released) paints its dab at the highest
/// pressure the pen reached during the contact, not just the first sample's (#1798). A mouse is
/// unchanged at full pressure.
pub(super) fn tap_at_peak_pressure(app: &mut PhotocraftApp) {
    if app.stylus.sample().is_none() {
        return;
    }
    let peak = f64::from(app.stylus.tap_pressure());
    let mut refresh_mixer = false;
    if let Some(d) = app.drag.as_mut().filter(|d| d.points.len() == 1)
        && let Some(p) = d.points.first_mut()
    {
        refresh_mixer = d.tool == Tool::MixerBrush && peak > p[2];
        p[2] = p[2].max(peak);
    }
    if refresh_mixer {
        app.live_stroke = begin_live_stroke(app);
    }
}

/// While a stroke is held still, its point repeats this often (in ms) so time-based brush
/// features (airbrush build-up, smoothing catch-up) keep going, as when the pen moves.
pub(super) const HOLD_REPEAT_MS: f64 = 16.0;

/// Is the live stroke one that changes while the pointer is held still (airbrush Build-up, or
/// smoothing catching up)? Only then does a held pointer repeat its point and keep repainting.
pub(super) fn stroke_wants_time(app: &PhotocraftApp) -> bool {
    app.live_stroke.as_ref().is_some_and(|l| l.stroke.wants_time())
}

/// Time of sample `k` of the `n` samples a frame delivered, spread evenly after `base` (the
/// previous point) up to `now` (this frame): egui's pointer events carry no timestamps.
pub(crate) fn spread_ms(base: f64, now: f64, k: usize, n: usize) -> f64 {
    // Not after `base` (or not comparable, NaN): every sample takes the frame time.
    if n == 0 || now.partial_cmp(&base) != Some(std::cmp::Ordering::Greater) {
        return now;
    }
    base + (now - base) * (k + 1) as f64 / n as f64
}

/// Tools whose gesture follows a freehand path (a polyline of the input points), so every pointer
/// sample the OS delivered improves the result. Other tools are driven by the pointer's latest
/// position (endpoints, anchors, guides), so feeding them a whole frame's moves only repeats work.
pub(crate) fn freehand_tool(tool: Tool) -> bool {
    matches!(
        tool,
        Tool::Brush
            | Tool::Pencil
            | Tool::MixerBrush
            | Tool::ColorReplacement
            | Tool::Eraser
            | Tool::BackgroundEraser
            | Tool::HistoryBrush
            | Tool::Remove
            | Tool::ArtHistoryBrush
            | Tool::SpotHealing
            | Tool::Healing
            | Tool::CloneStamp
            | Tool::PatternStamp
            | Tool::Blur
            | Tool::Sharpen
            | Tool::Smudge
            | Tool::Dodge
            | Tool::Burn
            | Tool::Sponge
            | Tool::Lasso
            | Tool::LassoFill
            | Tool::MagneticLasso
            | Tool::Patch
            | Tool::ContentAwareMove
            | Tool::QuickSelection
            | Tool::FreeformPen
    )
}

/// The pointer moves this frame delivered while `button` was held, in order. `down_at_start` is
/// whether the button was already down when the frame began. A move before a press or after a
/// release in the same frame is dropped, so a gesture never picks up input from outside its own
/// press..release interval.
pub(super) fn pointer_moves(events: &[egui::Event], button: egui::PointerButton, down_at_start: bool) -> Vec<Pos2> {
    let mut down = down_at_start;
    let mut out = Vec::new();
    for e in events {
        match e {
            egui::Event::PointerButton { button: b, pressed, .. } if *b == button => down = *pressed,
            egui::Event::PointerMoved(p) if down => out.push(*p),
            _ => {}
        }
    }
    out
}

/// Modifiers attached to the pointer event itself. Some input sources provide these without a
/// separate `ModifiersChanged` event, so use them for click gestures before falling back to the
/// frame-wide modifier state.
pub(super) fn pointer_button_modifiers(events: &[egui::Event], button: egui::PointerButton) -> Option<egui::Modifiers> {
    events.iter().rev().find_map(|e| match e {
        egui::Event::PointerButton { button: b, modifiers, .. } if *b == button => Some(*modifiers),
        _ => None,
    })
}

/// The line from the brush to the pointer while stroke smoothing lags (Pulled String Mode and
/// Stroke Catch-up, #3479): a dark underlay and a light line stay visible on any pixels, and a dot
/// marks the brush end.
pub(super) fn draw_smoothing_string(painter: &egui::Painter, xf: &ViewXform, (brush, pointer): ([f64; 2], [f64; 2])) {
    let (a, b) = (xf.to_screen(brush[0] as f32, brush[1] as f32), xf.to_screen(pointer[0] as f32, pointer[1] as f32));
    if a.distance(b) < 2.0 {
        return;
    }
    painter.line_segment([a, b], Stroke::new(3.0, Color32::from_black_alpha(110)));
    painter.line_segment([a, b], Stroke::new(1.0, Color32::WHITE));
    painter.circle_filled(a, 2.5, Color32::WHITE);
}

/// Commit a Brush, Pencil or Eraser drag. The live stroke already rendered it: its pixels are
/// offered to the commit (`Session::offer_live_stroke`), so release costs no second render, and
/// the canvas then refreshes only what it hadn't shown yet (`CommittedStroke`).
pub(super) fn commit_brush_stroke(app: &mut PhotocraftApp, d: &Drag) {
    let live = app.live_stroke.take();
    let mut p = stroke_params(app, d, &app.stylus.stroke_points(&d.points));
    if let Some(seed) = live.as_ref().and_then(|l| l.stroke.seed()) {
        p["seed"] = json!(seed);
    }
    let Some(mut l) = live else {
        let _ = app.run(stroke_command(app, d.tool), p);
        return;
    };
    let preview_only = matches!(&l.stroke, EngineStroke::Brush(s) if s.is_preview_only());
    // Points the live stroke hasn't rendered yet (the release frame's last moves).
    let t0 = app.stylus.point_ms(0);
    let rest: Vec<_> = (l.fed..d.points.len())
        .filter_map(|i| {
            let q = d.points.get(i)?;
            let t = app.stylus.stroke.get(i).or(app.stylus.stroke.last()).copied().unwrap_or_default();
            let mut sp = photocraft_engine::paint::StrokePoint::new(q[0], q[1], q[2] as f32);
            (sp.tilt_x, sp.tilt_y, sp.rotation) = (t[0], t[1], t[2]);
            sp.time = app.stylus.point_ms(i) - t0;
            Some(sp)
        })
        .collect();
    // A stroke that only ever ran on the GPU ends here: stamp its last dabs into the page, take the
    // page's pixels once, and offer them. Nothing renders the stroke a second time on release.
    if preview_only {
        let mut tail_ok = true;
        if !rest.is_empty() {
            if let EngineStroke::Brush(s) = &mut l.stroke {
                match s.push_preview_only(&rest) {
                    Ok(_) => l.fed = d.points.len(),
                    Err(_) => tail_ok = false,
                }
            }
        }
        // A tail the page can't take (or a page that just failed) means this stroke must be
        // rendered once after all: the commit is then the stroke's only render.
        if !tail_ok {
            l.park_gpu_page(app.gpu.as_ref());
            let _ = app.run(stroke_command(app, d.tool), p);
            return;
        }
        if let Some(gpu) = app.gpu.as_ref() {
            update_gpu_preview(gpu, &mut l);
        }
        if !take_page_pixels(app, &mut l) {
            l.park_gpu_page(app.gpu.as_ref());
            let _ = app.run(stroke_command(app, d.tool), p);
            return;
        }
    }
    l.park_gpu_page(app.gpu.as_ref());
    if !preview_only {
        match l.stroke.push(&rest) {
            Ok(r) => l.damage.push(r),
            // The live stroke can't show these points: the commit renders the stroke itself.
            Err(_) => {
                let _ = app.run(stroke_command(app, d.tool), p);
                return;
            }
        }
    }
    let LiveStroke { stroke, doc, key, damage, .. } = l;
    let before = app.session.documents().iter().find(|st| st.doc.id == doc).map(|st| st.doc.clone());
    if let EngineStroke::Brush(stroke) = stroke
        && app.session.offer_live_stroke(*stroke).is_err()
    {
        app.session.clear_live_stroke();
    }
    let started = crate::gpu_canvas::now_ms();
    let result = app.run(stroke_command(app, d.tool), p);
    app.perf.stage.stroke_ms += crate::gpu_canvas::now_ms() - started;
    app.session.clear_live_stroke();
    let Ok(r) = result else { return };
    let after = app.session.documents().iter().find(|st| st.doc.id == doc).map(|st| (st.revision, st.doc.clone()));
    if r.get("fromLive").and_then(serde_json::Value::as_bool) == Some(true)
        && let Some((revision, after)) = after
    {
        let relayout = before.map_or(DRect::EMPTY, |b| photocraft_compose::relayout_damage(&b, &after));
        app.committed_stroke = Some(CommittedStroke { doc, revision, key, damage, relayout });
    } else {
        // Rendered again from scratch: the commit's damage rect refreshes the stroke.
        let shown = CommittedStroke { doc, revision: 0, key, damage, relayout: DRect::EMPTY };
        // Raw preview key 0 = the document itself (its colour display folded in).
        shown_as_document(app, doc, |k| shown.since(k).is_some());
    }
}

/// Pencil (and a Pencil-mode Eraser) dabs sit on the pixel grid. Clicks anywhere inside one
/// pixel must produce the same point, or a ⇧-click line changes with the sub-pixel position.
pub(super) fn snap_aliased_tip(app: &PhotocraftApp, tool: Tool, x: f64, y: f64) -> (f64, f64) {
    let pencil = tool == Tool::Pencil || crate::eraser_ui::pencil_mode(app, tool);
    if !pencil {
        return (x, y);
    }
    let (cx, cy) = photocraft_engine::paint::grid_center(x, y, app.session.tools.brush.size);
    (f64::from(cx), f64::from(cy))
}

/// "mask" when the Layers panel targets (or the canvas shows) the active layer's mask, or the layer
/// is an adjustment layer with one (it has no pixels: #4298), else "pixels".
pub fn paint_target(app: &PhotocraftApp) -> serde_json::Value {
    use photocraft_engine::channel_cmds::ChannelTarget;
    let Some(st) = app.session.active() else { return json!("pixels") };
    // A targeted alpha channel (Channels panel) or Quick Mask mode wins over the layer.
    match st.channel_view.target {
        ChannelTarget::Alpha(i) if i < st.doc.channels.len() => return json!({ "channel": i }),
        ChannelTarget::Composite if st.doc.quick_mask.is_some() => return json!("quickMask"),
        ChannelTarget::LayerMask => return json!("mask"),
        ChannelTarget::Color(_) => {
            if let Some(view) = photocraft_engine::mask_view_cmds::current(st) {
                return json!(if view.filter { "filterMask" } else { "mask" });
            }
            // A colour set edits a raster layer's own pixels. The rows stay selected across layer
            // switches, so an adjustment layer's mask and a layer that needs rasterizing first
            // keep the layer's own target below.
            let raster = st.active_layer.and_then(|id| st.doc.layer(id)).is_some_and(|l| matches!(l.content, photocraft_doc::LayerContent::Raster(_)));
            if raster && let Some(colors) = photocraft_engine::color_channels::selected(&app.session) {
                return colors.params();
            }
        }
        _ => {}
    }
    // A smart object's targeted (or shown) filter mask takes the paint (FILE-215-3).
    if app.filter_mask_targeted() {
        return json!("filterMask");
    }
    let has_mask = st.active_layer.and_then(|id| st.doc.layer(id)).is_some_and(|l| l.mask.is_some());
    // Viewing the mask (⌥-click its thumbnail, #196) paints the mask.
    let viewing = photocraft_engine::mask_view_cmds::current(st).is_some_and(|v| !v.filter);
    let mask = app.ui.mask_target || viewing || crate::adjustment_layer_active(st);
    json!(if mask && has_mask { "mask" } else { "pixels" })
}

/// Colour rows can remain selected behind a viewed mask; restrictions follow what is edited.
/// Several rows stop Move and transforms on any layer, which the engine refuses there too.
pub(crate) fn multiple_color_target(app: &PhotocraftApp) -> bool {
    let Some(st) = app.session.active() else { return false };
    matches!(st.channel_view.target, photocraft_engine::channel_cmds::ChannelTarget::Color(_))
        && photocraft_engine::mask_view_cmds::current(st).is_none()
        && photocraft_engine::color_channels::selected(&app.session).is_some_and(|colors| colors.len() > 1)
}
