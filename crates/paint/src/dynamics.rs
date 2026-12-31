//! From input points to dabs: smoothing, brush pose, path walking (spacing, airbrush build-up) and
//! the per-dab dynamics (shape, scattering, transfer, colour, texture depth).
//!
//! Everything is incremental (feed points in any chunking, get the same dabs) and deterministic:
//! jitter comes from [`crate::rng`] keyed by the stroke seed and the step/dab index.

use photocraft_geom::Point;

use crate::brush::{BrushSettings, Control, Dynamic, Smoothing};
use crate::material::{ResolvedWet, WetEdgeSettings, WetTranslucencyControl};
use crate::rng::{rand_signed, rand01, stream};
use crate::{Dab, StrokePoint};

/// Maximum pulled-string length at 100 % smoothing, in screen pixels.
pub const MAX_STRING_PX: f64 = 100.0;

/// Longest pixel-grid segment (in pixels) before falling back to distance spacing.
const MAX_GRID_STEPS: f64 = 1e7;

/// The path between two input points bends along a centripetal Catmull–Rom stretch (ProCraft's
/// `walk_curve`), walked in chords of at most `CURVE_STEP` pixels. This is what makes a stroke
/// whose points are far apart — a fast stroke, a sparse tablet — read as a curve instead of a
/// polyline of straight chords.
const CURVE_STEP: f64 = 4.0;
const MOST_CURVE_PIECES: usize = 64;

/// Maximum airbrush catch-up dabs for one input segment.
const MAX_AIRBRUSH_DABS_PER_SEGMENT: usize = 512;

/// The dab centre of the pixel-grid cell holding `v` (see [`PathWalker::pixel_grid`]): the
/// pixel's centre for `offset` 0.5, the nearest pixel corner for 0. A value within rounding
/// noise of a cell boundary counts as on it, so a line lands on the same pixels both ways.
fn grid_cell(v: f64, offset: f64) -> f64 {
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

/// The stretch from `a` to `p` walked along the centripetal Catmull–Rom curve (`walk_curve`), bent
/// by the point `before` that ran in to `a`: `a` first, then pieces of at most `CURVE_STEP`
/// pixels, the last one `p` itself. Pressure, tilt, rotation and wheel change evenly along each
/// piece (`lerp_pt`). A stretch short enough to be one piece is the chord itself, so nothing
/// changes for dense input.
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

/// Pose (pressure, tilt, rotation, wheel) at fraction `f` from `a` towards `b`. `x`/`y` are
/// copied from `a` and the caller places the point; barrel rotation takes the shorter way round.
fn lerp_pose(a: &StrokePoint, b: &StrokePoint, f: f64) -> StrokePoint {
    let ff = f as f32;
    let dr = (b.rotation - a.rotation + 540.0).rem_euclid(360.0) - 180.0;
    StrokePoint {
        is_pen: a.is_pen || b.is_pen,
        x: a.x,
        y: a.y,
        pressure: a.pressure + (b.pressure - a.pressure) * ff,
        tilt_x: a.tilt_x + (b.tilt_x - a.tilt_x) * ff,
        tilt_y: a.tilt_y + (b.tilt_y - a.tilt_y) * ff,
        rotation: (a.rotation + dr * ff).rem_euclid(360.0),
        wheel: a.wheel + (b.wheel - a.wheel) * ff,
        time: b.time,
    }
}

/// Incremental pulled-string stroke control.
///
/// The string only decides *where* the lagging brush is. Its pose (pressure, tilt, rotation,
/// wheel) is read back from the input samples recorded at that place on the pen's path, so every
/// pen sample keeps its own pressure-driven stroke parameters and the lag is a pure delay. Blending
/// the previous emitted pose towards the newest pointer pose instead smeared pressure changes
/// across the whole string length (a light-pressure stretch painted with heavier parameters
/// until the trailing brush caught up).
#[derive(Clone, Debug)]
pub struct Smoother {
    cfg: Smoothing,
    zoom: f64,
    pos: Option<StrokePoint>,
    last_input: Option<StrokePoint>,
    /// Input samples of the current stroke for reading the recorded pose back; the segment
    /// `cursor_segment` at `cursor_t` is where the last emitted point lay on it.
    trail: Vec<StrokePoint>,
    cursor_segment: usize,
    cursor_t: f64,
}

impl Smoother {
    /// `zoom` is the view zoom (only used with `adjust_for_zoom`).
    pub fn new(cfg: &Smoothing, zoom: f32) -> Self {
        Self {
            cfg: cfg.clone(),
            zoom: f64::from(zoom.max(0.01)),
            pos: None,
            last_input: None,
            trail: Vec::new(),
            cursor_segment: 0,
            cursor_t: 0.0,
        }
    }

    fn active(&self) -> bool {
        self.cfg.enabled && self.cfg.pulled_string && self.cfg.amount > 0.0
    }

    /// The input sample recorded on the trail nearest to `(x, y)`, searching forward from the
    /// cursor. Returns the pose there and the cursor's new place on the trail.
    fn pose_on_trail(&self, x: f64, y: f64) -> (StrokePoint, usize, f64) {
        let last_segment = self.trail.len().saturating_sub(2);
        let first = self.cursor_segment.min(last_segment);
        let mut best: Option<(f64, usize, f64)> = None;
        for i in first..=last_segment {
            let (a, b) = (&self.trail[i], &self.trail[i + 1]);
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            let len2 = dx * dx + dy * dy;
            let mut t = if len2 > 1e-18 { ((x - a.x) * dx + (y - a.y) * dy) / len2 } else { 0.0 };
            if i == first {
                t = t.max(self.cursor_t);
            }
            let t = t.clamp(0.0, 1.0);
            let (px, py) = (a.x + dx * t, a.y + dy * t);
            let d2 = (x - px).powi(2) + (y - py).powi(2);
            if best.is_none_or(|(best_d2, _, _)| d2 < best_d2) {
                best = Some((d2, i, t));
            }
        }
        let (_, segment, t) = best.expect("the trail has a segment once the brush has moved");
        (lerp_pose(&self.trail[segment], &self.trail[segment + 1], t), segment, t)
    }

    /// Feed one input point; returns the brush positions to paint through.
    pub fn push(&mut self, p: StrokePoint, out: &mut Vec<StrokePoint>) {
        self.last_input = Some(p);
        if !self.active() {
            out.push(p);
            return;
        }
        let Some(pos) = self.pos else {
            self.trail.clear();
            self.trail.push(p);
            self.cursor_segment = 0;
            self.cursor_t = 0.0;
            self.pos = Some(p);
            out.push(p);
            return;
        };
        self.trail.push(p);
        let amount = f64::from(self.cfg.amount.clamp(0.0, 1.0));
        let mut len = amount * MAX_STRING_PX;
        if self.cfg.adjust_for_zoom {
            len /= self.zoom;
        }
        let (dx, dy) = (p.x - pos.x, p.y - pos.y);
        let d = (dx * dx + dy * dy).sqrt();
        if d > len {
            let f = (d - len) / d;
            let (nx, ny) = (pos.x + dx * f, pos.y + dy * f);
            let (mut pose, segment, t) = self.pose_on_trail(nx, ny);
            pose.x = nx;
            pose.y = ny;
            pose.is_pen = pos.is_pen || p.is_pen;
            pose.time = p.time;
            self.cursor_segment = segment;
            self.cursor_t = t;
            self.pos = Some(pose);
            out.push(pose);
            if self.cursor_segment >= 256 {
                self.trail.drain(..self.cursor_segment);
                self.cursor_segment = 0;
            }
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
    sensor_speed: f32,
    sensor_distance: f32,
    /// The point the path ran through before `last`: the bend of the curve between `last` and the
    /// point coming in (see [`curve_pieces`]).
    before: Option<[f64; 2]>,
    release_reference: f32,
    pressure_released: bool,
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
            sensor_distance: 0.0,
            before: None,
            // C3 BrushStrokeDynamics: the latch starts unarmed at 0, so a stroke that begins at a
            // lighter pressure is not treated as "released" until the pressure actually drops.
            release_reference: 0.0,
            pressure_released: false,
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
    fn grid_steps(&mut self, a: &StrokePoint, p: &StrokePoint, offset: f64, out: &mut impl FnMut(StepInput)) -> bool {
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
            self.emit(q, out);
        }
        true
    }

    fn input(&self, point: StrokePoint) -> StepInput {
        StepInput {
            point,
            direction: self.dir,
            initial_direction: self.initial_dir.unwrap_or(self.dir),
            step: self.step,
            speed: self.sensor_speed,
            pressure_released: self.pressure_released,
            distance: self.sensor_distance,
        }
    }

    fn emit(&mut self, point: StrokePoint, out: &mut impl FnMut(StepInput)) {
        if let Some(previous) = self.sensor_point {
            let distance = (point.x - previous.x).hypot(point.y - previous.y);
            self.sensor_distance += distance as f32;
            let elapsed = (point.time - previous.time).max(0.1);
            let speed = (distance / elapsed) as f32;
            if speed.is_finite() {
                self.sensor_speed += (speed - self.sensor_speed) * 0.35;
            }
        }
        self.sensor_point = Some(point);
        if point.pressure < self.release_reference - 0.002 {
            self.pressure_released = true;
            self.release_reference = point.pressure;
        } else if point.pressure > self.release_reference + 0.002 {
            self.pressure_released = false;
            self.release_reference = point.pressure;
        }
        let s = self.input(point);
        self.step += 1;
        out(s);
    }

    pub fn push(&mut self, p: StrokePoint, step_len: &impl Fn(&StepInput) -> f64, out: &mut impl FnMut(StepInput)) {
        let Some(a) = self.last else {
            self.last = Some(p);
            self.pending_first = Some(p);
            self.next_at = step_len(&self.input(p));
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
            self.emit(f, out);
        }
        if len > 1e-9 {
            // The dab step follows the dab's own size (`step_len`), never the stroke's time: a
            // slow stroke and a fast one lay the same dabs over the same distance. The stretch is
            // walked along the curve through the input points (see [`curve_pieces`]), so a stroke
            // whose points came far apart bends through them instead of turning at each one.
            if !self.grid.is_some_and(|g| self.grid_steps(&a, &p, g, out)) {
                let pieces = curve_pieces(self.before, &a, &p);
                let mut from = a;
                for to in pieces.iter().skip(1) {
                    let (pdx, pdy) = (to.x - from.x, to.y - from.y);
                    let piece = (pdx * pdx + pdy * pdy).sqrt();
                    if piece > 1e-9 {
                        self.dir = (-pdy).atan2(pdx) as f32;
                        while self.next_at <= piece + 1e-9 {
                            let q = lerp_pt(&from, to, (self.next_at / piece).min(1.0));
                            self.emit(q, out);
                            self.next_at += step_len(&self.input(q)).max(0.25);
                        }
                        self.next_at -= piece;
                        from = *to;
                    }
                }
            }
        }
        if let Some(iv) = self.interval {
            let dt = p.time - a.time;
            if dt > 0.0 && dt.is_finite() {
                if dt > iv * MAX_AIRBRUSH_DABS_PER_SEGMENT as f64 {
                    // A stalled or hostile timestamp must not replay an arbitrarily long backlog.
                    self.time_acc = 0.0;
                    self.emit(p, out);
                    self.before = Some([a.x, a.y]);
                    self.last = Some(p);
                    return;
                }
                self.time_acc += dt;
                let mut n = 0;
                while self.time_acc >= iv && n < MAX_AIRBRUSH_DABS_PER_SEGMENT {
                    self.time_acc -= iv;
                    let f = ((dt - self.time_acc) / dt).clamp(0.0, 1.0);
                    self.emit(lerp_pt(&a, &p, f), out);
                    n += 1;
                }
            }
        }
        self.before = Some([a.x, a.y]);
        self.last = Some(p);
    }

    /// Emit a lone first point now, with the default direction (0), instead of waiting for a second
    /// point: a live preview shows the dab on press immediately.
    pub fn flush_first(&mut self, out: &mut impl FnMut(StepInput)) {
        if let Some(f) = self.pending_first.take() {
            self.emit(f, out);
        }
    }

    pub fn finish(&mut self, out: &mut impl FnMut(StepInput)) {
        if let Some(f) = self.pending_first.take() {
            self.emit(f, out);
        }
    }
}

// ---------------------------------------------------------------------------
// Dynamics
// ---------------------------------------------------------------------------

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
        Control::PenTilt => (p.tilt_x.hypot(p.tilt_y) / 90.0).clamp(0.0, 1.0),
        Control::StylusWheel => p.wheel.clamp(0.0, 1.0),
        Control::Rotation => (p.rotation.rem_euclid(360.0)) / 360.0,
    }
}

/// Material controls use tilt magnitude and normalized travel direction, as in the reference.
fn material_control_value(c: Control, fade_steps: u32, s: &StepInput) -> f32 {
    match c {
        Control::PenTilt => (s.point.tilt_x.hypot(s.point.tilt_y) / 90.0).clamp(0.0, 1.0),
        Control::Direction => s.direction.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU,
        Control::InitialDirection => s.initial_direction.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU,
        _ => control_value(c, fade_steps, s),
    }
}

/// A dynamic's control value passed through its own response curve ([`Dynamic::curve`]). Off
/// reads 1 and skips the curve; every 0..1 control (direction controls included) is shaped by it.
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
///
/// Shape Dynamics' Size control is the brush's own answer to "what thins this stroke": when a
/// preset says Pen Pressure, the pen's pressure drives the diameter — the options bar's 压感
/// button is a shortcut for the same thing, not a permission slip. (The buttons are hidden in
/// this build, so a gate on `pressure_size` left every pressure brush painting one width.)
/// Once Shape Dynamics is enabled its Size control is authoritative, including Off: the legacy
/// `pressure_size` shortcut only applies to brushes with no Shape Dynamics at all, so a stale
/// `true` (the old engine default, or an imported brush) can never keep driving the diameter
/// after the user sets the control to Off.
/// Its other controls (Fade, Tilt, Wheel, Rotation) shape the diameter whether or not the button
/// is on, and the button alone still works for brushes with no Size control.
pub fn base_diameter(b: &BrushSettings, s: &StepInput) -> f32 {
    let sd = &b.shape_dynamics;
    let mut f = 1.0;
    if sd.enabled {
        if sd.size.control != Control::Off {
            let min = sd.size.minimum.clamp(0.0, 1.0);
            f = min + (1.0 - min) * dynamic_value(&sd.size, s);
        }
    } else if b.pressure_size {
        f = s.point.pressure.clamp(0.0, 1.0);
    }
    b.size * f
}

fn resolved_flow(b: &BrushSettings, seed: u64, index: u64, s: &StepInput) -> f32 {
    let mut flow = b.flow;
    if b.transfer.enabled {
        flow *= scalar(&b.transfer.flow, s, rand01(seed, index, stream::FLOW));
    }
    // Once Transfer is enabled its Flow control is authoritative; the legacy `pressure_flow`
    // shortcut is only for brushes with no Transfer section at all.
    if !b.transfer.enabled && b.pressure_flow {
        flow *= s.point.pressure.clamp(0.0, 1.0);
    }
    if b.flow_algorithm_version == 2 { 0.12 + 0.88 * flow.clamp(0.0, 1.0) } else { flow.clamp(0.0, 1.0) }
}

/// Maps an internal-translucency control source to 0..=1 solidity (1 = fully opaque).
fn wet_translucency_solid(w: &WetEdgeSettings, s: &StepInput, dwell_level: f32) -> f32 {
    match w.internal_translucency_control {
        WetTranslucencyControl::Off => 1.0,
        WetTranslucencyControl::PenPressure => {
            let p = s.point.pressure;
            if p.is_finite() { p.clamp(0.0, 1.0) } else { 1.0 }
        }
        WetTranslucencyControl::Dwell => {
            if dwell_level.is_finite() { dwell_level.clamp(0.05, 1.0) } else { 1.0 }
        }
        WetTranslucencyControl::Direction => {
            let d = s.direction;
            if d.is_finite() {
                let tau = std::f32::consts::TAU;
                (d.rem_euclid(tau) / tau).clamp(0.0, 1.0)
            } else {
                0.0
            }
        }
        WetTranslucencyControl::PenTilt => {
            let (tx, ty) = (s.point.tilt_x, s.point.tilt_y);
            if tx.is_finite() && ty.is_finite() {
                (1.0 - (tx.hypot(ty) / 90.0).clamp(0.0, 1.0)).clamp(0.0, 1.0)
            } else {
                1.0
            }
        }
        WetTranslucencyControl::Rotation => {
            let r = s.point.rotation;
            if r.is_finite() { (r.rem_euclid(360.0) / 360.0).clamp(0.0, 1.0) } else { 0.0 }
        }
    }
}

/// Dwell ("慢/停更实、快更淡") level in 0.05..=1.0. This is a speed response over time rather
/// than airbrush dab refunding: the walker's interval stays None, so holding still adds no dabs.
fn update_dwell_level(level: &mut f32, last_time: &mut Option<f64>, size: f32, spacing: f32, s: &StepInput) -> f32 {
    let spacing_px = (size * spacing.max(0.05) * 0.3).max(1.0);
    let speed = if s.speed.is_finite() { s.speed.max(0.0) } else { 0.0 };
    let speed_ratio = speed * (1000.0 / 60.0) / spacing_px;
    let target = (1.0 / (1.0 + speed_ratio * speed_ratio)).max(0.05);
    let time = s.point.time;
    let dt_ms = match *last_time {
        Some(prev) if time.is_finite() && prev.is_finite() => (time - prev).clamp(0.0, 100.0),
        _ => 1000.0 / 60.0,
    };
    *last_time = if time.is_finite() { Some(time) } else { None };
    let dt = (dt_ms / 1000.0).clamp(0.0001, 0.1) as f32;
    let current = if level.is_finite() { level.clamp(0.05, 1.0) } else { 1.0 };
    let stepped = if current < target {
        (current + dt * 25.0).min(target)
    } else {
        (current - dt * 5.0).max(target)
    };
    let blend = 1.0 - (-dt / 0.030).exp();
    let next = (current + (stepped - current) * blend).clamp(0.05, 1.0);
    *level = next;
    next
}

/// Builds the primary dabs of a step (Shape Dynamics, Scattering, Transfer, Color, Texture depth).
#[derive(Clone, Debug)]
pub struct DabBuilder {
    pub brush: BrushSettings,
    pub seed: u64,
    next_index: u64,
    sampled_extents: Option<std::sync::Arc<[f32; 256]>>,
    /// No dab while the pen reads below [`crate::brush::PRESSURE_START`] (true for pressure-driven
    /// brushes, and for the whole stroke when its Dual Brush uses pressure).
    suppress_zero_pressure: bool,
    /// Smoothed speed response for `WetTranslucencyControl::Dwell`.
    dwell_level: f32,
    last_dwell_time: Option<f64>,
}

impl DabBuilder {
    pub fn new(brush: &BrushSettings) -> Self {
        let sampled_extents = brush.tip.bitmap().filter(|tip| tip.is_valid()).map(|tip| {
            let mut extents = [0.0f32; 256];
            let side = tip.width.max(tip.height) as f32;
            for (i, alpha) in tip.data.iter().enumerate() {
                let x = (i % tip.width as usize) as f32 + 0.5 - tip.width as f32 * 0.5;
                let y = (i / tip.width as usize) as f32 + 0.5 - tip.height as f32 * 0.5;
                let bin = usize::from(*alpha / 257);
                if let Some(extent) = extents.get_mut(bin) {
                    *extent = extent.max((2.0 * x.abs().max(y.abs()) + 1.0) / side);
                }
            }
            for i in (1..255).rev() {
                extents[i] = extents[i].max(extents[i + 1]);
            }
            std::sync::Arc::new(extents)
        });
        let suppress_zero_pressure = brush.uses_pressure_control();
        Self {
            brush: brush.clone(),
            seed: brush.seed,
            next_index: 0,
            sampled_extents,
            suppress_zero_pressure,
            dwell_level: 1.0,
            last_dwell_time: None,
        }
    }

    fn controlled_input(&self, s: &StepInput) -> StepInput {
        let speed = (s.speed / (self.brush.size * 0.022).max(0.16)).clamp(0.0, 1.0);
        StepInput { speed: speed * speed * (3.0 - 2.0 * speed), distance: s.distance / (self.brush.size * self.brush.spacing.max(0.05) * 32.0).max(96.0), ..*s }
    }

    pub fn step_len(&self, s: &StepInput) -> f64 {
        let s = self.controlled_input(s);
        let b = &self.brush;
        let diameter = self.diameter_at(&s, s.step).max(crate::brush::MIN_BRUSH_SIZE);
        let alpha = resolved_flow(b, self.seed, s.step, &s);
        let hardness = self.hardness_at(&s, s.step);
        let radius = diameter * 0.5;
        // Use the footprint that survives 8-bit alpha quantization, without resizing the dab.
        let visible_radius = |flow: f32| {
            let threshold = (0.5 / 255.0) / flow.max(0.000001);
            if threshold >= 1.0 {
                return 0.0;
            }
            if let Some(extents) = &self.sampled_extents {
                let bin = (threshold * 255.0).ceil().clamp(1.0, 255.0) as usize;
                return radius * extents.get(bin).copied().unwrap_or(0.0);
            }
            if b.aliased {
                return radius;
            }
            if b.c3_tip_math {
                if hardness >= 0.999 {
                    return radius;
                }
                let tail = (-2.5f32).exp();
                let t = (-(tail + threshold * (1.0 - tail)).ln() / 2.5).sqrt();
                return radius * (hardness + (1.0 - hardness) * t);
            }
            let (core, shoulder) = crate::tip_shape(radius, hardness);
            // Inverse of tip_falloff's six-squaring exponential.
            core + shoulder * (64.0 * (1.0 - threshold.powf(1.0 / 64.0))).sqrt()
        };
        let full_radius = visible_radius(1.0);
        let ratio = if alpha <= 0.5 / 255.0 || full_radius <= 0.000001 { 1.0 } else { (visible_radius(alpha) / full_radius).clamp(0.0, 1.0) };
        f64::from(diameter * ratio * b.spacing.max(0.01)).max(0.5)
    }

    fn diameter_at(&self, s: &StepInput, index: u64) -> f32 {
        let sd = &self.brush.shape_dynamics;
        let jitter = if sd.enabled { sd.size.jitter.clamp(0.0, 1.0) } else { 0.0 };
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
        // Zero pressure is not a brush stroke: while the pen reads below PRESSURE_START (0.001) a
        // pressure-driven brush lays no ink, whatever Minimum its channels carry — the Minimum only
        // scales the stroke once pressure has started. Non-pressure brushes keep painting.
        if self.suppress_zero_pressure && s.point.pressure < crate::brush::PRESSURE_START {
            return;
        }
        let b = &self.brush;
        // Wet-edge internal opacity is a post-wet factor on the resolved wet edge. The numeric
        // field is the Maximum Opacity ceiling (default 1.0); when the controller is Off it still
        // caps at that value instead of handing opacity control back to the brush's pressure opacity.
        // Dwell reads the raw speed (px/ms) before `controlled_input` normalizes it for dynamics.
        let wet_ref = if b.wet_edges { b.wet_edge.as_ref() } else { None };
        let dwell_level = if wet_ref.is_some_and(|w| !b.erase && w.internal_translucency_control == WetTranslucencyControl::Dwell) {
            update_dwell_level(&mut self.dwell_level, &mut self.last_dwell_time, b.size, b.spacing, s)
        } else {
            1.0
        };
        let s = &self.controlled_input(s);
        let internal_opacity = if b.erase {
            1.0
        } else {
            wet_ref.map_or(1.0, |w| w.internal_opacity_factor(wet_translucency_solid(w, s, dwell_level)))
        };
        let seed = self.seed;
        let sd = &b.shape_dynamics;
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
        for _ in 0..count {
            let i = self.next_index;
            self.next_index += 1;
            let r = |st: u64| rand01(seed, i, st);
            // Shape.
            let diameter = self.diameter_at(s, i);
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
            // C3 `BrushDynamics`: the real tip radius goes down to 0.0005 px, and a tip thinner than
            // the 0.5 px a pixel cell can resolve keeps its coverage through the opacity ceiling
            // (`subpixelScale = min(1, radius / 0.5)`), so a 0.001-pressure contact is a faint
            // fraction of a pixel instead of a full-strength hairline.
            let true_radius = (diameter / 2.0).max(0.0005);
            let radius = true_radius.max(0.5);
            let subpixel_scale = (true_radius / 0.5).min(1.0);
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
                let min = sc.scatter.minimum.clamp(0.0, 1.0);
                let cv = if sc.scatter.control == Control::Off { 1.0 } else { min + (1.0 - min) * dynamic_value(&sc.scatter, s) };
                let range = 1.0 + rand_signed(seed, i, stream::SCATTER_RANGE) * sc.range_jitter.clamp(0.0, 1.0);
                let amt = f64::from(sc.scatter.jitter * cv * radius * range);
                let spacing = sc.spacing_jitter.jitter.clamp(0.0, 1.0)
                    * if sc.spacing_jitter.control == Control::Off {
                        1.0
                    } else {
                        let min = sc.spacing_jitter.minimum.clamp(0.0, 1.0);
                        min + (1.0 - min) * dynamic_value(&sc.spacing_jitter, s)
                    };
                let offset =
                    |axis, variance| f64::from(rand_signed(seed, i, axis) * (1.0 + spacing * 1.75) + rand_signed(seed, i, variance) * spacing * spacing) * amt;
                let (ox, oy) = (offset(stream::SCATTER_X, stream::SCATTER_SPACING_X), offset(stream::SCATTER_Y, stream::SCATTER_SPACING_Y));
                let parallel = if sc.both_axes { oy } else { 0.0 };
                let (dx, dy) = (f64::from(s.direction.cos()), -f64::from(s.direction.sin()));
                if sc.both_axes && !b.c3_tip_math {
                    c.x += ox;
                    c.y += oy;
                } else {
                    c.x += -dy * ox + dx * parallel;
                    c.y += dx * ox + dy * parallel;
                }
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
            // Once Transfer is enabled its Opacity control is authoritative; the legacy
            // `pressure_opacity` shortcut is only for brushes with no Transfer section at all.
            if !tr.enabled && b.pressure_opacity {
                opacity *= s.point.pressure.clamp(0.0, 1.0);
            }
            // Colour.
            let color = if b.color_dynamics.enabled && !b.erase { dynamic_color(b, s, seed, if b.color_dynamics.per_tip { i } else { 0 }) } else { b.color };
            // Texture depth (per tip).
            let tx = &b.texture;
            let depth = if tx.enabled && tx.each_tip {
                (tx.depth.clamp(0.0, 1.0) * scalar(&tx.depth_jitter, s, r(stream::DEPTH))).clamp(0.0, 1.0)
            } else {
                tx.depth.clamp(0.0, 1.0)
            };
            out.push(Dab {
                pigment: b.pigment.as_ref().map(|p| p.resolve(s, [r(25), r(26)])).unwrap_or_default(),
                hardness: self.hardness_at(s, i),
                mix_strength: crate::transport::mix_pressure_value(
                    b.mix_settings.mix_pressure_curve.as_ref(),
                    s.point.pressure,
                    s.point.is_pen,
                ) * b.mix_settings.blend_amount()
                    * crate::transport::MIX_STRENGTH_SCALE
                    * scalar(&b.mix_settings.strength_dynamic, s, r(27)),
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
                blur_strength: crate::transport::blur_pressure_value(
                    b.mix_settings.blur_pressure_curve.as_ref(),
                    s.point.pressure,
                    s.point.is_pen,
                ) * b.mix_settings.blend_amount()
                    * scalar(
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
                center: c,
                radius,
                alpha: resolved_flow(b, seed, i, s),
                angle: angle.to_radians(),
                roundness,
                flip_x: fx,
                flip_y: fy,
                opacity: (opacity.clamp(0.0, 1.0) * subpixel_scale).clamp(0.0, 1.0),
                color,
                depth,
                index: i,
                proj_angle,
                proj_scale,
                wet,
                mix,
                grain_density: b.grain.as_ref().map_or(0.0, |g| g.density.clamp(0.0, 1.0) * material_control_value(g.control, g.fade_steps, s)),
                wet_edge: b.wet_edge.as_ref().map_or(ResolvedWet::default(), |w| {
                    let factor = if b.wet_edges { internal_opacity } else { 1.0 };
                    w.resolve_with_translucency(material_control_value(w.control, w.fade_steps, s), 2.0 * radius, factor)
                }),
            });
        }
    }
}

/// Builds Dual Brush dabs (the second tip: size, spacing, scatter, count, flip).
#[derive(Clone, Debug)]
pub struct DualBuilder {
    pub brush: BrushSettings,
    next_index: u64,
    full: Option<DabBuilder>,
    /// See [`DabBuilder::suppress_zero_pressure`]; covers the Dual Brush's own pressure controls.
    suppress_zero_pressure: bool,
    /// Smoothed speed response for the Dual Brush's own `Dwell` internal translucency.
    dwell_level: f32,
    last_dwell_time: Option<f64>,
}

impl DualBuilder {
    pub fn new(brush: &BrushSettings) -> Self {
        let suppress_zero_pressure = brush.uses_pressure_control() || brush.dual_uses_pressure_control();
        Self {
            brush: brush.clone(),
            next_index: 0,
            full: brush.dual_brush.resolved_brush(brush).as_ref().map(DabBuilder::new),
            suppress_zero_pressure,
            dwell_level: 1.0,
            last_dwell_time: None,
        }
    }
    pub fn step_len(&self, _p: &StepInput) -> f64 {
        if let Some(full) = &self.full {
            return full.step_len(_p);
        }
        let d = &self.brush.dual_brush;
        f64::from(d.size.max(crate::brush::MIN_BRUSH_SIZE) * d.spacing.max(0.01)).max(0.5)
    }
    pub fn build(&mut self, s: &StepInput, out: &mut Vec<Dab>) {
        if self.suppress_zero_pressure && s.point.pressure < crate::brush::PRESSURE_START {
            return;
        }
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
        let wet_ref = if d.wet_edges { d.wet_edge.as_ref() } else { None };
        let dwell_level = if wet_ref.is_some_and(|w| !self.brush.erase && w.internal_translucency_control == WetTranslucencyControl::Dwell)
        {
            update_dwell_level(&mut self.dwell_level, &mut self.last_dwell_time, d.size, d.spacing, s)
        } else {
            1.0
        };
        let internal_opacity = if self.brush.erase {
            1.0
        } else {
            wet_ref.map_or(1.0, |w| w.internal_opacity_factor(wet_translucency_solid(w, s, dwell_level)))
        };
        let seed = self.brush.seed ^ 0xD0A1;
        for _ in 0..d.count.clamp(1, 16) {
            let i = self.next_index;
            self.next_index += 1;
            let true_radius = (d.size / 2.0).max(0.0005);
            let radius = true_radius.max(0.5);
            let subpixel_scale = (true_radius / 0.5).min(1.0);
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
                blur_strength: 0.0,
                center: c,
                radius,
                alpha: d.flow.clamp(0.0, 1.0),
                angle: d.angle.to_radians(),
                roundness: d.roundness.clamp(0.01, 1.0),
                flip_x: flip,
                flip_y: false,
                opacity: subpixel_scale.clamp(0.0, 1.0),
                color: [0.0, 0.0, 0.0, 1.0],
                depth: 1.0,
                index: i,
                proj_angle: 0.0,
                proj_scale: 1.0,
                wet: 1.0,
                mix: 1.0,
                grain_density: d.grain.as_ref().map_or(0.0, |g| g.density.clamp(0.0, 1.0) * material_control_value(g.control, g.fade_steps, s)),
                wet_edge: d.wet_edge.as_ref().map_or(ResolvedWet::default(), |w| {
                    let factor = if d.wet_edges { internal_opacity } else { 1.0 };
                    w.resolve_with_translucency(material_control_value(w.control, w.fade_steps, s), 2.0 * radius, factor)
                }),
            });
        }
    }
}

/// Apply Brush Pose to an input point.
pub fn apply_pose(b: &BrushSettings, mut p: StrokePoint) -> StrokePoint {
    let pose = &b.pose;
    if pose.enabled {
        if pose.override_tilt {
            p.tilt_x = pose.tilt_x;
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
        let mut walker = PathWalker::new(interval);
        // A small aliased tip whose dabs are at most a pixel apart steps pixel by pixel (#2139).
        if brush.aliased && brush.size * brush.spacing.max(0.01) <= 1.0 {
            walker = walker.pixel_grid(f64::from(crate::render::grid_center(0.0, 0.0, brush.size).0));
        }
        let suppress_zero_pressure = brush.uses_pressure_control() || brush.dual_uses_pressure_control();
        let mut builder = DabBuilder::new(&brush);
        builder.suppress_zero_pressure = suppress_zero_pressure;
        let dual = dual_on.then(|| {
            let mut d = DualBuilder::new(&brush);
            d.suppress_zero_pressure = suppress_zero_pressure;
            if let Some(full) = &mut d.full {
                full.suppress_zero_pressure = suppress_zero_pressure;
            }
            d
        });
        Self {
            smoother: Smoother::new(&brush.smoothing, zoom),
            walker,
            dual_walker: dual_on.then(|| PathWalker::new(None)),
            dual_smoother: dual_on.then(|| {
                let secondary = brush.dual_brush.resolved_brush(&brush);
                Smoother::new(secondary.as_ref().map_or(&brush.smoothing, |b| &b.smoothing), zoom)
            }),
            motion: crate::motion::Motion::default(),
            dual_motion: crate::motion::Motion::default(),
            inertia: crate::motion::Inertia::default(),
            dual_inertia: crate::motion::Inertia::default(),
            builder,
            dual,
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
            let input = self.walker.input(p);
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
                    let input = w.input(p);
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
            // C3 resolves the anchor radius from the sample's own (pre-motion) diameter, so a
            // pressure-shrunk tip gets a proportionally smaller anchor offset.
            let input = self.walker.input(*p);
            let controlled = self.builder.controlled_input(&input);
            let diameter = base_diameter(&self.builder.brush, &controlled);
            let brush = &self.builder.brush;
            let point = self.motion.resolve(*p, &brush.motion, diameter);
            self.smoother.push(point, &mut sm);
        }
        self.walk(&sm, dabs);
        self.scratch = sm;
        if let Some(smoother) = &mut self.dual_smoother {
            let mut secondary = Vec::new();
            for p in pts {
                let point = if let Some(walker) = self.dual_walker.as_ref() {
                    if let Some(full) = self.dual.as_ref().and_then(|d| d.full.as_ref()) {
                        let input = walker.input(*p);
                        let controlled = full.controlled_input(&input);
                        let diameter = base_diameter(&full.brush, &controlled);
                        self.dual_motion.resolve(*p, &full.brush.motion, diameter)
                    } else if let Some(d) = self.dual.as_ref() {
                        let input = walker.input(*p);
                        let speed = (input.speed / (d.brush.size * 0.022).max(0.16)).clamp(0.0, 1.0);
                        let controlled = StepInput {
                            speed: speed * speed * (3.0 - 2.0 * speed),
                            distance: input.distance / (d.brush.size * d.brush.spacing.max(0.05) * 32.0).max(96.0),
                            ..input
                        };
                        let diameter = base_diameter(&d.brush, &controlled);
                        self.dual_motion.resolve(*p, &d.brush.motion, diameter)
                    } else {
                        *p
                    }
                } else {
                    *p
                };
                smoother.push(point, &mut secondary);
            }
            self.walk_dual(&secondary, dual);
        }
    }

    /// Emit the first dab immediately from a lone first point (direction 0) for live previews.
    pub fn flush_pending_first(&mut self, dabs: &mut Vec<Dab>, dual: &mut Vec<Dab>) {
        let mut steps = Vec::new();
        self.walker.flush_first(&mut |s| steps.push(s));
        for s in &steps {
            self.builder.build(s, dabs);
        }
        if let (Some(w), Some(db)) = (self.dual_walker.as_mut(), self.dual.as_mut()) {
            let mut steps = Vec::new();
            w.flush_first(&mut |s| steps.push(s));
            for s in &steps {
                db.build(s, dual);
            }
        }
    }

    /// End of stroke.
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
            StepInput { point: StrokePoint::new(0., 0., 0.), direction: 0., initial_direction: 0., step: 0, speed: 0., pressure_released: false, distance: 0. };
        builder.build(&base, &mut d);
        builder.build(&StepInput { point: StrokePoint::new(1., 0., 1.), step: 1, ..base }, &mut d);
        assert_eq!(d[0].color, [1., 0., 0., 0.4]);
        assert_eq!(d[1].color, [1., 1., 1., 0.4]);
    }
}

#[cfg(test)]
mod anchor_and_low_pressure_tests {
    use super::*;

    fn pressure_brush() -> BrushSettings {
        BrushSettings {
            size: 40.0,
            spacing: 0.25,
            hardness: 1.0,
            opacity: 1.0,
            flow: 1.0,
            shape_dynamics: crate::ShapeDynamics {
                enabled: true,
                size: crate::Dynamic { control: Control::PenPressure, minimum: 0.0, ..Default::default() },
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn first_dab(brush: &BrushSettings, points: &[StrokePoint]) -> Dab {
        let mut g = DabGenerator::new(brush, 1.0);
        let (mut dabs, mut dual) = (Vec::new(), Vec::new());
        g.push(points, &mut dabs, &mut dual);
        g.finish(&mut dabs, &mut dual);
        *dabs.first().expect("a dab")
    }

    #[test]
    fn anchor_position_pins_the_pen_down_edge_and_scales_the_tip_backwards() {
        // C3 `BrushStrokeMotion.resolveAnchor`: the dab centre moves away from the input point by
        // anchor × live radius, so the anchor edge stays on the pen-down position while pressure
        // scaling grows (or shrinks) the opposite edge.
        let plain = pressure_brush();
        let anchored = BrushSettings {
            motion: crate::motion::MotionSettings {
                enabled: true,
                guide_mode: crate::motion::GuideMode::Anchor,
                anchor_point_x: 1.0,
                ..Default::default()
            },
            ..plain.clone()
        };
        for (pressure, radius) in [(0.25_f32, 5.0_f32), (0.5, 10.0), (1.0, 20.0)] {
            let r = f64::from(radius);
            let p = [StrokePoint::new(120.0, 100.0, pressure)];
            let free = first_dab(&plain, &p);
            assert!((free.center.x - 120.0).abs() < 1e-4 && (free.radius - radius).abs() < 1e-4, "{pressure}: {free:?}");
            let pinned = first_dab(&anchored, &p);
            assert!((pinned.radius - radius).abs() < 1e-4, "{pressure}: radius {}", pinned.radius);
            assert!((pinned.center.x - (120.0 - r)).abs() < 1e-4, "{pressure}: centre {}", pinned.center.x);
            assert!((pinned.center.x + f64::from(pinned.radius) - 120.0).abs() < 1e-4, "{pressure}: the anchor edge left the pen-down point");
        }
        // A second anchor point moves the tip the other way instead.
        let anchored_y = BrushSettings {
            motion: crate::motion::MotionSettings {
                enabled: true,
                guide_mode: crate::motion::GuideMode::Anchor,
                anchor_point_y: -0.5,
                ..Default::default()
            },
            ..plain
        };
        let dab = first_dab(&anchored_y, &[StrokePoint::new(120.0, 100.0, 1.0)]);
        assert!((dab.center.y - 110.0).abs() < 1e-4, "{}", dab.center.y);
    }

    #[test]
    fn a_subpixel_tip_keeps_its_coverage_in_the_opacity_ceiling() {
        // C3 `BrushDynamics`: radius floors at 0.0005 px, the render radius at 0.5 px and the
        // opacity ceiling takes the ratio, so a hairline contact stays faint instead of solid.
        let brush = pressure_brush();
        let tiny = first_dab(&brush, &[StrokePoint::new(20.0, 20.0, 0.01)]);
        assert_eq!(tiny.radius, 0.5);
        assert!((tiny.opacity - 0.4).abs() < 1e-5, "0.2 px true radius: {}", tiny.opacity);
        let visible = first_dab(&brush, &[StrokePoint::new(20.0, 20.0, 0.05)]);
        assert!((visible.radius - 1.0).abs() < 1e-5, "{}", visible.radius);
        assert_eq!(visible.opacity, 1.0, "tips wider than the pixel cell keep their full opacity");
        let full = first_dab(&brush, &[StrokePoint::new(20.0, 20.0, 1.0)]);
        assert_eq!((full.radius, full.opacity), (20.0, 1.0));
    }

    #[test]
    fn a_low_pressure_contact_is_a_faint_fraction_of_a_pixel_even_with_the_pulled_string() {
        let points: Vec<StrokePoint> = (0..=40).map(|i| StrokePoint::new(50.0 + f64::from(i) * 2.0, 100.0, 0.001)).collect();
        let max_alpha = |pulled: bool| -> f32 {
            let mut b = pressure_brush();
            b.smoothing = Smoothing { enabled: pulled, amount: if pulled { 0.5 } else { 0.0 }, pulled_string: pulled, ..Default::default() };
            let mut s = photocraft_raster::Surface::new(photocraft_color::PixelFormat::RGBA8);
            crate::render::render_stroke(&mut s, &b, &points, None, false, 1.0);
            (40..160).flat_map(|x| (70..130).map(move |y| (x, y))).fold(0.0_f32, |max, (x, y)| max.max(s.rgba(x, y)[3]))
        };
        for pulled in [false, true] {
            let alpha = max_alpha(pulled);
            assert!(alpha > 0.0, "the contact still paints its sub-pixel coverage (pulled {pulled})");
            assert!(alpha < 0.05, "pressure 0.001 should not leave a solid hairline (pulled {pulled}): {alpha}");
        }
        let full: Vec<StrokePoint> = points.iter().map(|p| StrokePoint { pressure: 1.0, ..*p }).collect();
        let b = pressure_brush();
        let mut s = photocraft_raster::Surface::new(photocraft_color::PixelFormat::RGBA8);
        crate::render::render_stroke(&mut s, &b, &full, None, false, 1.0);
        let full_alpha = (40..160).flat_map(|x| (70..130).map(move |y| (x, y))).fold(0.0_f32, |max, (x, y)| max.max(s.rgba(x, y)[3]));
        assert!(full_alpha > 0.99, "full pressure stays solid: {full_alpha}");
    }
}

#[cfg(test)]
mod zero_pressure_tests {
    use super::*;

    /// The brush from the bug report: Size on Pen Pressure (Minimum 0), Flow on Pen Pressure with
    /// a nonzero Minimum, Opacity Off.
    fn flow_min_brush(flow_min: f32, flow_control: Control) -> BrushSettings {
        BrushSettings {
            size: 30.0,
            spacing: 0.25,
            flow: 1.0,
            opacity: 1.0,
            shape_dynamics: crate::ShapeDynamics {
                enabled: true,
                size: crate::Dynamic { control: Control::PenPressure, minimum: 0.0, ..Default::default() },
                ..Default::default()
            },
            transfer: crate::Transfer {
                enabled: true,
                flow: crate::Dynamic { control: flow_control, minimum: flow_min, ..Default::default() },
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn dabs_at(brush: &BrushSettings, pressure: f32) -> Vec<Dab> {
        let mut g = DabGenerator::new(brush, 1.0);
        let (mut dabs, mut dual) = (Vec::new(), Vec::new());
        let pts: Vec<StrokePoint> = (0..=8).map(|i| StrokePoint::new(20.0 + f64::from(i) * 2.0, 20.0, pressure)).collect();
        g.push(&pts, &mut dabs, &mut dual);
        g.finish(&mut dabs, &mut dual);
        dabs
    }

    #[test]
    fn flow_minimum_does_not_paint_at_zero_pressure() {
        // The reported bug: Flow on Pen Pressure with a nonzero Minimum (7 %) still painted while
        // the pen read 0 pressure. Zero pressure must lay nothing; 0.001 is where the parameter
        // starts, Minimum and all.
        let brush = flow_min_brush(0.07, Control::PenPressure);
        assert!(brush.uses_pressure_control());
        assert!(dabs_at(&brush, 0.0).is_empty(), "pressure 0 must not paint, Minimum or not");
        assert!(dabs_at(&brush, 0.0005).is_empty(), "below the 0.001 start nothing paints");
        let started = dabs_at(&brush, 0.001);
        assert!(!started.is_empty(), "pressure 0.001 is where the parameter starts");
        assert!(started.iter().all(|d| d.alpha > 0.05), "flow keeps its Minimum once started");
        let full = dabs_at(&brush, 1.0);
        assert!(full.iter().all(|d| (d.alpha - 1.0).abs() < 1e-6));
        // And nothing reaches the canvas over a whole zero-pressure stroke.
        let pts: Vec<StrokePoint> = (0..=30).map(|i| StrokePoint::new(20.0 + f64::from(i) * 2.0, 20.0, 0.0)).collect();
        let mut s = photocraft_raster::Surface::new(photocraft_color::PixelFormat::RGBA8);
        crate::render::render_stroke(&mut s, &brush, &pts, None, false, 1.0);
        let max_alpha = (0..160).flat_map(|x| (0..80).map(move |y| (x, y))).fold(0.0_f32, |max, (x, y)| max.max(s.rgba(x, y)[3]));
        assert_eq!(max_alpha, 0.0, "a zero-pressure stroke leaves the canvas empty");
    }

    #[test]
    fn zero_pressure_suppression_covers_the_other_pressure_channels() {
        // Size on Pen Pressure with a 50 % Minimum used to paint at pressure 0 when Flow was Off
        // (flow 1.0); a pressure-driven brush now lays nothing at zero pressure.
        let mut brush = flow_min_brush(0.0, Control::Off);
        brush.transfer.enabled = false;
        brush.shape_dynamics.size.minimum = 0.5;
        assert!(brush.uses_pressure_control());
        assert!(dabs_at(&brush, 0.0).is_empty());
        assert!(!dabs_at(&brush, 1.0).is_empty());
        // Opacity on pressure with a nonzero Minimum likewise.
        let mut brush = flow_min_brush(0.0, Control::Off);
        brush.shape_dynamics.enabled = false;
        brush.transfer.opacity = crate::Dynamic { control: Control::PenPressure, minimum: 0.5, ..Default::default() };
        assert!(brush.uses_pressure_control());
        assert!(dabs_at(&brush, 0.0).is_empty());
        // Hardness on pressure counts as pressure-driven too.
        let brush = BrushSettings {
            size: 20.0,
            hardness_dynamic: crate::Dynamic { control: Control::PenPressure, minimum: 0.5, ..Default::default() },
            ..Default::default()
        };
        assert!(brush.uses_pressure_control());
        assert!(dabs_at(&brush, 0.0).is_empty());
        // Legacy pressure shortcuts count too.
        let legacy = BrushSettings { pressure_flow: true, flow: 0.8, ..Default::default() };
        assert!(legacy.uses_pressure_control());
        let mut g = DabGenerator::new(&legacy, 1.0);
        let (mut dabs, mut dual) = (Vec::new(), Vec::new());
        g.push(&[StrokePoint::new(10.0, 10.0, 0.0)], &mut dabs, &mut dual);
        assert!(dabs.is_empty());
        // A brush that does not read pressure still paints at zero pressure (mouse / touch).
        let plain = BrushSettings { size: 20.0, ..Default::default() };
        assert!(!plain.uses_pressure_control());
        assert!(!dabs_at(&plain, 0.0).is_empty());
    }

    #[test]
    fn dual_brush_pressure_control_suppresses_the_whole_stroke_at_zero_pressure() {
        // C3: prim == primary || (dual && secondary). A plain primary paired with a pressure-driven
        // full Dual Brush starts at 0.001 just like a pressure primary.
        let secondary = BrushSettings {
            size: 12.0,
            shape_dynamics: crate::ShapeDynamics {
                enabled: true,
                size: crate::Dynamic { control: Control::PenPressure, ..Default::default() },
                ..Default::default()
            },
            ..Default::default()
        };
        let brush = BrushSettings {
            size: 20.0,
            dual_brush: crate::DualBrush { enabled: true, full_parameters: Some(Box::new(secondary)), ..Default::default() },
            ..Default::default()
        };
        assert!(!brush.uses_pressure_control());
        assert!(brush.dual_uses_pressure_control());
        let mut g = DabGenerator::new(&brush, 1.0);
        let (mut main, mut dual) = (Vec::new(), Vec::new());
        g.push(&[StrokePoint::new(30.0, 30.0, 0.0)], &mut main, &mut dual);
        assert!(main.is_empty() && dual.is_empty(), "zero pressure lays neither primary nor dual dabs");
        g.push(&[StrokePoint::new(40.0, 30.0, 1.0)], &mut main, &mut dual);
        assert!(!main.is_empty() && !dual.is_empty(), "pressure 1.0 brings both back");
    }
}

#[cfg(test)]
mod size_pressure_tests {
    use super::*;

    fn step(pressure: f32) -> StepInput {
        StepInput {
            point: StrokePoint::new(0.0, 0.0, pressure),
            direction: 0.0,
            initial_direction: 0.0,
            step: 0,
            speed: 1.0,
            pressure_released: false,
            distance: 0.0,
        }
    }

    fn pen_pressure_brush(pressure_size: bool, minimum: f32) -> BrushSettings {
        BrushSettings {
            size: 45.0,
            pressure_size,
            shape_dynamics: crate::ShapeDynamics {
                enabled: true,
                size: crate::Dynamic { control: Control::PenPressure, minimum, ..Default::default() },
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn the_shape_dynamics_pen_pressure_control_drives_the_diameter() {
        // A C3/Photoshop brush's usual "Size › Pen Pressure, Minimum 0" thins with the pen even
        // with the options bar's 压感 button off (it is hidden in this build): 1 % of pressure is
        // 1 % of the diameter, full pressure the brush's own width.
        let brush = pen_pressure_brush(false, 0.0);
        let full = base_diameter(&brush, &step(1.0));
        assert!((full - 45.0).abs() < 1e-3, "full pressure is not the brush width: {full}");
        for p in [0.05_f32, 0.15, 0.5] {
            let d = base_diameter(&brush, &step(p));
            assert!((d - 45.0 * p).abs() < 1e-3, "pressure {p} gave {d}");
        }
        assert!(base_diameter(&brush, &step(0.01)) < 1.0, "the touch leaves a hairline");
        // A Minimum floor still holds the lightest pressure up (50 % Minimum).
        let brush = pen_pressure_brush(false, 0.5);
        assert!((base_diameter(&brush, &step(0.0)) - 22.5).abs() < 1e-3);
        assert!((base_diameter(&brush, &step(1.0)) - 45.0).abs() < 1e-3);
    }

    #[test]
    fn the_other_size_controls_still_shape_the_diameter() {
        // Fade keeps shaping the size too, so a tapering brush still tapers.
        let brush = BrushSettings {
            size: 40.0,
            pressure_size: false,
            shape_dynamics: crate::ShapeDynamics {
                enabled: true,
                size: crate::Dynamic { control: Control::Fade, fade_steps: 4, ..Default::default() },
                ..Default::default()
            },
            ..Default::default()
        };
        let first = base_diameter(&brush, &step(1.0));
        let last = base_diameter(&brush, &StepInput { step: 4, ..step(1.0) });
        assert!(first > last, "fade did nothing: {first} then {last}");
    }

    #[test]
    fn off_is_authoritative_over_the_legacy_pressure_shortcuts() {
        // A brush saved while the hidden switch defaulted on: Control Off must win over the
        // stale `pressure_size`, even with a Minimum stored from when the control was on.
        let mut brush = pen_pressure_brush(true, 0.5);
        brush.shape_dynamics.size.control = Control::Off;
        for p in [0.05_f32, 0.2, 1.0] {
            assert!((base_diameter(&brush, &step(p)) - 45.0).abs() < 1e-3, "pressure {p} still thinned");
        }
        // The default brush has no pressure for size at all.
        let fresh = BrushSettings::default();
        assert!((base_diameter(&fresh, &step(0.2)) - fresh.size).abs() < 1e-3);

        // Transfer owns opacity and flow once enabled, even with the legacy flags set.
        let brush = BrushSettings {
            flow: 0.8,
            pressure_opacity: true,
            pressure_flow: true,
            transfer: crate::Transfer { enabled: true, ..Default::default() },
            ..Default::default()
        };
        let mut builder = DabBuilder::new(&brush);
        let mut dabs = Vec::new();
        builder.build(&step(0.25), &mut dabs);
        let dab = &dabs[0];
        assert_eq!(dab.opacity, 1.0, "Opacity control Off ignores the legacy pressure_opacity");
        assert!((dab.alpha - 0.8).abs() < 1e-6, "flow 0.8 with no pressure: {}", dab.alpha);
        assert!((resolved_flow(&brush, 0, 0, &step(0.25)) - 0.8).abs() < 1e-6);
        // Legacy brushes with no Transfer section keep their pressure flow.
        let legacy = BrushSettings { pressure_flow: true, flow: 0.8, ..Default::default() };
        assert!((resolved_flow(&legacy, 0, 0, &step(0.25)) - 0.2).abs() < 1e-6);
    }
}

#[cfg(test)]
mod wet_translucency_tests {
    use super::*;
    use crate::material::WetTranslucencyControl;

    fn input(direction: f32, pressure: f32) -> StepInput {
        StepInput {
            point: StrokePoint::new(0.0, 0.0, pressure),
            direction,
            initial_direction: direction,
            step: 0,
            speed: 0.0,
            pressure_released: false,
            distance: 0.0,
        }
    }

    #[test]
    fn control_sources_map_to_solidity() {
        let w = |control| WetEdgeSettings { internal_translucency_control: control, ..Default::default() };
        let off = w(WetTranslucencyControl::Off);
        assert_eq!(wet_translucency_solid(&off, &input(0.0, 0.0), 0.1), 1.0);

        let pressure = w(WetTranslucencyControl::PenPressure);
        assert_eq!(wet_translucency_solid(&pressure, &input(0.0, 0.25), 1.0), 0.25);
        let nan_pressure = StepInput { point: StrokePoint { pressure: f32::NAN, ..StrokePoint::new(0.0, 0.0, 1.0) }, ..input(0.0, 1.0) };
        assert_eq!(wet_translucency_solid(&pressure, &nan_pressure, 1.0), 1.0);

        let direction = w(WetTranslucencyControl::Direction);
        assert!((wet_translucency_solid(&direction, &input(0.0, 1.0), 1.0) - 0.0).abs() < 1e-6);
        assert!((wet_translucency_solid(&direction, &input(std::f32::consts::FRAC_PI_2, 1.0), 1.0) - 0.25).abs() < 1e-5);
        assert!((wet_translucency_solid(&direction, &input(std::f32::consts::PI, 1.0), 1.0) - 0.5).abs() < 1e-5);
        assert!((wet_translucency_solid(&direction, &input(3.0 * std::f32::consts::FRAC_PI_2, 1.0), 1.0) - 0.75).abs() < 1e-5);
        let bad_dir = StepInput { direction: f32::NAN, ..input(0.0, 1.0) };
        assert_eq!(wet_translucency_solid(&direction, &bad_dir, 1.0), 0.0);

        let tilt = w(WetTranslucencyControl::PenTilt);
        let tilted = |tx: f32, ty: f32| StepInput {
            point: StrokePoint { tilt_x: tx, tilt_y: ty, ..StrokePoint::new(0.0, 0.0, 1.0) },
            ..input(0.0, 1.0)
        };
        assert_eq!(wet_translucency_solid(&tilt, &tilted(0.0, 0.0), 1.0), 1.0, "flat pen is fully solid");
        assert!((wet_translucency_solid(&tilt, &tilted(45.0, 0.0), 1.0) - 0.5).abs() < 1e-6);
        assert_eq!(wet_translucency_solid(&tilt, &tilted(90.0, 0.0), 1.0), 0.0, "vertical pen is transparent");
        assert_eq!(wet_translucency_solid(&tilt, &tilted(200.0, 0.0), 1.0), 0.0);
        assert_eq!(wet_translucency_solid(&tilt, &tilted(f32::NAN, 0.0), 1.0), 1.0);

        let rotation = w(WetTranslucencyControl::Rotation);
        let rotated = |deg: f32| StepInput {
            point: StrokePoint { rotation: deg, ..StrokePoint::new(0.0, 0.0, 1.0) },
            ..input(0.0, 1.0)
        };
        assert_eq!(wet_translucency_solid(&rotation, &rotated(0.0), 1.0), 0.0);
        assert!((wet_translucency_solid(&rotation, &rotated(180.0), 1.0) - 0.5).abs() < 1e-6);
        assert!((wet_translucency_solid(&rotation, &rotated(270.0), 1.0) - 0.75).abs() < 1e-6);
        assert_eq!(wet_translucency_solid(&rotation, &rotated(360.0), 1.0), 0.0);

        let dwell = w(WetTranslucencyControl::Dwell);
        assert_eq!(wet_translucency_solid(&dwell, &input(0.0, 1.0), 0.3), 0.3);
        assert_eq!(wet_translucency_solid(&dwell, &input(0.0, 1.0), 0.0), 0.05);
        assert_eq!(wet_translucency_solid(&dwell, &input(0.0, 1.0), f32::NAN), 1.0);
    }

    #[test]
    fn dwell_slows_toward_solid_and_fast_toward_translucent() {
        let wet = WetEdgeSettings {
            internal_translucency: 1.0,
            internal_translucency_control: WetTranslucencyControl::Dwell,
            ..Default::default()
        };
        let brush = BrushSettings {
            size: 40.0,
            spacing: 0.25,
            wet_edges: true,
            pressure_size: false,
            wet_edge: Some(wet),
            ..Default::default()
        };
        let run = |speed: f32| {
            let mut builder = DabBuilder::new(&brush);
            let mut out = Vec::new();
            for i in 0..150 {
                let step = StepInput {
                    point: StrokePoint { time: f64::from(i) * 8.0, ..StrokePoint::new(f64::from(i) * 20.0, 0.0, 1.0) },
                    direction: 0.0,
                    initial_direction: 0.0,
                    step: i as u64,
                    speed,
                    pressure_released: false,
                    distance: i as f32,
                };
                builder.build(&step, &mut out);
            }
            out.last().expect("dabs emitted").wet_edge.internal_opacity
        };
        let fast = run(2.0);
        let slow = run(0.05);
        assert!(slow > 0.8, "slow movement should stay nearly solid, got {slow}");
        assert!(fast < 0.1, "fast movement should become translucent, got {fast}");
        assert!(fast < slow * 0.25, "fast {fast} should be much lighter than slow {slow}");
    }
}
