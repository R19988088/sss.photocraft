//! The Mixer Brush drawn live: the engine's own dabs, mixed dab by dab into a copy of the
//! document, so the canvas shows the real mixing while the pointer moves instead of on release.
//!
//! The mixing itself is [`photocraft_paint::mixer::apply_mixer_dab`], the per-dab half of the
//! commit's `apply_mixer_stroke`; the dabs come from the same `DabGenerator` `paint.mixerBrush`
//! renders, so the stroke ends on the pixels the release commits.
use super::{
    EngineError, LiveCommit, MixerSettings, Result, Session, StrokePoint, Surface, Value, bad, check_coords, has_paintable, layer_id, mixer_start, parse_points,
};
use photocraft_doc::{Document, LayerId};
use photocraft_geom::{Rect, TileCoord};
use photocraft_paint::dynamics::DabGenerator;
use photocraft_paint::mixer::{MixerState, apply_mixer_dab, apply_mixer_dab_surface};
use photocraft_paint::retouch::{Footprint, Region, mix_back};
use photocraft_paint::{BrushContext, Dab};
use std::collections::HashSet;
use std::sync::Arc;

const CMD: &str = "paint.mixerBrush";
/// Dab and footprint budgets of the preview: a stroke past them is finished by the commit alone.
const MAX_DABS: usize = 250_000;
const MAX_DAB_PIXELS: u64 = 8_388_608;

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
    /// Sample All Layers: the composite before the stroke, grown a tile at a time.
    sample: Option<Surface>,
    sample_doc: Option<Arc<Document>>,
    sample_ready: HashSet<TileCoord>,
    /// One reusable coverage buffer for the stroke's dabs (hundreds of MB saved on 2000 px tips).
    footprint: Option<Footprint>,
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
        let (brush, settings, state) = mixer_start(s, p)?;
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
            sample_ready: HashSet::new(),
            footprint: None,
            index: 0,
            bounds: Rect::EMPTY,
            points: Vec::new(),
            base,
        };
        live.push(&pts)?;
        // Show the first dab on press instead of holding it until the pointer moves (or releases).
        let (mut dabs, mut dual) = (Vec::new(), Vec::new());
        live.generator.flush_pending_first(&mut dabs, &mut dual);
        live.apply_dabs(&dabs)?;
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
        let mut fp = self.footprint.take().unwrap_or_else(|| Footprint { dab: *dab, index: 0, rect: Rect::EMPTY, cov: Vec::new() });
        self.ctx.footprint_into(dab, self.index, &mut fp);
        self.index += 1;
        if self.sample.is_some() {
            self.fill_sample(r);
        }
        let (surf, _) = crate::channel_cmds::target_surface(Arc::make_mut(&mut self.doc), self.layer, &self.params)?;
        let fmt = surf.format();
        if self.selection.is_none()
            && apply_mixer_dab_surface(surf, &fp, &fmt, self.sample.as_ref(), &self.settings, &mut self.state, self.lock)
        {
            self.footprint = Some(fp);
            return Ok(r);
        }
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
        self.footprint = Some(fp);
        Ok(r)
    }

    /// Composite the pre-stroke document over `r` for Sample All Layers, without the paint the
    /// preview has laid down since. Each 256 px tile is composited once per stroke, when a dab
    /// first touches it, instead of recompositing the dab's whole rectangle on every dab.
    fn fill_sample(&mut self, r: Rect) {
        if self.sample_doc.is_none() || self.sample.is_none() {
            return;
        }
        let Some(doc) = self.sample_doc.as_ref() else { return };
        for tc in r.tiles() {
            if !self.sample_ready.insert(tc) {
                continue;
            }
            let tr = tc.rect();
            let buf = photocraft_compose::render(doc, tr);
            let flat: Vec<f32> = buf.px.iter().flatten().copied().collect();
            if let Some(sample) = &mut self.sample {
                sample.write_region(tr, &flat);
            }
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