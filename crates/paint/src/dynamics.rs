//! From input points to dabs: smoothing, brush pose, path walking (spacing, airbrush build-up) and
//! the per-dab dynamics (shape, scattering, transfer, colour, texture depth).
//!
//! Everything is incremental (feed points in any chunking, get the same dabs) and deterministic:
//! jitter comes from [`crate::rng`] keyed by the stroke seed and the step/dab index.

use photocraft_geom::Point;

use crate::brush::{BrushSettings, Control, Dynamic, Smoothing};
use crate::rng::{rand_signed, rand01, stream};
use crate::{Dab, StrokePoint};

/// Maximum pulled-string length at 100 % smoothing, in screen pixels.
pub const MAX_STRING_PX: f64 = 100.0;

/// Longest pixel-grid segment (in pixels) before falling back to distance spacing.
const MAX_GRID_STEPS: f64 = 1e7;

/// Maximum airbrush catch-up dabs for one input segment.
const MAX_AIRBRUSH_DABS_PER_SEGMENT: usize = 512;

/// Most steps one distance-spaced segment emits: two far-apart points at a quarter-pixel spacing
/// would otherwise be billions of steps, all buffered before the first is drawn. (Upstream's
/// security cap #8957, which the curved walker must keep.)
const MAX_DISTANCE_STEPS_PER_SEGMENT: usize = 1 << 20;

/// Most steps one stroke emits in total, over all its segments and spacing modes; later ones are
/// dropped (a real stroke is orders of magnitude shorter). (Upstream's #11195.)
const MAX_STEPS_PER_STROKE: u64 = 1 << 21;

// The speed a Speed dial reads, as ProCraft measures it (`stroke.rs`): how far the input moved in
// a frame of a 60 Hz display, none up to `SPEED_SLOW` and rising (as the square root) to full
// `SPEED_SPAN` further on. Both are scaled by the input's speed distance (a setting this app does
// not have, so 1.0).
const SPEED_SLOW: f32 = 25.0;
const SPEED_SPAN: f32 = 100.0;
/// How many frames the speed is smoothed over (the first move is taken as it is).
const SPEED_FRAMES: f32 = 3.0;
/// The frames between two samples that carry the same time: a pen's at 240 points a second, a
/// finger's at 120 (ProCraft's `sample_frames`).
const PEN_SAMPLE_FRAMES: f32 = 0.25;
const FINGER_SAMPLE_FRAMES: f32 = 0.5;

// The path between two input points bends along a Centripetal Catmull–Rom stretch (ProCraft's
// `walk_curve`), walked in chords of at most `CURVE_STEP` pixels. This is what makes a stroke
// whose points are far apart — a fast stroke, a sparse tablet — read as a curve instead of a
// polyline of straight chords.
const CURVE_STEP: f64 = 4.0;
const MOST_CURVE_PIECES: usize = 64;

// ProCraft's classic end taper (its default pen taper `{ end: 0.2, size: 0.8 }`, see
// `BrushSettings::taper`): the last `end × CLASSIC_TAPER_SPAN` canvas pixels of the stroke fade the
// pen's pressure to `1 - size` of it, so the lift thins the stroke the way the pen's own lift
// would — only pressure is touched (`taper_end`), the brush's own dynamics decide what that does
// to the size, the opacity and the rest.

/// Fade the pen's pressure over the stroke's last stretch (ProCraft's classic end taper and its
/// `Taper::applied` with a sharp tip: the share `1 - size * grown`, `grown` 0 where the taper
/// starts and 1 at the lift). Only pressure changes: a brush whose size follows pressure thins, a
/// brush whose opacity follows it fades, and a brush that follows neither keeps its full size — a
/// tap of a stroke (nothing moved) keeps its whole size too.
///
/// Nothing in the stroke path calls it any more: the lift keeps the dabs the pen laid while it
/// was down (2026-11-23, no pressure post-processing at the lift), so a re-rendered, re-pressured
/// tail cannot appear. Kept for the behaviour tests and any caller that wants the classic fade.
pub fn taper_end(brush: &BrushSettings, pts: &mut [StrokePoint]) {
    let taper = brush.taper;
    if !taper.enabled || !(taper.size > 0.0) {
        return;
    }
    let span = taper.span_px();
    if !(span > 0.0) || pts.len() < 2 {
        return;
    }
    // How far along its own path each point sits, and the path's whole length.
    let mut at = Vec::with_capacity(pts.len());
    let mut total = 0.0;
    at.push(0.0);
    for w in pts.windows(2) {
        let (dx, dy) = (w[1].x - w[0].x, w[1].y - w[0].y);
        total += (dx * dx + dy * dy).sqrt();
        at.push(total);
    }
    // A tap (no path at all) keeps its whole size, as ProCraft's.
    if !(total > 0.0) {
        return;
    }
    for (p, at) in pts.iter_mut().zip(at) {
        // 0 where the taper starts (one span before the lift) and 1 at the lift itself.
        let grown = (1.0 - (total - at) / span).clamp(0.0, 1.0) as f32;
        let share = (1.0 - taper.size * grown).clamp(0.0, 1.0);
        p.pressure = (p.pressure * share).clamp(0.0, 1.0);
    }
}

/// The dab centre of the pixel-grid cell holding `v` (see [`PathWalker::pixel_grid`]): the
/// pixel's centre for `offset` 0.5, the nearest pixel corner for 0. A value within rounding
/// noise of a cell boundary counts as on it, so a line lands on the same pixels both ways.
pub(crate) fn grid_cell(v: f64, offset: f64) -> f64 {
    let w = v - offset + 0.5;
    let w = if (w - w.round()).abs() < 1e-7 { w.round() } else { w };
    w.floor() + offset
}

#[inline]
fn lerp_pt(a: &StrokePoint, b: &StrokePoint, f: f64) -> StrokePoint {
    let ff = f as f32;
    StrokePoint {
        is_pen: a.is_pen || b.is_pen,
        x: a.x + (b.x - a.x) * f,
        y: a.y + (b.y - a.y) * f,
        pressure: a.pressure + (b.pressure - a.pressure) * ff,
        tilt_x: a.tilt_x + (b.tilt_x - a.tilt_x) * ff,
        tilt_y: a.tilt_y + (b.tilt_y - a.tilt_y) * ff,
        rotation: a.rotation + (b.rotation - a.rotation) * ff,
        wheel: a.wheel + (b.wheel - a.wheel) * ff,
        time: a.time + (b.time - a.time) * f,
    }
}

/// The point at `t` (0 at `b`, 1 at `c`) of the centripetal Catmull–Rom stretch that runs from `b`
/// to `c` with `a` before it — ProCraft's `catmull_rom` with no point after the stretch, which is
/// the parabola through the three there are. The curve passes through the points and bends as the
/// path runs in from them, with no loops or cusps where they bunch up.
fn curve_point(a: Option<[f64; 2]>, b: [f64; 2], c: [f64; 2], t: f64) -> [f64; 2] {
    if !t.is_finite() || t <= 0.0 {
        return b;
    }
    if t >= 1.0 {
        return c;
    }
    let knot = |x: [f64; 2], y: [f64; 2]| {
        let d = ((x[0] - y[0]).powi(2) + (x[1] - y[1]).powi(2)).sqrt();
        d.sqrt().max(1e-4)
    };
    let t2 = knot(b, c);
    let u = t2 * t;
    let mix = |x: [f64; 2], y: [f64; 2], from: f64, to: f64| {
        let share = (u - from) / (to - from);
        [x[0] + (y[0] - x[0]) * share, x[1] + (y[1] - x[1]) * share]
    };
    let middle = mix(b, c, 0.0, t2);
    match a {
        Some(a) => {
            let t0 = -knot(a, b);
            mix(mix(a, b, t0, 0.0), middle, t0, t2)
        }
        None => middle,
    }
}

/// The stretch from `a` to `p` walked along ProCraft's centripetal Catmull–Rom curve
/// (`walk_curve`), bent by the point `before` that ran in to `a`: `a` first, then pieces of at most
/// `CURVE_STEP` pixels, the last one `p` itself. Pressure, tilt, rotation and wheel change evenly
/// along each piece (`lerp_pt`, ProCraft's `PathPoint::lerp`). A stretch short enough to be one
/// piece is the chord itself, so nothing changes for dense input.
fn curve_pieces(before: Option<[f64; 2]>, a: &StrokePoint, p: &StrokePoint) -> Vec<StrokePoint> {
    let whole = ((p.x - a.x).powi(2) + (p.y - a.y).powi(2)).sqrt();
    let pieces = if whole.is_finite() { ((whole / CURVE_STEP).ceil() as usize).clamp(1, MOST_CURVE_PIECES) } else { 1 };
    let mut out = Vec::with_capacity(pieces + 1);
    out.push(*a);
    for i in 1..=pieces {
        let t = i as f64 / pieces as f64;
        let mut q = lerp_pt(a, p, t);
        if i < pieces {
            let at = curve_point(before, [a.x, a.y], [p.x, p.y], t);
            q.x = at[0];
            q.y = at[1];
        }
        out.push(q);
    }
    out
}

// ---------------------------------------------------------------------------
// Smoothing
// ---------------------------------------------------------------------------

/// The smoothed brush moved `f` of the way from `brush` towards the pointer `p`. Its pose
/// (pressure, tilt, rotation, wheel) moves with it, so the lagging brush paints with the pose the
/// pen had along the way, not the pointer's newest one. Taking the pointer's pressure made a fast
/// stroke's lift thin the brush while it still trailed far behind, and the end catch-up a hairline
/// (#5713). Time is the pointer's.
fn pull(brush: &StrokePoint, p: &StrokePoint, f: f64) -> StrokePoint {
    let ff = f as f32;
    // Barrel rotation takes the shorter way round.
    let dr = (p.rotation - brush.rotation + 540.0).rem_euclid(360.0) - 180.0;
    StrokePoint {
        is_pen: brush.is_pen || p.is_pen,
        x: brush.x + (p.x - brush.x) * f,
        y: brush.y + (p.y - brush.y) * f,
        pressure: brush.pressure + (p.pressure - brush.pressure) * ff,
        tilt_x: brush.tilt_x + (p.tilt_x - brush.tilt_x) * ff,
        tilt_y: brush.tilt_y + (p.tilt_y - brush.tilt_y) * ff,
        rotation: (brush.rotation + dr * ff).rem_euclid(360.0),
        wheel: brush.wheel + (p.wheel - brush.wheel) * ff,
        time: p.time,
    }
}

/// Incremental pulled-string stroke control.
#[derive(Clone, Debug)]
pub struct Smoother {
    cfg: Smoothing,
    zoom: f64,
    pos: Option<StrokePoint>,
    last_input: Option<StrokePoint>,
}

impl Smoother {
    /// `zoom` is the view zoom (only used with `adjust_for_zoom`).
    pub fn new(cfg: &Smoothing, zoom: f32) -> Self {
        Self { cfg: cfg.clone(), zoom: f64::from(zoom.max(0.01)), pos: None, last_input: None }
    }

    fn active(&self) -> bool {
        self.cfg.enabled && self.cfg.pulled_string && self.cfg.amount > 0.0
    }

    /// Feed one input point; returns the brush positions to paint through.
    pub fn push(&mut self, p: StrokePoint, out: &mut Vec<StrokePoint>) {
        self.last_input = Some(p);
        if !self.active() {
            out.push(p);
            return;
        }
        let Some(pos) = self.pos else {
            self.pos = Some(p);
            out.push(p);
            return;
        };
        let amount = f64::from(self.cfg.amount.clamp(0.0, 1.0));
        let mut len = amount * MAX_STRING_PX;
        if self.cfg.adjust_for_zoom {
            len /= self.zoom;
        }
        let (dx, dy) = (p.x - pos.x, p.y - pos.y);
        let d = (dx * dx + dy * dy).sqrt();
        if d > len {
            let np = pull(&pos, &p, (d - len) / d);
            self.pos = Some(np);
            out.push(np);
        }
    }

    /// The string between the brush and the pointer: `(brush, pointer)` document positions while
    /// smoothing holds the brush back from the last input point, `None` when they coincide (or
    /// smoothing is off). The canvas draws it, as Photoshop does for Pulled String Mode.
    pub fn string(&self) -> Option<([f64; 2], [f64; 2])> {
        let (pos, last) = (self.pos?, self.last_input?);
        (self.active() && (pos.x != last.x || pos.y != last.y)).then_some(([pos.x, pos.y], [last.x, last.y]))
    }

    /// End of stroke: with Catch-Up On Stroke End the brush finishes at the last pointer position.
    pub fn finish(&mut self, out: &mut Vec<StrokePoint>) {
        if !self.active() || !self.cfg.catch_up_on_end {
            return;
        }
        if let (Some(pos), Some(last)) = (self.pos, self.last_input)
            && (pos.x != last.x || pos.y != last.y)
        {
            self.pos = Some(last);
            out.push(last);
        }
    }
}

/// Smooth a whole point list with the brush's smoothing settings.
pub fn smooth_points(cfg: &Smoothing, zoom: f32, pts: &[StrokePoint]) -> Vec<StrokePoint> {
    let mut s = Smoother::new(cfg, zoom);
    let mut out = Vec::with_capacity(pts.len());
    for p in pts {
        s.push(*p, &mut out);
    }
    s.finish(&mut out);
    out
}

// ---------------------------------------------------------------------------
// Path walking
// ---------------------------------------------------------------------------

/// One spacing (or airbrush time) step along the path.
#[derive(Clone, Copy, Debug)]
pub struct StepInput {
    pub point: StrokePoint,
    /// Visual (counter-clockwise, y-up) direction of travel in radians.
    pub direction: f32,
    pub initial_direction: f32,
    /// Sequential step number (0 = first).
    pub step: u64,
    /// Smoothed travel speed in pixels per millisecond.
    pub speed: f32,
    pub pressure_released: bool,
    pub distance: f32,
    /// The brush's tilt dial (0..1 of a quarter turn): where Pen Tilt controls start to act.
    pub tilt_angle: f32,
}

/// Walks a polyline and emits steps every `step_len(point)` pixels, plus airbrush steps in time.
#[derive(Clone, Debug)]
pub struct PathWalker {
    last: Option<StrokePoint>,
    /// Path distance from `last` to the next step.
    next_at: f64,
    /// First point, emitted lazily once the initial direction is known.
    pending_first: Option<StrokePoint>,
    initial_dir: Option<f32>,
    dir: f32,
    step: u64,
    /// Airbrush interval in ms (None = off).
    interval: Option<f64>,
    time_acc: f64,
    /// Pixel-grid stepping for small aliased tips: the dab-centre offset inside a pixel (see
    /// [`PathWalker::pixel_grid`]).
    grid: Option<f64>,
    sensor_point: Option<StrokePoint>,
    /// The pen's speed as ProCraft measures it: how far a 60 Hz frame's input moved, 0 up to
    /// `SPEED_SLOW` and rising to 1 at `SPEED_SLOW + SPEED_SPAN` (ProCraft's "0..1 of FAST"), so a
    /// dynamics' Speed dial reads the same on any hardware instead of taking pixels per millisecond.
    sensor_speed: f32,
    /// Whether a speed has been measured (the stroke's first point is taken as it is).
    speed_known: bool,
    /// The speed the last input point went at, for the dabs between the last two points.
    last_speed: f32,
    sensor_distance: f32,
    /// The point the path ran through before `last`: the bend of the curve between `last` and the
    /// point coming in (see [`curve_pieces`]).
    before: Option<[f64; 2]>,
    release_reference: f32,
    pressure_released: bool,
    /// The pitch the last dab was placed at. Each next pitch is the mean of it and the new one
    /// (ProCraft's `gap`), so a pen that presses or hurries eases the gaps over two dabs rather
    /// than jumping at one.
    gap: f64,
}

impl PathWalker {
    pub fn new(build_up_interval_ms: Option<f64>) -> Self {
        Self {
            last: None,
            next_at: 0.0,
            pending_first: None,
            initial_dir: None,
            dir: 0.0,
            step: 0,
            interval: build_up_interval_ms,
            time_acc: 0.0,
            grid: None,
            sensor_point: None,
            sensor_speed: 0.0,
            speed_known: false,
            last_speed: 0.0,
            sensor_distance: 0.0,
            before: None,
            release_reference: 1.0,
            pressure_released: false,
            gap: 0.0,
        }
    }

    /// Step pixel by pixel instead of by distance: one step per pixel along the segment's major
    /// axis, each at the dab centre (`offset` 0.5 for odd tip diameters, 0 for even ones, as
    /// `render::grid_center` snaps) of the pixel the segment's line crosses at that column (or
    /// row, when steep). A small aliased tip (the Pencil) then draws a clean 8-connected
    /// staircase: stepping by distance put two dabs in a row wherever the line crossed a pixel
    /// corner (#2139). The line is sampled where it really runs, not between the pixels holding
    /// the segment's ends, so a straight line split into pieces (by Smoothing, or the pointer
    /// samples of a ⇧-drag) paints the pixels of the whole line, whichever end it starts from
    /// (#6336).
    pub fn pixel_grid(mut self, offset: f64) -> Self {
        self.grid = Some(offset);
        self
    }

    /// Emits the pixel steps from `a` to `p` (see [`PathWalker::pixel_grid`]). False, emitting
    /// nothing, when the span is not finite or implausibly long: distance spacing takes over.
    fn grid_steps(&mut self, a: &StrokePoint, p: &StrokePoint, offset: f64, speed: f32, out: &mut impl FnMut(StepInput)) -> bool {
        // The pieces of a 45° line differ in rounding noise: keep them all on one major axis.
        let steep = (p.y - a.y).abs() > (p.x - a.x).abs() * (1.0 + 1e-9);
        let (am, an, pm, pn) = if steep { (a.y, a.x, p.y, p.x) } else { (a.x, a.y, p.x, p.y) };
        let (m0, m1) = (grid_cell(am, offset), grid_cell(pm, offset));
        let (dm, dn) = (pm - am, pn - an);
        let n = (m1 - m0).abs();
        if !(n.is_finite() && dn.is_finite()) || n > MAX_GRID_STEPS || dm == 0.0 {
            return false;
        }
        let dir = (m1 - m0).signum();
        for i in 1..=n as u64 {
            let c = m0 + dir * i as f64;
            // The last column's centre can sit up to half a pixel past `p`: the line goes on to
            // it, so the next piece of a straight line picks up where this one left off.
            let t = (c - am) / dm;
            let mut q = lerp_pt(a, p, t.clamp(0.0, 1.0));
            let cn = grid_cell(an + dn * t, offset);
            (q.x, q.y) = if steep { (cn, c) } else { (c, cn) };
            self.emit(q, speed, out);
        }
        true
    }

    fn input(&self, point: StrokePoint, speed: f32) -> StepInput {
        StepInput {
            point,
            direction: self.dir,
            initial_direction: self.initial_dir.unwrap_or(self.dir),
            step: self.step,
            speed,
            pressure_released: self.pressure_released,
            distance: self.sensor_distance,
            tilt_angle: 0.0,
        }
    }

    /// The frames of a 60 Hz display between `p` and the last input point (ProCraft's `gone`);
    /// a sample's own share of one when the point carries no time, as a pen reports at 240 Hz and
    /// a finger at 120.
    fn frames_since(&self, p: &StrokePoint) -> f32 {
        match self.last {
            Some(a) if p.time - a.time > 0.0 => ((p.time - a.time) * 0.06) as f32,
            _ => {
                if p.is_pen {
                    PEN_SAMPLE_FRAMES
                } else {
                    FINGER_SAMPLE_FRAMES
                }
            }
        }
        .max(1e-3)
    }

    /// The speed of a move `distance` pixels along in `frames` (ProCraft's `pressed_on`): none up
    /// to `SPEED_SLOW` pixels a frame, rising as the square root to full `SPEED_SPAN` further on,
    /// smoothed over `SPEED_FRAMES` frames (the stroke's first move is taken as it is).
    fn note_speed(&mut self, distance: f64, frames: f32) -> f32 {
        let moved = distance as f32 / frames;
        let over = (moved - SPEED_SLOW) / SPEED_SPAN;
        let now = if over > 0.0 { over.sqrt().min(1.0) } else { 0.0 };
        let held = if self.speed_known { SPEED_FRAMES / frames } else { 0.0 };
        self.sensor_speed = ((now + held * self.sensor_speed) / (held + 1.0)).clamp(0.0, 1.0);
        self.speed_known = true;
        self.sensor_speed
    }

    fn emit(&mut self, point: StrokePoint, speed: f32, out: &mut impl FnMut(StepInput)) {
        // A stroke keeps a bounded step count: a hostile pointer jump cannot make the walker
        // emit billions of dabs before anything is drawn (upstream #11195).
        if self.step >= MAX_STEPS_PER_STROKE {
            return;
        }
        if let Some(previous) = self.sensor_point {
            self.sensor_distance += (point.x - previous.x).hypot(point.y - previous.y) as f32;
        }
        self.sensor_point = Some(point);
        if point.pressure < self.release_reference - 0.002 {
            self.pressure_released = true;
            self.release_reference = point.pressure;
        } else if point.pressure > self.release_reference + 0.002 {
            self.pressure_released = false;
            self.release_reference = point.pressure;
        }
        let s = self.input(point, speed);
        self.step += 1;
        out(s);
    }

    pub fn push(&mut self, mut p: StrokePoint, step_len: &impl Fn(&StepInput) -> f64, out: &mut impl FnMut(StepInput)) {
        // ProCraft's `pressed_on` settles each input point before its dabs: its speed (so a dab's
        // Speed dial reads in 0..1 of a fast stroke, not pixels a millisecond). The pressure is
        // **not** evened out: it is the pen's at that point, so the stroke's tail follows the pen
        // to its lift. A low pass here (the old `soften`, two frames — about nine samples at a
        // pen's 240 Hz) held the last stretch at the coarser pressure before the lift, which reads
        // as a tail that refuses to thin. A point that did not move is a lift or a press in place:
        // it keeps the pressure it reports.
        let mut speed = self.sensor_speed;
        if let Some(a) = self.last {
            let distance = (p.x - a.x).hypot(p.y - a.y);
            let frames = self.frames_since(&p);
            speed = self.note_speed(distance, frames);
        }
        let Some(a) = self.last else {
            // The stroke's first point is taken as it is.
            self.last = Some(p);
            self.last_speed = speed;
            self.pending_first = Some(p);
            self.next_at = step_len(&self.input(p, speed));
            self.gap = self.next_at;
            return;
        };
        let (dx, dy) = (p.x - a.x, p.y - a.y);
        let len = (dx * dx + dy * dy).sqrt();
        if len > 1e-9 {
            self.dir = (-dy).atan2(dx) as f32;
            if self.initial_dir.is_none() {
                self.initial_dir = Some(self.dir);
            }
        }
        if let Some(f) = self.pending_first.take() {
            self.emit(f, self.last_speed, out);
        }
        if len > 1e-9 {
            if !self.grid.is_some_and(|g| self.grid_steps(&a, &p, g, speed, out)) {
                // The stretch is walked along the curve through the points (ProCraft's
                // `walk_curve`), piece by piece: a stroke whose points came far apart (a fast
                // stroke, a sparse tablet) then bends through them instead of turning at each one.
                let pieces = curve_pieces(self.before, &a, &p);
                let mut walked = 0.0f64;
                let mut from = a;
                let mut emitted = 0usize;
                let mut cut_short = false;
                for to in pieces.iter().skip(1) {
                    let piece = ((to.x - from.x).powi(2) + (to.y - from.y).powi(2)).sqrt();
                    if piece > 1e-9 {
                        self.dir = (-(to.y - from.y)).atan2(to.x - from.x) as f32;
                        while self.next_at <= piece + 1e-9 {
                            // One segment emits a bounded number of steps: a pointer that jumps
                            // a billion pixels must not buffer billions of dabs (upstream #8957).
                            if emitted >= MAX_DISTANCE_STEPS_PER_SEGMENT || self.step >= MAX_STEPS_PER_STROKE {
                                cut_short = true;
                                break;
                            }
                            let t = (self.next_at / piece).min(1.0);
                            let q = lerp_pt(&from, to, t);
                            // The speed runs with the line: a dab half way along goes half way
                            // between the two points' speeds (ProCraft's `PathPoint::lerp`).
                            let f = if len > 0.0 { ((walked + t * piece) / len).clamp(0.0, 1.0) } else { 1.0 };
                            let sp = (self.last_speed as f64 + (f64::from(speed) - f64::from(self.last_speed)) * f) as f32;
                            self.emit(q, sp, out);
                            emitted += 1;
                            let gap = step_len(&self.input(q, sp)).max(0.25);
                            self.next_at += 0.5 * (self.gap + gap);
                            self.gap = gap;
                        }
                        if cut_short {
                            break;
                        }
                        self.next_at -= piece;
                        walked += piece;
                        from = *to;
                    }
                }
                if cut_short {
                    // The rest of the segment is skipped, and spacing restarts at its end: the
                    // next input point does not inherit an impossible debt. A segment that ends
                    // right at the cap keeps its carry-over instead.
                    self.next_at = step_len(&self.input(p, speed)).max(0.25);
                    self.gap = self.next_at;
                }
            }
        }
        if let Some(iv) = self.interval {
            let dt = p.time - a.time;
            if dt > 0.0 && dt.is_finite() {
                if dt > iv * MAX_AIRBRUSH_DABS_PER_SEGMENT as f64 {
                    // A stalled or hostile timestamp must not replay an arbitrarily long backlog.
                    self.time_acc = 0.0;
                    self.emit(p, speed, out);
                    self.last = Some(p);
                    self.last_speed = speed;
                    return;
                }
                self.time_acc += dt;
                let mut n = 0;
                while self.time_acc >= iv && n < MAX_AIRBRUSH_DABS_PER_SEGMENT {
                    self.time_acc -= iv;
                    let f = ((dt - self.time_acc) / dt).clamp(0.0, 1.0);
                    let sp = (self.last_speed as f64 + (f64::from(speed) - f64::from(self.last_speed)) * f) as f32;
                    self.emit(lerp_pt(&a, &p, f), sp, out);
                    n += 1;
                }
            }
        }
        self.before = Some([a.x, a.y]);
        self.last = Some(p);
        self.last_speed = speed;
    }

    pub fn finish(&mut self, out: &mut impl FnMut(StepInput)) {
        if let Some(f) = self.pending_first.take() {
            let speed = self.last_speed;
            self.emit(f, speed, out);
        }
    }
}

// ---------------------------------------------------------------------------
// Dynamics
// ---------------------------------------------------------------------------

/// The lowest altitude a tilt control counts from, and the ramp's span at a tilt dial of 0 and 1,
/// as shares of a quarter turn (ProCraft's `Tilt::reach`): at 0 a lean starts to count 25.8° above
/// the surface and reaches 0.5 at the most a pen leans; at 1 it counts from upright and reaches
/// 0.88.
const TILT_LOWEST: f32 = 0.28648;
const TILT_SPAN_LOW: f32 = 0.19099;
const TILT_SPAN_HIGH: f32 = 0.80901;

/// How far a pen leaning `lean` radians from upright has gone for a tilt control whose dial is
/// `theta` (0..1 of a quarter turn). Nothing while the pen stands up, then a ramp to the most a
/// pen leans: ProCraft's `Tilt::reach`, which every tilt control goes through.
pub fn tilt_reach(lean: f32, theta: f32) -> f32 {
    if !lean.is_finite() {
        return 0.0;
    }
    let altitude = (1.0 - lean / std::f32::consts::FRAC_PI_2).clamp(0.0, 1.0);
    let theta = if theta.is_finite() { theta.clamp(0.0, 1.0) } else { 0.0 };
    let span = TILT_SPAN_LOW + (TILT_SPAN_HIGH - TILT_SPAN_LOW) * theta;
    (1.0 - (altitude.max(TILT_LOWEST) - TILT_SPAN_LOW) / span).clamp(1.0 / 1024.0, 1.0)
}

/// Scalar control value in 0..1.
pub fn control_value(c: Control, fade_steps: u32, s: &StepInput) -> f32 {
    let p = &s.point;
    match c {
        Control::Off => 1.0,
        Control::Direction => s.direction.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU,
        Control::InitialDirection => s.initial_direction.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU,
        Control::Fade => 1.0 - (s.step as f32 / fade_steps.max(1) as f32).min(1.0),
        Control::DistanceFade => 1.0 - s.distance.clamp(0.0, 1.0),
        Control::PenPressure => p.pressure.clamp(0.0, 1.0),
        Control::PenPressureInverse => 1.0 - p.pressure.clamp(0.0, 1.0),
        Control::Speed => s.speed.clamp(0.0, 1.0),
        Control::PressureRelease => {
            if s.pressure_released {
                1.0
            } else {
                0.0
            }
        }
        Control::PenTilt => tilt_reach(p.tilt_x.hypot(p.tilt_y).to_radians(), s.tilt_angle),
        Control::StylusWheel => p.wheel.clamp(0.0, 1.0),
        Control::Rotation => (p.rotation.rem_euclid(360.0)) / 360.0,
    }
}

/// Material controls use tilt magnitude and normalized travel direction, as in the reference.
fn material_control_value(c: Control, fade_steps: u32, s: &StepInput) -> f32 {
    match c {
        Control::PenTilt => tilt_reach(s.point.tilt_x.hypot(s.point.tilt_y).to_radians(), s.tilt_angle),
        Control::Direction => s.direction.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU,
        Control::InitialDirection => s.initial_direction.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU,
        _ => control_value(c, fade_steps, s),
    }
}

/// A dynamic's control value passed through its own response curve ([`Dynamic::curve`]). Controls
/// with no 0..1 input (Off, the direction controls) read 1 and skip the curve.
pub fn dynamic_value(d: &Dynamic, s: &StepInput) -> f32 {
    let v = control_value(d.control, d.fade_steps, s);
    match d.control {
        Control::Off => v,
        _ => d.curve.eval(v),
    }
}

/// Angle contributed by a control, in degrees (counter-clockwise).
pub fn control_angle(c: Control, fade_steps: u32, s: &StepInput) -> f32 {
    let p = &s.point;
    match c {
        Control::Off => 0.0,
        Control::Fade => 360.0 * (s.step as f32 / fade_steps.max(1) as f32).min(1.0),
        Control::PenPressure => 360.0 * p.pressure.clamp(0.0, 1.0),
        Control::PenPressureInverse | Control::Speed | Control::PressureRelease | Control::DistanceFade => 360.0 * control_value(c, fade_steps, s),
        Control::PenTilt => {
            if p.tilt_x == 0.0 && p.tilt_y == 0.0 {
                0.0
            } else {
                (-p.tilt_y).atan2(p.tilt_x).to_degrees()
            }
        }
        Control::StylusWheel => 360.0 * p.wheel.clamp(0.0, 1.0),
        Control::Rotation => p.rotation,
        Control::InitialDirection => s.initial_direction.to_degrees(),
        Control::Direction => s.direction.to_degrees(),
    }
}

/// A 0..1 multiplier from a dynamic: control lerps from `minimum` to 1, jitter reduces randomly,
/// never below `minimum`.
fn scalar(d: &Dynamic, s: &StepInput, r: f32) -> f32 {
    if !d.is_active() {
        return 1.0;
    }
    let min = d.minimum.clamp(0.0, 1.0);
    let cv = dynamic_value(d, s);
    let controlled = if d.control == Control::Off { 1.0 } else { min + (1.0 - min) * cv };
    (controlled * (1.0 + d.jitter.clamp(0.0, 1.0) * (r * 2.0 - 1.0))).max(0.0)
}

fn rgb_to_hsv(c: [f32; 3]) -> [f32; 3] {
    let mx = c[0].max(c[1]).max(c[2]);
    let mn = c[0].min(c[1]).min(c[2]);
    let d = mx - mn;
    let h = if d <= 0.0 {
        0.0
    } else if mx == c[0] {
        ((c[1] - c[2]) / d).rem_euclid(6.0)
    } else if mx == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    } / 6.0;
    [h, if mx > 0.0 { d / mx } else { 0.0 }, mx]
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h6 = h.rem_euclid(1.0) * 6.0;
    let i = h6.floor();
    let f = h6 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match i as i32 {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// Colour Dynamics for one dab (or once per stroke, with `index = 0`).
pub fn dynamic_color(b: &BrushSettings, s: &StepInput, seed: u64, index: u64) -> [f32; 4] {
    let cd = &b.color_dynamics;
    let (fg, bg) = (b.color, b.background);
    let r = |st: u64| rand01(seed, index, st);
    let amount = |base: f32, control: Control, minimum: f32| {
        if control == Control::Off {
            base
        } else {
            let min = minimum.clamp(0.0, 1.0);
            base * (min + (1.0 - min) * control_value(control, 25, s))
        }
    };
    let t = amount(cd.fg_bg.jitter.clamp(0.0, 1.0), cd.fg_bg.control, 0.0) * r(stream::FG_BG);
    let rgb = [fg[0] + (bg[0] - fg[0]) * t, fg[1] + (bg[1] - fg[1]) * t, fg[2] + (bg[2] - fg[2]) * t];
    let [mut h, mut sat, mut v] = rgb_to_hsv(rgb);
    h += rand_signed(seed, index, stream::HUE) * amount(cd.hue_jitter.clamp(0.0, 1.0), cd.hue_control, cd.hue_minimum) * 0.5;
    sat = (sat + rand_signed(seed, index, stream::SAT) * amount(cd.saturation_jitter.clamp(0.0, 1.0), cd.saturation_control, cd.saturation_minimum))
        .clamp(0.0, 1.0);
    let pu = amount(cd.purity.clamp(-1.0, 1.0), cd.purity_control, cd.purity_minimum);
    sat = if pu >= 0.0 { sat + (1.0 - sat) * pu } else { sat * (1.0 + pu) };
    v = (v + rand_signed(seed, index, stream::BRIGHT) * amount(cd.brightness_jitter.clamp(0.0, 1.0), cd.brightness_control, cd.brightness_minimum))
        .clamp(0.0, 1.0);
    let o = hsv_to_rgb(h, sat, v);
    [o[0], o[1], o[2], fg[3]]
}

/// Base (pre-jitter) diameter at a step: size × size control (pressure etc.). Drives spacing.
pub fn base_diameter(b: &BrushSettings, s: &StepInput) -> f32 {
    let sd = &b.shape_dynamics;
    let mut f = 1.0;
    if sd.enabled && sd.size.control != Control::Off {
        let min = sd.size.minimum.clamp(0.0, 1.0);
        f = min + (1.0 - min) * dynamic_value(&sd.size, s);
    } else if b.pressure_size {
        f = s.point.pressure.clamp(0.0, 1.0);
    }
    b.size * f
}

/// ProCraft's `SPACING_FLOOR` and `SPACING_SPAN` are deliberately not reproduced: its extra
/// half-pixel gap (and the 1.226 round-tip factor of `ROUND_TIP_SHARE`) widen every pitch, and this
/// app keeps Photoshop's exact density — size 20 at spacing 25% stays 5 px, 21 dabs over 100 px.

fn resolved_flow(b: &BrushSettings, seed: u64, index: u64, s: &StepInput) -> f32 {
    let mut flow = b.flow;
    if b.transfer.enabled {
        flow *= scalar(&b.transfer.flow, s, rand01(seed, index, stream::FLOW));
    }
    if b.pressure_flow && !(b.transfer.enabled && b.transfer.flow.control != Control::Off) {
        flow *= s.point.pressure.clamp(0.0, 1.0);
    }
    if b.flow_algorithm_version == 2 { 0.12 + 0.88 * flow.clamp(0.0, 1.0) } else { flow.clamp(0.0, 1.0) }
}

/// Builds the primary dabs of a step (Shape Dynamics, Scattering, Transfer, Color, Texture depth).
#[derive(Clone, Debug)]
pub struct DabBuilder {
    pub brush: BrushSettings,
    pub seed: u64,
    next_index: u64,
}

impl DabBuilder {
    pub fn new(brush: &BrushSettings) -> Self {
        Self { brush: brush.clone(), seed: brush.seed, next_index: 0 }
    }

    fn controlled_input(&self, s: &StepInput) -> StepInput {
        let speed = (s.speed / (self.brush.size * 0.022).max(0.16)).clamp(0.0, 1.0);
        StepInput { speed: speed * speed * (3.0 - 2.0 * speed), distance: s.distance / (self.brush.size * self.brush.spacing.max(0.05) * 32.0).max(96.0), ..*s }
    }

    /// Distance to the next dab: ProCraft's rule, the spacing's share of the **stamp's own
    /// square** at that point — the size the dab is really drawn at, after pressure, speed, tilt
    /// and the tip's roundness — plus a half-pixel and a little more as the spacing grows
    /// (`StrokeBuilder::step_as` and `gap`). A stroke that thins as the pen presses light or
    /// hurries therefore keeps its overlap: what the spacing panel says is what the eye sees,
    /// however the speed changes. The size jitter and `b.size` alone are not used: the pitch took
    /// the stated size while the dabs shrank under it, which read as spacing following speed.
    pub fn step_len(&self, s: &StepInput) -> f64 {
        let s = &self.controlled_input(s);
        let b = &self.brush;
        let sd = &b.shape_dynamics;
        let s = &StepInput { tilt_angle: sd.tilt_angle, ..*s };
        let lean = s.point.tilt_x.hypot(s.point.tilt_y).clamp(0.0, 90.0);
        let reach = tilt_reach(lean.to_radians(), sd.tilt_angle);
        let diameter = base_diameter(b, s).max(0.0) * (1.0 + sd.tilt_size.clamp(0.0, 2.0) * reach);
        // The tip's shorter side is what the gap runs along when the stamp is flat (ProCraft's
        // `shorter`, its `stamp's square × roundness`). A round stamp (the usual) leaves it at the
        // diameter, and a stroke that thins as the pen presses light or hurries keeps its overlap.
        let shorter = diameter * b.roundness.clamp(0.01, 1.0);
        f64::from(b.spacing.max(0.01) * shorter).max(0.5)
    }

    fn diameter_at(&self, s: &StepInput, index: u64) -> f32 {
        // Size jitter is not gated by Shape Dynamics: the reference applies it to the dab size
        // regardless of the angle/roundness/stroke-jitter section switch.
        let jitter = self.brush.shape_dynamics.size.jitter.clamp(0.0, 1.0);
        base_diameter(&self.brush, s) * (1.0 + jitter * (rand01(self.seed, index, stream::SIZE) * 2.0 - 1.0))
    }

    fn hardness_at(&self, s: &StepInput, index: u64) -> f32 {
        let b = &self.brush;
        let hardness = (b.hardness * scalar(&b.hardness_dynamic, s, rand01(self.seed, index, stream::HARDNESS))).clamp(0.0, 1.0);
        if let Some(contour) = &b.contour {
            let base = if b.pigment.as_ref().is_some_and(|p| p.enabled && p.gaussian_mask) { 0.0 } else { hardness };
            contour.adjusted_hardness(base, s.point.pressure)
        } else {
            b.pigment.as_ref().map_or(hardness, |p| p.adjusted_hardness(hardness, s.point.pressure))
        }
    }

    pub fn build(&mut self, s: &StepInput, out: &mut Vec<Dab>) {
        let s = &self.controlled_input(s);
        let b = &self.brush;
        let seed = self.seed;
        let sd = &b.shape_dynamics;
        // The tilt dial is the brush's, so every tilt control starts where its panel says.
        let s = &StepInput { tilt_angle: sd.tilt_angle, ..*s };
        let sc = &b.scattering;
        let count = if sc.enabled {
            let n = sc.count.clamp(1, 16) as f32;
            let minimum = sc.minimum_count.unwrap_or(n * sc.count_jitter.minimum.clamp(0.0, 1.0)).clamp(1.0, n);
            let controlled =
                if sc.count_jitter.control == Control::Off { n } else { (minimum + (n - minimum) * dynamic_value(&sc.count_jitter, s)).round().max(1.0) };
            let jitter = 1.0 + rand_signed(seed, s.step, stream::COUNT) * sc.count_jitter.jitter.clamp(0.0, 1.0);
            ((controlled * jitter).round() as u32).clamp(1, 32)
        } else {
            1
        };
        let base_d = base_diameter(b, s);
        // A Size Fade that has run out ends the dab here: without this the radius floor (0.5 px)
        // keeps stamping dots along the whole stroke, and a long stroke pays for thousands of no-op
        // dabs (upstream #17312; this fork runs the fade as a distance fade, C3's `c2Fade`).
        if sd.enabled
            && matches!(sd.size.control, Control::Fade | Control::DistanceFade)
            && sd.size.minimum <= 0.0
            && base_d <= 0.0
        {
            return;
        }
        for _ in 0..count {
            let i = self.next_index;
            self.next_index += 1;
            let r = |st: u64| rand01(seed, i, st);
            // Shape. The lean grows the stamp by the tilt size, as far as the tilt dial's ramp has
            // gone (ProCraft's Tilt::reach, through `tilt_reach`).
            let lean = s.point.tilt_x.hypot(s.point.tilt_y).clamp(0.0, 90.0);
            let reach = tilt_reach(lean.to_radians(), sd.tilt_angle);
            let diameter = self.diameter_at(s, i) * (1.0 + sd.tilt_size.clamp(0.0, 2.0) * reach);
            let mut angle = b.angle;
            let mut roundness = b.roundness.clamp(0.01, 1.0);
            let (mut fx, mut fy) = (b.flip_x, b.flip_y);
            if sd.enabled {
                let angle_input = if b.c3_tip_math { StepInput { direction: -s.direction, initial_direction: -s.initial_direction, ..*s } } else { *s };
                let controlled_angle = match sd.angle.control {
                    Control::Off => 0.0,
                    Control::PenTilt if b.c3_tip_math => {
                        if s.point.tilt_x.hypot(s.point.tilt_y) > 1e-6 {
                            s.point.tilt_y.atan2(s.point.tilt_x).to_degrees().rem_euclid(360.0) - 180.0
                        } else {
                            0.0
                        }
                    }
                    Control::PenTilt => control_angle(sd.angle.control, sd.angle.fade_steps, &angle_input),
                    Control::Fade => control_angle(sd.angle.control, sd.angle.fade_steps, &angle_input),
                    _ => 360.0 * (sd.angle.minimum.clamp(0.0, 1.0) + (1.0 - sd.angle.minimum.clamp(0.0, 1.0)) * dynamic_value(&sd.angle, &angle_input)),
                };
                angle += controlled_angle + rand_signed(seed, i, stream::ANGLE) * sd.angle.jitter.clamp(0.0, 1.0) * 360.0;
                roundness = (roundness * scalar(&sd.roundness, s, r(stream::ROUNDNESS))).clamp(0.01, 1.0);
                if sd.flip_x_jitter && r(stream::FLIP_X) < 0.5 {
                    fx = !fx;
                }
                if sd.flip_y_jitter && r(stream::FLIP_Y) < 0.5 {
                    fy = !fy;
                }
            }
            // Follow Azimuth: the stamp turns to the direction the pen leans (ProCraft adds the
            // pen's azimuth to the tip angle).
            if sd.follow_azimuth && lean > 1e-3 {
                angle += s.point.tilt_y.atan2(s.point.tilt_x).to_degrees().rem_euclid(360.0);
            }
            // Tilt Scale and Brush Projection (Shape Dynamics).
            let (mut proj_angle, mut proj_scale) = (0.0, 1.0);
            if sd.enabled {
                let tilt = s.point.tilt_x.hypot(s.point.tilt_y).clamp(0.0, 90.0);
                if sd.size.control == Control::PenTilt && sd.tilt_scale > 0.0 {
                    let k = 1.0 - sd.tilt_scale.clamp(0.0, 2.0) * 0.5 * tilt / 90.0;
                    roundness = (roundness * k).clamp(0.01, 1.0);
                }
                if sd.brush_projection {
                    angle += s.point.rotation;
                    if tilt > 0.0 {
                        proj_angle = (-s.point.tilt_y).atan2(s.point.tilt_x);
                        proj_scale = tilt.to_radians().cos().max(0.05);
                    }
                }
            }
            // Reference keeps sub-pixel radii (max(0.0005, size/2)); the old 0.5 px floor left a
            // hard 1 px dot at the end of every tapered stroke.
            let radius = (diameter / 2.0).max(0.0005);
            // Scatter.
            let mut c = Point::new(s.point.x, s.point.y);
            if sd.enabled && sd.stroke_jitter.jitter > 0.0 {
                let j = sd.stroke_jitter.jitter.clamp(0.0, 10.0);
                let min = sd.stroke_jitter.minimum.clamp(0.0, 1.0);
                let weight = if sd.stroke_jitter.control == Control::Off { 1.0 } else { min + (1.0 - min) * dynamic_value(&sd.stroke_jitter, s) };
                let diameter = base_d.max(0.0);
                let amplitude = diameter * j * if j <= 0.1 { 0.5 } else { 1.0 } * weight;
                let wavelength = (diameter * 3.5 + amplitude * 2.0).max(12.0);
                let offset = (s.distance * (b.size * b.spacing.max(0.05) * 32.0).max(96.0) / wavelength * std::f32::consts::TAU).sin() * amplitude;
                c.x += f64::from(s.direction.sin() * offset);
                c.y += f64::from(s.direction.cos() * offset);
            }
            if sc.enabled && sc.scatter.jitter > 0.0 {
                // C3 `BrushScatterResolver`: Range is a percent of the diameter (100 % = one
                // radius); Range Jitter varies it, the Range control's minimum floors it. Each
                // axis draws from its own channel and copy index, as the reference does.
                let min = sc.scatter.minimum.clamp(0.0, 1.0);
                let cv = if sc.scatter.control == Control::Off { 1.0 } else { min + (1.0 - min) * dynamic_value(&sc.scatter, s) };
                let range_offset = 1.0 + crate::rng::c3_scatter_signed(seed, i, stream::SCATTER_RANGE_C3, 0) * sc.range_jitter.clamp(0.0, 1.0);
                let range_percent = f64::from(sc.scatter.jitter.clamp(0.0, 50.0)) * 100.0 * f64::from(cv) * f64::from(range_offset);
                let amt = (range_percent / 100.0 * f64::from(diameter) * 0.5).clamp(0.0, 25_000_000.0);
                let spacing = f64::from(sc.spacing_jitter.jitter.clamp(0.0, 1.0))
                    * if sc.spacing_jitter.control == Control::Off {
                        1.0
                    } else {
                        let min = f64::from(sc.spacing_jitter.minimum.clamp(0.0, 1.0));
                        min + (1.0 - min) * f64::from(dynamic_value(&sc.spacing_jitter, s))
                    };
                let (scale, variance) = (1.0 + spacing * 1.75, spacing * spacing);
                let offset = |primary: u64, spread: u64| {
                    amt * (f64::from(crate::rng::c3_scatter_signed(seed, i, primary, 0)) * scale
                        + f64::from(crate::rng::c3_scatter_signed(seed, i, spread, 0)) * variance)
                };
                let perpendicular = offset(stream::SCATTER_PERPENDICULAR, stream::SCATTER_PERPENDICULAR_SPACING);
                let parallel =
                    if sc.both_axes { offset(stream::SCATTER_PARALLEL, stream::SCATTER_PARALLEL_SPACING) } else { 0.0 };
                // The reference rotates by the travel direction: perpendicular is normal to it,
                // parallel along it.
                let angle = f64::from(s.direction);
                c.x += -angle.sin() * perpendicular + angle.cos() * parallel;
                c.y += angle.cos() * perpendicular + angle.sin() * parallel;
            }
            // Transfer.
            let tr = &b.transfer;
            let mut opacity = 1.0;
            if tr.enabled {
                opacity = scalar(&tr.opacity, s, r(stream::OPACITY));
            }
            let (wet, mix) = if tr.enabled {
                (scalar(&tr.wetness, s, r(stream::WET)).clamp(0.0, 1.0), scalar(&tr.mix, s, r(stream::MIX)).clamp(0.0, 1.0))
            } else {
                (1.0, 1.0)
            };
            if b.pressure_opacity && !(tr.enabled && tr.opacity.control != Control::Off) {
                opacity *= s.point.pressure.clamp(0.0, 1.0);
            }
            // Leaning fades the stamp by the square root of how far the tilt has gone.
            opacity *= 1.0 - sd.tilt_opacity.clamp(0.0, 1.0) * reach.sqrt();
            // Colour.
            let color = if b.color_dynamics.enabled && !b.erase { dynamic_color(b, s, seed, if b.color_dynamics.per_tip { i } else { 0 }) } else { b.color };
            // Texture depth (per tip).
            let tx = &b.texture;
            let depth = if tx.enabled && tx.each_tip {
                (tx.depth.clamp(0.0, 1.0) * scalar(&tx.depth_jitter, s, r(stream::DEPTH))).clamp(0.0, 1.0)
            } else {
                tx.depth.clamp(0.0, 1.0)
            };
            let mix_strength = crate::transport::pressure_value(
                b.mix_settings.mix_pressure_curve.as_ref(),
                crate::transport::effective_strength(b.mix_settings.enabled, b.mix_settings.strength),
                s.point.pressure,
                s.point.is_pen,
            ) * scalar(&b.mix_settings.strength_dynamic, s, r(27));
            // The Mixing section's per-dab strength (its Strength × Mixing Strength pressure curve)
            // is what the Mixer Brush mixes by: its deposit reads `Dab::mix`, so pressure shaped by
            // that curve reaches the mixer. Section off leaves the Transfer multiplier alone.
            let mix = if b.mix_settings.enabled { (mix * mix_strength).clamp(0.0, 1.0) } else { mix };
            out.push(Dab {
                pigment: b.pigment.as_ref().map(|p| p.resolve(s, [r(25), r(26)])).unwrap_or_default(),
                hardness: self.hardness_at(s, i),
                mix_strength,
                mix_length: b.mix_settings.length
                    * scalar(
                        &b.mix_settings.length_dynamic,
                        &StepInput {
                            point: StrokePoint {
                                pressure: if b.mix_settings.length_pressure_inverted { 1.0 - s.point.pressure } else { s.point.pressure },
                                ..s.point
                            },
                            ..*s
                        },
                        r(28),
                    ),
                blur_strength: crate::transport::pressure_value(
                    b.mix_settings.blur_pressure_curve.as_ref(),
                    b.mix_settings.blur_strength,
                    s.point.pressure,
                    s.point.is_pen,
                ) * scalar(
                    &b.mix_settings.blur_dynamic,
                    &StepInput {
                        point: StrokePoint {
                            pressure: if b.mix_settings.blur_pressure_inverted { 1.0 - s.point.pressure } else { s.point.pressure },
                            ..s.point
                        },
                        ..*s
                    },
                    r(29),
                ),
                // The Mixing section's three wet-paint knobs, each shaped by its own pressure
                // curve. Unticked a curve keeps the slider's flat value: the reference bell that
                // `pressure_value` falls back to would otherwise fade these knobs to zero at both
                // ends of a pen stroke, which is right for Strength but not for a percentage.
                mix_wet: mix_knob(b.mix_settings.wet_pressure_curve.as_ref(), b.mix_settings.wet, s),
                mix_flow: mix_knob(b.mix_settings.flow_pressure_curve.as_ref(), b.mix_settings.flow, s),
                mix_load: mix_knob(b.mix_settings.load_pressure_curve.as_ref(), b.mix_settings.load, s),
                center: c,
                radius,
                alpha: resolved_flow(b, seed, i, s),
                angle: angle.to_radians(),
                roundness,
                flip_x: fx,
                flip_y: fy,
                opacity: opacity.clamp(0.0, 1.0),
                color,
                depth,
                index: i,
                proj_angle,
                proj_scale,
                wet,
                mix,
                grain_density: b.grain.as_ref().map_or(0.0, |g| g.density.clamp(0.0, 1.0) * material_control_value(g.control, g.fade_steps, s)),
                wet_edge: b
                    .wet_edge
                    .as_ref()
                    .map_or(crate::material::ResolvedWet::default(), |w| w.resolve(material_control_value(w.control, w.fade_steps, s), 2.0 * radius)),
            });
        }
    }
}

/// One of the Mixing section's wet-paint knobs for this dab: with a curve attached the curve (and
/// the pen pressure feeding it) sets the value; unticked the slider's own percentage stands.
fn mix_knob(curve: Option<&crate::pigment_material::SignedCurve>, value: f32, s: &StepInput) -> f32 {
    match curve {
        Some(c) => crate::transport::pressure_value(Some(c), value, s.point.pressure, s.point.is_pen),
        None => value.clamp(0.0, 1.0),
    }
}

/// Builds Dual Brush dabs (the second tip: size, spacing, scatter, count, flip).
#[derive(Clone, Debug)]
pub struct DualBuilder {
    pub brush: BrushSettings,
    next_index: u64,
    full: Option<DabBuilder>,
}

impl DualBuilder {
    pub fn new(brush: &BrushSettings) -> Self {
        Self { brush: brush.clone(), next_index: 0, full: brush.dual_brush.resolved_brush(brush).as_ref().map(DabBuilder::new) }
    }
    pub fn step_len(&self, p: &StepInput) -> f64 {
        if let Some(full) = &self.full {
            return full.step_len(p);
        }
        let d = &self.brush.dual_brush;
        // The plain dual tip has no size dynamics (see `build`), so its pitch is its own size.
        f64::from(d.spacing.max(0.01) * d.size.max(1.0)).max(0.5)
    }
    pub fn build(&mut self, s: &StepInput, out: &mut Vec<Dab>) {
        if let Some(full) = &mut self.full {
            let start = out.len();
            full.build(s, out);
            if self.brush.dual_brush.flip {
                for dab in &mut out[start..] {
                    dab.flip_x = !dab.flip_x;
                }
            }
            return;
        }
        let d = &self.brush.dual_brush;
        let seed = self.brush.seed ^ 0xD0A1;
        for _ in 0..d.count.clamp(1, 16) {
            let i = self.next_index;
            self.next_index += 1;
            let radius = (d.size / 2.0).max(0.5);
            let amt = f64::from(d.scatter * radius);
            let (ox, oy) = (rand_signed(seed, i, stream::DUAL_X) as f64 * amt, rand_signed(seed, i, stream::DUAL_Y) as f64 * amt);
            let mut c = Point::new(s.point.x, s.point.y);
            if d.both_axes {
                c.x += ox;
                c.y += oy;
            } else {
                let (dx, dy) = (f64::from(s.direction.cos()), -f64::from(s.direction.sin()));
                c.x += -dy * ox;
                c.y += dx * ox;
            }
            let flip = d.flip && rand01(seed, i, stream::DUAL_FLIP) < 0.5;
            out.push(Dab {
                pigment: crate::pigment_material::ResolvedPigment::default(),
                hardness: (d.hardness * scalar(&d.hardness_dynamic, s, rand01(seed, i, stream::HARDNESS))).clamp(0.0, 1.0),
                mix_strength: 0.0,
                mix_length: 0.5,
                mix_wet: 1.0,
                mix_flow: 1.0,
                mix_load: 1.0,
                blur_strength: 0.0,
                center: c,
                radius,
                alpha: d.flow.clamp(0.0, 1.0),
                angle: d.angle.to_radians(),
                roundness: d.roundness.clamp(0.01, 1.0),
                flip_x: flip,
                flip_y: false,
                opacity: 1.0,
                color: [0.0, 0.0, 0.0, 1.0],
                depth: 1.0,
                index: i,
                proj_angle: 0.0,
                proj_scale: 1.0,
                wet: 1.0,
                mix: 1.0,
                grain_density: d.grain.as_ref().map_or(0.0, |g| g.density.clamp(0.0, 1.0) * material_control_value(g.control, g.fade_steps, s)),
                wet_edge: d
                    .wet_edge
                    .as_ref()
                    .map_or(crate::material::ResolvedWet::default(), |w| w.resolve(material_control_value(w.control, w.fade_steps, s), 2.0 * radius)),
            });
        }
    }
}

/// Apply Brush Pose to an input point.
pub fn apply_pose(b: &BrushSettings, mut p: StrokePoint) -> StrokePoint {
    let pose = &b.pose;
    if pose.enabled {
        if pose.override_tilt_x {
            p.tilt_x = pose.tilt_x;
        }
        if pose.override_tilt_y {
            p.tilt_y = pose.tilt_y;
        }
        if pose.override_rotation {
            p.rotation = pose.rotation;
        }
        if pose.override_pressure {
            p.pressure = pose.pressure;
        }
    }
    p
}

/// Incremental dab generation for a whole brush (primary and optional dual dabs).
#[derive(Clone, Debug)]
pub struct DabGenerator {
    smoother: Smoother,
    walker: PathWalker,
    dual_walker: Option<PathWalker>,
    dual_smoother: Option<Smoother>,
    motion: crate::motion::Motion,
    dual_motion: crate::motion::Motion,
    inertia: crate::motion::Inertia,
    dual_inertia: crate::motion::Inertia,
    builder: DabBuilder,
    dual: Option<DualBuilder>,
    scratch: Vec<StrokePoint>,
}

impl DabGenerator {
    /// Does airbrush Build-up need time while the pointer is held still?
    pub fn wants_time(&self) -> bool {
        self.walker.interval.is_some()
    }

    /// See [`Smoother::string`].
    pub fn smoothing_string(&self) -> Option<([f64; 2], [f64; 2])> {
        self.smoother.string()
    }

    pub fn new(brush: &BrushSettings, zoom: f32) -> Self {
        let brush = brush.bounded_for_render();
        let interval = None;
        let dual_on = brush.dual_brush.enabled;
        // Spacing is a distance rule: the dab pitch is the size times the spacing, at every speed.
        let mut walker = PathWalker::new(interval);
        // A small aliased tip whose dabs are at most a pixel apart steps pixel by pixel (#2139).
        if brush.aliased && brush.size * brush.spacing.max(0.01) <= 1.0 {
            walker = walker.pixel_grid(f64::from(crate::render::grid_center(0.0, 0.0, brush.size).0));
        }
        Self {
            smoother: Smoother::new(&brush.smoothing, zoom),
            walker,
            // The second tip's pitch is the same distance rule.
            dual_walker: dual_on.then(|| PathWalker::new(None)),
            dual_smoother: dual_on.then(|| {
                let secondary = brush.dual_brush.resolved_brush(&brush);
                Smoother::new(secondary.as_ref().map_or(&brush.smoothing, |b| &b.smoothing), zoom)
            }),
            motion: crate::motion::Motion::default(),
            dual_motion: crate::motion::Motion::default(),
            inertia: crate::motion::Inertia::default(),
            dual_inertia: crate::motion::Inertia::default(),
            builder: DabBuilder::new(&brush),
            dual: dual_on.then(|| DualBuilder::new(&brush)),
            scratch: Vec::new(),
        }
    }

    fn walk(&mut self, pts: &[StrokePoint], dabs: &mut Vec<Dab>) {
        for p in pts {
            let p = apply_pose(&self.builder.brush, *p);
            let b = &self.builder;
            let len = |q: &StepInput| b.step_len(q);
            let mut steps = Vec::new();
            self.walker.push(p, &len, &mut |s| steps.push(s));
            for s in &steps {
                self.builder.build(s, dabs);
            }
            let input = self.walker.input(p, self.walker.sensor_speed);
            let controlled = self.builder.controlled_input(&input);
            let diameter = base_diameter(&self.builder.brush, &controlled);
            let brush = &self.builder.brush;
            let control = control_value(brush.inertia.control, 25, &controlled);
            let branches = self.inertia.append(p, &brush.inertia, diameter, self.builder.step_len(&input) as f32, control);
            let mut fork = self.builder.clone();
            fork.seed ^= input.step.wrapping_mul(0x9E3779B97F4A7C15);
            fork.next_index = 0;
            for (point, direction, distance) in branches {
                fork.build(&StepInput { point, direction, distance, ..input }, dabs);
            }
        }
    }

    fn walk_dual(&mut self, pts: &[StrokePoint], dual: &mut Vec<Dab>) {
        for p in pts {
            let p = self.dual.as_ref().map_or(*p, |d| apply_pose(d.full.as_ref().map_or(&d.brush, |b| &b.brush), *p));
            if let (Some(w), Some(db)) = (self.dual_walker.as_mut(), self.dual.as_mut()) {
                let mut steps = Vec::new();
                let len = |q: &StepInput| db.step_len(q);
                w.push(p, &len, &mut |s| steps.push(s));
                for s in &steps {
                    db.build(s, dual);
                }
                if let Some(full) = &db.full {
                    let input = w.input(p, w.sensor_speed);
                    let controlled = full.controlled_input(&input);
                    let diameter = base_diameter(&full.brush, &controlled);
                    let control = control_value(full.brush.inertia.control, 25, &controlled);
                    let branches = self.dual_inertia.append(p, &full.brush.inertia, diameter, full.step_len(&input) as f32, control);
                    let mut fork = full.clone();
                    fork.seed ^= input.step.wrapping_mul(0xD1B54A32D192ED03);
                    fork.next_index = 0;
                    for (point, direction, distance) in branches {
                        fork.build(&StepInput { point, direction, distance, ..input }, dual);
                    }
                }
            }
        }
    }

    /// Feed input points; appends the new primary and dual dabs.
    pub fn push(&mut self, pts: &[StrokePoint], dabs: &mut Vec<Dab>, dual: &mut Vec<Dab>) {
        let mut sm = std::mem::take(&mut self.scratch);
        sm.clear();
        for p in pts {
            let brush = &self.builder.brush;
            let point = self.motion.resolve(*p, &brush.motion, brush.size);
            self.smoother.push(point, &mut sm);
        }
        self.walk(&sm, dabs);
        self.scratch = sm;
        if let Some(smoother) = &mut self.dual_smoother {
            let mut secondary = Vec::new();
            let brush = self.dual.as_ref().map(|d| d.full.as_ref().map_or(&d.brush, |b| &b.brush));
            for p in pts {
                let point = brush.map_or(*p, |b| self.dual_motion.resolve(*p, &b.motion, b.size));
                smoother.push(point, &mut secondary);
            }
            self.walk_dual(&secondary, dual);
        }
    }

    /// End of stroke (smoothing catch-up, a lone first point, and the path's end).
    pub fn finish(&mut self, dabs: &mut Vec<Dab>, dual: &mut Vec<Dab>) {
        let mut sm = Vec::new();
        self.smoother.finish(&mut sm);
        self.walk(&sm, dabs);
        if let Some(smoother) = &mut self.dual_smoother {
            let mut secondary = Vec::new();
            smoother.finish(&mut secondary);
            self.walk_dual(&secondary, dual);
        }
        let mut steps = Vec::new();
        self.walker.finish(&mut |s| steps.push(s));
        for s in &steps {
            self.builder.build(s, dabs);
        }
        if let (Some(w), Some(db)) = (self.dual_walker.as_mut(), self.dual.as_mut()) {
            let mut steps = Vec::new();
            w.finish(&mut |s| steps.push(s));
            for s in &steps {
                db.build(s, dual);
            }
        }
    }
}

#[cfg(test)]
mod dual_brush_tests {
    use super::*;

    #[test]
    fn dual_brush_flow_is_applied_to_each_secondary_dab() {
        let brush = BrushSettings { dual_brush: crate::DualBrush { enabled: true, flow: 0.35, ..Default::default() }, ..Default::default() };
        let mut generator = DabGenerator::new(&brush, 1.0);
        let mut primary = Vec::new();
        let mut dual = Vec::new();
        generator.push(&[StrokePoint::new(10.0, 10.0, 1.0)], &mut primary, &mut dual);
        generator.finish(&mut primary, &mut dual);
        assert!(!dual.is_empty());
        assert!(dual.iter().all(|dab| (dab.alpha - 0.35).abs() < 1e-6));
    }

    #[test]
    fn the_end_taper_fades_the_pressure_over_the_last_stretch_and_nothing_else() {
        // ProCraft's classic pen taper (end 0.2 of CLASSIC_TAPER_SPAN, size 0.8): the stroke's last
        // 102.4 canvas pixels fade the pen's pressure to 20 %, the rest of the stroke keeps its own.
        let brush = BrushSettings::default();
        let mut pts: Vec<StrokePoint> = (0..=40).map(|i| StrokePoint::new(f64::from(i) * 20.0, 10.0, 1.0)).collect();
        let before = pts.clone();
        taper_end(&brush, &mut pts);
        assert!(pts[..35].iter().all(|p| (p.pressure - 1.0).abs() < 1e-6), "a stroke shorter than the taper is untouched");
        assert!((pts[40].pressure - 0.2).abs() < 1e-5, "the lift fades to the taper's 20 %: {}", pts[40].pressure);
        // Only pressure: everything else on the point stays as the pen reported it.
        assert!(pts.iter().zip(&before).all(|(a, b)| (a.x, a.y, a.time, a.is_pen) == (b.x, b.y, b.time, b.is_pen)));
        // 600 px: the taper is its own 102.4 px, so the point 102 px before the end keeps its own.
        let mut long: Vec<StrokePoint> = (0..=60).map(|i| StrokePoint::new(f64::from(i) * 10.0, 10.0, 1.0)).collect();
        taper_end(&brush, &mut long);
        let at = |x: f64| long.iter().find(|p| p.x == x).unwrap().pressure;
        assert!((at(600.0) - 0.2).abs() < 1e-5);
        assert!((at(490.0) - 1.0).abs() < 1e-5, "before the taper's 102 px the pressure is the pen's own: {}", at(490.0));
        assert!(at(550.0) > 0.5 && at(550.0) < 0.9, "the fade is gradual: {}", at(550.0));
        // A tap keeps its whole pressure (ProCraft's `length <= 0`), and a brush with the taper off
        // is left alone.
        let mut tap = vec![StrokePoint::new(10.0, 10.0, 0.6); 3];
        taper_end(&brush, &mut tap);
        assert!(tap.iter().all(|p| (p.pressure - 0.6).abs() < 1e-6));
        let off = BrushSettings { taper: crate::brush::Taper::NONE, ..brush };
        let mut pts = before.clone();
        taper_end(&off, &mut pts);
        assert_eq!(pts, before);
    }
}

#[cfg(test)]
mod c3_full_secondary_tests {
    use super::*;
    #[test]
    fn c3_count_minimum_stays_absolute_when_base_count_changes() {
        let mut brush = BrushSettings {
            scattering: crate::Scattering {
                enabled: true,
                count: 6,
                minimum_count: Some(3.0),
                count_jitter: crate::Dynamic { control: Control::PenPressure, ..Default::default() },
                ..Default::default()
            },
            ..Default::default()
        };
        for count in [6, 12] {
            brush.scattering.count = count;
            let mut builder = DabBuilder::new(&brush);
            let mut dabs = Vec::new();
            builder.build(
                &StepInput {
                    point: StrokePoint::new(0., 0., 0.),
                    direction: 0.,
                    initial_direction: 0.,
                    step: 0,
                    speed: 0.,
                    pressure_released: false,
                    distance: 0.,
                    tilt_angle: 0.,
                },
                &mut dabs,
            );
            assert_eq!(dabs.len(), 3);
        }
    }
    #[test]
    fn full_secondary_uses_its_own_motion_and_resize_ratio() {
        let secondary = BrushSettings {
            size: 12.0,
            motion: crate::motion::MotionSettings { enabled: true, guide_mode: crate::motion::GuideMode::Anchor, anchor_point_x: 1.0, ..Default::default() },
            ..Default::default()
        };
        let mut b = BrushSettings {
            size: 20.0,
            dual_brush: crate::DualBrush { enabled: true, full_parameters: Some(Box::new(secondary)), ..Default::default() },
            ..Default::default()
        };
        let mut generator = DabGenerator::new(&b, 1.0);
        let (mut main, mut dual) = (Vec::new(), Vec::new());
        generator.push(&[StrokePoint::new(50., 50., 1.)], &mut main, &mut dual);
        generator.finish(&mut main, &mut dual);
        assert_eq!(main[0].center.x, 50.);
        assert_eq!(dual[0].center.x, 44.);
        b.resize_with_dual_brush(40.0);
        assert_eq!(b.dual_brush.full_parameters.as_ref().unwrap().size, 24.0);
    }
    #[test]
    fn color_stroke_mode_freezes_randomness_but_not_live_pressure() {
        let b = BrushSettings {
            color: [1., 0., 0., 0.4],
            color_dynamics: crate::ColorDynamics { enabled: true, per_tip: false, purity: -1., purity_control: Control::PenPressure, ..Default::default() },
            ..Default::default()
        };
        let mut builder = DabBuilder::new(&b);
        let mut d = Vec::new();
        let base =
            StepInput { point: StrokePoint::new(0., 0., 0.), direction: 0., initial_direction: 0., step: 0, speed: 0., pressure_released: false, distance: 0., tilt_angle: 0.0 };
        builder.build(&base, &mut d);
        builder.build(&StepInput { point: StrokePoint::new(1., 0., 1.), step: 1, ..base }, &mut d);
        assert_eq!(d[0].color, [1., 0., 0., 0.4]);
        assert_eq!(d[1].color, [1., 1., 1., 0.4]);
    }
    #[test]
    fn the_wet_flow_and_load_knobs_are_flat_until_their_pressure_curve_is_ticked() {
        // Ticked: the curve drives the knob, so a light and a full dab differ.
        let ramp = || crate::pigment_material::SignedCurve::from_legacy([[0.0, 0.0], [0.5, 0.5], [0.75, 0.8], [1.0, 0.8], [1.0, 0.8], [1.0, 0.8], [1.0, 0.8]]);
        let mut settings = crate::transport::BrushMixSettings {
            enabled: true,
            strength: 0.6,
            wet: 1.0,
            wet_pressure_curve: Some(ramp()),
            flow: 1.0,
            flow_pressure_curve: Some(ramp()),
            load: 1.0,
            load_pressure_curve: Some(ramp()),
            ..Default::default()
        };
        let brush = BrushSettings { mix_settings: settings.clone(), ..Default::default() };
        let mut builder = DabBuilder::new(&brush);
        let base =
            StepInput { point: StrokePoint::new(0., 0., 0.2), direction: 0., initial_direction: 0., step: 0, speed: 0., pressure_released: false, distance: 0., tilt_angle: 0.0 };
        let mut d = Vec::new();
        builder.build(&base, &mut d);
        builder.build(&StepInput { point: StrokePoint::new(1., 0., 1.), step: 1, ..base }, &mut d);
        for (name, light, full) in [("wet", d[0].mix_wet, d[1].mix_wet), ("flow", d[0].mix_flow, d[1].mix_flow), ("load", d[0].mix_load, d[1].mix_load)] {
            assert!(full > light + 0.1, "{name}: the curve follows pressure ({light} at 0.2, {full} at 1.0)");
        }
        // Unticked: the slider's percentage stands at every pressure, it does not fall into the
        // reference bell (which reads zero at both ends of a stroke).
        settings.wet_pressure_curve = None;
        settings.flow_pressure_curve = None;
        settings.load_pressure_curve = None;
        settings.wet = 0.8;
        settings.flow = 0.7;
        settings.load = 0.4;
        let brush = BrushSettings { mix_settings: settings, ..Default::default() };
        let mut builder = DabBuilder::new(&brush);
        let mut d = Vec::new();
        builder.build(&base, &mut d);
        builder.build(&StepInput { point: StrokePoint::new(1., 0., 1.), step: 1, ..base }, &mut d);
        for dab in &d {
            assert_eq!((dab.mix_wet, dab.mix_flow, dab.mix_load), (0.8, 0.7, 0.4));
        }
    }
}

#[cfg(test)]
mod walker_budget_tests {
    use super::*;

    #[test]
    fn one_far_segment_emits_a_bounded_number_of_steps() {
        let steps = std::cell::Cell::new(0usize);
        let mut count = |_: StepInput| steps.set(steps.get() + 1);
        let mut walker = PathWalker::new(None);
        walker.push(StrokePoint::new(0.0, 0.0, 1.0), &|_: &StepInput| 1.0, &mut count);
        // At a quarter pixel, a billion-pixel segment is four billion steps.
        walker.push(StrokePoint::new(1.0e9, 0.0, 1.0), &|_: &StepInput| 0.25, &mut count);
        assert!(steps.get() <= MAX_DISTANCE_STEPS_PER_SEGMENT + 1, "{}", steps.get());
        // Spacing carries on from the end of the cut segment.
        let before = steps.get();
        walker.push(StrokePoint::new(1.0e9 + 10.0, 0.0, 1.0), &|_: &StepInput| 1.0, &mut count);
        assert!(steps.get() > before && steps.get() - before <= 11, "{} more steps", steps.get() - before);
    }

    #[test]
    fn a_stroke_of_many_far_segments_stops_at_the_total_cap() {
        let steps = std::cell::Cell::new(0u64);
        let mut count = |_: StepInput| steps.set(steps.get() + 1);
        let mut walker = PathWalker::new(None);
        let quarter = |_: &StepInput| 0.25;
        walker.push(StrokePoint::new(0.0, 0.0, 1.0), &quarter, &mut count);
        for i in 1..=8 {
            walker.push(StrokePoint::new(1.0e9 * f64::from(i), 0.0, 1.0), &quarter, &mut count);
        }
        assert!(steps.get() <= MAX_STEPS_PER_STROKE, "{}", steps.get());
    }

    #[test]
    fn a_zero_size_fade_ends_the_dabs() {
        let mut brush = BrushSettings { size: 30.0, spacing: 1.5, seed: 17312, ..BrushSettings::default() };
        brush.shape_dynamics.enabled = true;
        brush.shape_dynamics.size = Dynamic { control: Control::Fade, fade_steps: 10, minimum: 0.0, ..Dynamic::default() };
        // This fork reads the fade as a distance fade (C3's), which runs out at 32 × size ×
        // spacing ≈ 1440 px on this brush; the stroke goes on well past it.
        let mut generator = DabGenerator::new(&brush, 1.0);
        let (mut dabs, mut dual) = (Vec::new(), Vec::new());
        for x in (100..=2500).step_by(20) {
            generator.push(&[StrokePoint::new(f64::from(x), 100.0, 1.0)], &mut dabs, &mut dual);
        }
        generator.finish(&mut dabs, &mut dual);
        // Without the guard the 0.5 px floor keeps stamping dots to the end of the input.
        let last = dabs.last().expect("the stroke paints before the fade ends");
        assert!(last.center.x < 1560.0, "last dab at {} ({} dabs)", last.center.x, dabs.len());
        assert!(dabs.len() <= 300, "{}", dabs.len());
    }
}
