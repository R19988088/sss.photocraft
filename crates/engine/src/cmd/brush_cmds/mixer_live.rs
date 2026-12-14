//! The Mixer Brush drawn live: the engine's own dabs, mixed dab by dab into a copy of the
//! document, so the canvas shows the real mixing while the pointer moves instead of on release.
//!
//! The mixing itself is [`photocraft_paint::mixer::apply_mixer_dab`], the per-dab half of the
//! commit's `apply_mixer_stroke`; the dabs come from the same `DabGenerator` `paint.mixerBrush`
//! renders, so the stroke ends on the pixels the release commits.
use super::{
    EngineError, LiveCommit, MixerSettings, Result, Session, StrokePoint, Surface, Value, bad, check_coords, color, flag, has_paintable, layer_id, parse_points,
    pct, resolve_brush,
};
use photocraft_doc::{Document, LayerId};
use photocraft_geom::Rect;
use photocraft_paint::dynamics::DabGenerator;
use photocraft_paint::mixer::{MixerState, apply_mixer_dab};
use photocraft_paint::retouch::{Region, mix_back};
use photocraft_paint::{BrushContext, Dab};
use std::sync::Arc;

const CMD: &str = "paint.mixerBrush";
/// The largest tip the live preview renders: larger valid tips mix on release.
const PREVIEW_SIZE: f32 = 1024.0;
/// Dab and footprint budgets of the preview: a stroke past them is finished by the commit alone.
const MAX_DABS: usize = 250_000;
const MAX_DAB_PIXELS: u64 = 4_194_304;

/// A cancellable Mixer Brush stroke shown while it is drawn.
pub struct LiveMixer {
    /// The active document with the stroke so far.
    pub doc: Arc<Document>,
    generator: DabGenerator,
    ctx: BrushContext,
    settings: MixerSettings,
    /// The brush's loaded paint and pickup from before the stroke: the commit starts from the
    /// session's copy of it, which the preview never writes.
    state: MixerState,
    layer: Option<LayerId>,
    params: Value,
    selection: Option<Surface>,
    lock: bool,
    /// Sample All Layers: the composite before the stroke, grown a dab at a time.
    sample: Option<Surface>,
    sample_doc: Option<Arc<Document>>,
    index: usize,
    bounds: Rect,
    points: Vec<StrokePoint>,
    base: (photocraft_doc::DocId, u64),
}

impl LiveMixer {
    /// Start from `paint.mixerBrush` params; their `points` are rendered.
    pub fn begin(s: &Session, p: &Value) -> Result<Self> {
        has_paintable(s).map_err(EngineError::Other)?;
        let pts = parse_points(p, CMD)?;
        let brush = resolve_brush(s, p, CMD)?;
        if brush.size > PREVIEW_SIZE {
            return Err(bad(CMD, "the tip is too large to preview while it is drawn"));
        }
        // The options `mixer_brush` reads: the brush's own Mixer Brush settings, overridden by the
        // scalar params.
        let bm = &brush.mixer;
        let settings = MixerSettings {
            wet: pct(p, "wet", bm.wet * 100.0),
            load: pct(p, "load", bm.load * 100.0),
            mix: pct(p, "mix", bm.mix * 100.0),
            flow: pct(p, "flow", bm.flow * 100.0),
            sample_all_layers: flag(p, "sampleAllLayers", bm.sample_all_layers),
        };
        let mut state = s.tools.mixer.clone();
        if flag(p, "loadAfterStroke", true) || state.reservoir.is_none() {
            state.load(color(p.get("color"), s.tools.foreground));
        }
        let layer = if crate::channel_cmds::is_channel_target(p) { None } else { Some(layer_id(s, p)?) };
        let st = s.active().ok_or(EngineError::NoDocument)?;
        let base = (st.doc.id, st.revision);
        let generator = DabGenerator::new(&brush, 1.0);
        let ctx = BrushContext::new(&brush);
        let mut doc = (*st.doc).clone();
        let selection = doc.selection.clone();
        let sample_doc = settings.sample_all_layers.then(|| Arc::new(doc.clone()));
        let (_, lock) = crate::channel_cmds::target_surface(&mut doc, layer, p)?;
        let sample = settings.sample_all_layers.then(|| Surface::new(photocraft_color::PixelFormat::RGBA32F));
        let mut live = Self {
            doc: Arc::new(doc),
            generator,
            ctx,
            settings,
            state,
            layer,
            params: p.clone(),
            selection,
            lock,
            sample,
            sample_doc,
            index: 0,
            bounds: Rect::EMPTY,
            points: Vec::new(),
            base,
        };
        live.push(&pts)?;
        Ok(live)
    }

    /// Render more points; returns the rectangle that changed.
    pub fn push(&mut self, pts: &[StrokePoint]) -> Result<Rect> {
        check_coords(pts, CMD)?;
        self.points.extend_from_slice(pts);
        let (mut dabs, mut dual) = (Vec::new(), Vec::new());
        self.generator.push(pts, &mut dabs, &mut dual);
        self.apply_dabs(&dabs)
    }

    /// End of stroke: the catch-up dabs the commit's `dabs(stroke)` ends with.
    pub fn finish(&mut self) -> Result<Rect> {
        let (mut dabs, mut dual) = (Vec::new(), Vec::new());
        self.generator.finish(&mut dabs, &mut dual);
        self.apply_dabs(&dabs)
    }

    fn apply_dabs(&mut self, dabs: &[Dab]) -> Result<Rect> {
        let mut damage = Rect::EMPTY;
        for dab in dabs {
            damage = damage.union(&self.mix_dab(dab)?);
        }
        self.bounds = self.bounds.union(&damage);
        Ok(damage)
    }

    /// The stroke as its commit takes it: the pixels rendered so far, which the commit stores
    /// instead of painting the stroke again.
    pub fn into_commit(self) -> Result<LiveCommit> {
        let mut doc = (*self.doc).clone();
        let (surf, _) = crate::channel_cmds::target_surface(&mut doc, self.layer, &self.params)?;
        Ok(LiveCommit {
            cmd: CMD.into(),
            base: self.base,
            params: self.params,
            seed: None,
            points: self.points.clone(),
            surface: surf.clone(),
            bounds: self.bounds,
            mixer: Some(self.state.clone()),
        })
    }

    fn mix_dab(&mut self, dab: &Dab) -> Result<Rect> {
        let r = self.ctx.dab_rect(dab, false);
        if r.is_empty() {
            return Ok(Rect::EMPTY);
        }
        if self.index >= MAX_DABS {
            return Err(bad(CMD, "Mixer Brush stroke exceeds 250000 dabs; start another stroke"));
        }
        if u64::from(r.width()).saturating_mul(u64::from(r.height())) > MAX_DAB_PIXELS {
            return Err(bad(CMD, "Mixer Brush footprint exceeds 4194304 pixels"));
        }
        let fp = self.ctx.footprint(dab, self.index);
        self.index += 1;
        if self.sample.is_some() {
            self.fill_sample(r);
        }
        let (surf, _) = crate::channel_cmds::target_surface(Arc::make_mut(&mut self.doc), self.layer, &self.params)?;
        let fmt = surf.format();
        let mut work = Region::read(surf, r);
        apply_mixer_dab(&mut work, &fp, &fmt, self.sample.as_ref(), &self.settings, &mut self.state, self.lock);
        match &self.selection {
            // The commit's `apply_mixer_stroke` mixes a working copy back at the brush's opacity (1
            // for the Mixer Brush) times the selection. Without one the mix is a plain copy, so
            // write the dab straight back.
            None => work.write(surf),
            Some(sel) => {
                let orig = Region::read(surf, r);
                mix_back(surf, &orig, &work, r, 1.0, Some(sel), self.lock);
            }
        }
        Ok(r)
    }

    /// Composite the pre-stroke document over `r` for Sample All Layers, without the paint the
    /// preview has laid down since.
    fn fill_sample(&mut self, r: Rect) {
        let Some(doc) = &self.sample_doc else { return };
        let buf = photocraft_compose::render(doc, r);
        let flat: Vec<f32> = buf.px.iter().flatten().copied().collect();
        if let Some(sample) = &mut self.sample {
            sample.write_region(r, &flat);
        }
    }

    /// Everything the stroke has touched so far.
    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    /// The points rendered so far.
    pub fn points(&self) -> &[StrokePoint] {
        &self.points
    }

    /// The document and revision the stroke started on.
    pub fn base(&self) -> (photocraft_doc::DocId, u64) {
        self.base
    }

    /// See [`photocraft_paint::dynamics::DabGenerator::wants_time`].
    pub fn wants_time(&self) -> bool {
        self.generator.wants_time()
    }

    /// See [`photocraft_paint::dynamics::DabGenerator::smoothing_string`].
    pub fn smoothing_string(&self) -> Option<([f64; 2], [f64; 2])> {
        self.generator.smoothing_string()
    }
}