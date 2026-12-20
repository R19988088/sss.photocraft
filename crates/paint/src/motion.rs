//! C3 input motion and turn branches; each brush lane keeps its own state.
use crate::StrokePoint;
use crate::brush::Control;
use photocraft_geom::Point;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GuideMode {
    #[default]
    Off,
    Anchor,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MotionSettings {
    pub enabled: bool,
    pub guide_mode: GuideMode,
    pub anchor_point_x: f32,
    pub anchor_point_y: f32,
    pub anchor_delay: f32,
    pub anchor_smooth: f32,
    pub smoothing: f32,
    pub tilt_delay: f32,
    pub anchor_delay_pressure_enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct InertiaSettings {
    pub enabled: bool,
    pub amount: f32,
    pub min_distance: f32,
    pub control: Control,
}

#[derive(Clone, Debug, Default)]
pub struct Motion {
    trajectory: Option<Point>,
    guide: Option<Point>,
    previous_input: Option<Point>,
    accumulated: Point,
    stable_direction: Option<Point>,
    directional_offset: Point,
    orientation: Option<f64>,
    last_raw: f64,
    outliers: u32,
    pending_sin: f64,
    pending_cos: f64,
    pending_count: u32,
}

fn angle_delta(v: f64) -> f64 {
    (v + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI
}

fn finite_unit(v: f32) -> f64 {
    if v.is_finite() { f64::from(v).clamp(0.0, 1.0) } else { 0.0 }
}

fn finite_clamp(v: f32, lo: f64, hi: f64) -> f64 {
    if v.is_finite() { f64::from(v).clamp(lo, hi) } else { 0.0 }
}

fn follow(from: Point, to: Point, alpha: f64) -> Point {
    Point::new(from.x + (to.x - from.x) * alpha, from.y + (to.y - from.y) * alpha)
}

/// Per-stroke constants of C3's `BrushStrokeMotionResolver.makeTuning`.
#[derive(Default)]
struct Tuning {
    enabled: bool,
    effective: bool,
    anchor_mode: bool,
    has_smoothing: bool,
    smoothing_alpha: f64,
    anchor_smooth: f64,
    anchor_delay: f64,
    pressure_delay: bool,
    offset_x: f64,
    offset_y: f64,
    has_rotation_delay: bool,
    rotation_delay: f64,
    outlier_threshold: f64,
    commit_interval: u32,
    pending_alpha: f64,
    pending_deadzone: f64,
    pending_max_step: f64,
    direct_alpha: f64,
    direct_deadzone: f64,
    direct_max_step: f64,
}

impl Tuning {
    fn new(c: &MotionSettings) -> Self {
        let anchor_mode = c.guide_mode == GuideMode::Anchor;
        let smoothing = finite_unit(c.smoothing);
        let anchor_smooth = finite_unit(c.anchor_smooth);
        let anchor_delay = finite_unit(c.anchor_delay);
        let offset_x = finite_clamp(c.anchor_point_x, -1.0, 1.0);
        let offset_y = finite_clamp(c.anchor_point_y, -1.0, 1.0);
        let rotation_delay = finite_unit(c.tilt_delay).powf(0.55);
        let has_rotation_delay = rotation_delay > 0.000001;
        let anchor_offset = offset_x.abs() > 0.000001 || offset_y.abs() > 0.000001;
        let anchor_active = anchor_mode && (anchor_delay > 0.000001 || anchor_smooth > 0.000001 || anchor_offset);
        let mut t = Self {
            enabled: c.enabled,
            anchor_mode,
            has_smoothing: smoothing > 0.0,
            smoothing_alpha: (1.0 - smoothing * 0.85).max(0.02),
            anchor_smooth,
            anchor_delay,
            pressure_delay: c.anchor_delay_pressure_enabled,
            offset_x,
            offset_y,
            has_rotation_delay,
            rotation_delay,
            outlier_threshold: 145.0 - rotation_delay.powf(1.8) * 108.0,
            ..Self::default()
        };
        t.effective = has_rotation_delay || if anchor_mode { anchor_active } else { t.has_smoothing };
        if rotation_delay >= 0.75 {
            let high_delay_ratio = ((rotation_delay - 0.75) / 0.25).clamp(0.0, 1.0);
            t.commit_interval = ((3.0 + high_delay_ratio.powf(2.2) * 45.0).round() as u32).max(3);
            t.pending_alpha = (0.12 * (1.0 - rotation_delay).powf(2.4)).max(0.01);
            t.pending_deadzone = (1.8 + rotation_delay.powf(2.1) * 18.0).to_radians();
            t.pending_max_step = (0.45 + (1.0 - rotation_delay) * 3.2).to_radians();
        }
        t.direct_alpha = (0.22 * (1.0 - rotation_delay).powi(2)).max(0.008);
        t.direct_deadzone = (0.8 + rotation_delay.powf(1.9) * 12.5).to_radians();
        t.direct_max_step = (0.35 + (1.0 - rotation_delay) * 5.8).to_radians();
        t
    }
}

impl Motion {
    /// C3 `BrushStrokeMotionResolver.resolve`: once per input sample, before spacing
    /// interpolation. Position (and tilt orientation) move; pressure is only read.
    pub fn resolve(&mut self, mut p: StrokePoint, c: &MotionSettings, diameter: f32) -> StrokePoint {
        let t = Tuning::new(c);
        if !t.enabled || !t.effective {
            return p;
        }
        if t.has_rotation_delay {
            self.resolve_orientation(&mut p, &t);
        }
        if t.anchor_mode {
            let resolved = self.resolve_anchor(Point::new(p.x, p.y), p.pressure, diameter, &t);
            p.x = resolved.x;
            p.y = resolved.y;
            return p;
        }
        let point = Point::new(p.x, p.y);
        let filtered = if t.has_smoothing {
            let result = follow(self.trajectory.unwrap_or(point), point, t.smoothing_alpha);
            self.trajectory = Some(result);
            result
        } else {
            self.trajectory = Some(point);
            point
        };
        p.x = filtered.x;
        p.y = filtered.y;
        p
    }

    fn resolve_anchor(&mut self, point: Point, pressure: f32, diameter: f32, t: &Tuning) -> Point {
        let smooth = t.anchor_smooth;
        let pressure_factor = if t.pressure_delay { 1.0 - f64::from(pressure.clamp(0.0, 1.0)) } else { 1.0 };
        let delay = t.anchor_delay * pressure_factor;
        let radius = f64::from(diameter.max(0.1)) * 0.5;
        let offset = Point::new(t.offset_x * radius, t.offset_y * radius);
        let previous = self.previous_input.unwrap_or(point);
        self.previous_input = Some(point);
        self.accumulated.x += point.x - previous.x;
        self.accumulated.y += point.y - previous.y;
        let distance = self.accumulated.x.hypot(self.accumulated.y);
        if distance >= (radius * 0.24).clamp(0.75, 3.0) {
            self.stable_direction = Some(Point::new(self.accumulated.x / distance, self.accumulated.y / distance));
            self.accumulated = Point::new(0.0, 0.0);
        }
        let strength = radius * delay * 1.25;
        let target = self
            .stable_direction
            .map_or(Point::new(0.0, 0.0), |d| Point::new(-d.x * strength, -d.y * strength));
        let alpha = if self.stable_direction.is_some() {
            (0.42 - smooth * 0.35).max(0.03)
        } else {
            ((0.22 - smooth * 0.12) * (1.0 - delay * 0.9)).max(0.015)
        };
        if (target.x - self.directional_offset.x).hypot(target.y - self.directional_offset.y) > radius * (0.012 + smooth * 0.12) {
            self.directional_offset = follow(self.directional_offset, target, alpha);
        }
        let base = follow(self.guide.unwrap_or(point), point, (1.0 - smooth * 0.85).max(0.02));
        self.guide = Some(base);
        let guide = Point::new(base.x - offset.x, base.y - offset.y);
        Point::new(guide.x + self.directional_offset.x, guide.y + self.directional_offset.y)
    }

    fn resolve_orientation(&mut self, p: &mut StrokePoint, t: &Tuning) {
        let magnitude = f64::from(p.tilt_x).hypot(f64::from(p.tilt_y));
        let raw = f64::from(p.tilt_y).atan2(f64::from(p.tilt_x)).rem_euclid(std::f64::consts::TAU);
        let Some(mut rotation) = self.orientation else {
            self.orientation = Some(raw);
            self.last_raw = raw;
            return;
        };
        let jump = angle_delta(raw - self.last_raw);
        self.last_raw = raw;
        let mut suppress = false;
        if t.rotation_delay >= 0.55 {
            if jump.abs() > t.outlier_threshold.to_radians() {
                self.outliers += 1;
                if self.outliers < 3 {
                    suppress = true;
                }
            } else {
                self.outliers = 0;
            }
        } else {
            self.outliers = 0;
        }
        if t.rotation_delay >= 0.75 && !suppress {
            self.pending_sin += raw.sin();
            self.pending_cos += raw.cos();
            self.pending_count += 1;
            if self.pending_count >= t.commit_interval {
                let average = self.pending_sin.atan2(self.pending_cos);
                let delta = angle_delta(average - rotation);
                if delta.abs() > t.pending_deadzone {
                    let step = (delta * t.pending_alpha).clamp(-t.pending_max_step, t.pending_max_step);
                    rotation = (rotation + step).rem_euclid(std::f64::consts::TAU);
                }
                self.pending_sin = 0.0;
                self.pending_cos = 0.0;
                self.pending_count = 0;
            }
        } else if !suppress {
            let delta = angle_delta(raw - rotation);
            if delta.abs() > t.direct_deadzone {
                let step = (delta * t.direct_alpha).clamp(-t.direct_max_step, t.direct_max_step);
                rotation = (rotation + step).rem_euclid(std::f64::consts::TAU);
            }
        }
        self.orientation = Some(rotation);
        p.tilt_x = (magnitude * rotation.cos()) as f32;
        p.tilt_y = (magnitude * rotation.sin()) as f32;
    }
}

#[derive(Clone, Debug, Default)]
pub struct Inertia {
    previous: Option<StrokePoint>,
    before: Option<Point>,
    distance: f64,
    cooldown: f64,
}
impl Inertia {
    pub fn append(&mut self, p: StrokePoint, c: &InertiaSettings, diameter: f32, spacing: f32, control: f32) -> Vec<(StrokePoint, f32, f32)> {
        let Some(previous) = self.previous else {
            self.previous = Some(p);
            self.before = Some(Point::new(p.x, p.y));
            return Vec::new();
        };
        let raw = self.before.unwrap_or(Point::new(previous.x, previous.y));
        let (dx, dy) = (p.x - previous.x, p.y - previous.y);
        let travel = dx.hypot(dy);
        if !travel.is_finite() {
            return Vec::new();
        }
        if travel <= 0.000001 {
            self.previous = Some(p);
            return Vec::new();
        }
        let starting = self.distance;
        self.distance = (self.distance + travel).min(1e9);
        self.cooldown = (self.cooldown - travel).max(0.);
        self.before = Some(Point::new(previous.x, previous.y));
        self.previous = Some(p);
        if !c.enabled || c.amount <= 0. {
            return Vec::new();
        }
        let (old_x, old_y) = (previous.x - raw.x, previous.y - raw.y);
        let old_length = old_x.hypot(old_y);
        let step = f64::from(spacing.clamp(1., 1e6));
        if old_length <= 0.000001 || self.distance < f64::from(c.min_distance.max(0.)).max(step * 1.25) || self.cooldown > 0.000001 {
            return Vec::new();
        }
        let (ux, uy) = (old_x / old_length, old_y / old_length);
        if ux * dx / travel + uy * dy / travel >= 0.3 {
            return Vec::new();
        }
        let weight = if c.control == Control::Off { 1. } else { f64::from(control.clamp(0., 1.)) };
        let distance = (step * 8.).max(f64::from(diameter.max(0.001)) * 10.) * f64::from(c.amount.clamp(0., 1.)) * weight;
        if distance <= 0.000001 || previous.pressure <= 0.0001 {
            return Vec::new();
        }
        self.cooldown = distance;
        let count = (distance / step).ceil().min(50000.) as usize;
        (1..=count)
            .map(|i| {
                let offset = i as f64 * step;
                let scale = (1. - 0.6 * (offset / distance).min(1.)) as f32;
                (
                    StrokePoint { x: previous.x + ux * offset, y: previous.y + uy * offset, pressure: previous.pressure.clamp(0., 1.) * scale, ..previous },
                    (-uy).atan2(ux) as f32,
                    (starting + offset) as f32,
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_offsets_are_independent_and_dont_append_a_tail() {
        let c =
            MotionSettings { enabled: true, guide_mode: GuideMode::Anchor, anchor_point_x: 1., anchor_delay: 0.8, anchor_smooth: 0.5, ..Default::default() };
        let mut a = Motion::default();
        let mut b = Motion::default();
        let p = StrokePoint::new(50., 50., 1.);
        let first = a.resolve(p, &c, 20.);
        assert_eq!((first.x, first.y), (40., 50.));
        let q = StrokePoint::new(80., 50., 1.);
        let moved = a.resolve(q, &c, 20.);
        assert!(moved.x < 70.);
        assert_eq!(b.resolve(q, &MotionSettings::default(), 20.), q);
    }

    #[test]
    fn stroke_smoothing_follows_the_guide_off_ema() {
        // Guide off: C3's strokeSmoothingLevel eases the point towards the input by
        // alpha = max(0.02, 1 - smoothing * 0.85), and leaves pressure alone.
        let mut motion = Motion::default();
        let settings = MotionSettings { enabled: true, smoothing: 0.5, ..Default::default() };
        let first = motion.resolve(StrokePoint::new(10.0, 20.0, 0.7), &settings, 20.0);
        assert_eq!((first.x, first.y, first.pressure), (10.0, 20.0, 0.7));
        let second = motion.resolve(StrokePoint::new(150.0, 40.0, 0.2), &settings, 20.0);
        let alpha = 1.0 - 0.5 * 0.85;
        assert!((second.x - (10.0 + 140.0 * alpha)).abs() < 1e-3, "{}", second.x);
        assert!((second.y - (20.0 + 20.0 * alpha)).abs() < 1e-3, "{}", second.y);
        assert_eq!(second.pressure, 0.2, "smoothing never rewrites pressure");
    }

    #[test]
    fn anchor_mode_uses_anchor_smooth_and_skips_stroke_smoothing() {
        // With 定位 on, strokeSmoothingLevel is inert; anchorSmooth drives the guide EMA.
        let base = MotionSettings {
            enabled: true,
            guide_mode: GuideMode::Anchor,
            anchor_smooth: 0.5,
            smoothing: 0.0,
            ..Default::default()
        };
        let smoothed = MotionSettings { smoothing: 1.0, ..base.clone() };
        let run = |settings: &MotionSettings| {
            let mut m = Motion::default();
            m.resolve(StrokePoint::new(0.0, 0.0, 1.0), settings, 20.0);
            m.resolve(StrokePoint::new(100.0, 0.0, 1.0), settings, 20.0)
        };
        let a = run(&base);
        let b = run(&smoothed);
        assert_eq!((a.x, a.y), (b.x, b.y), "anchor mode ignores stroke smoothing");
        // anchorSmooth 0.5: base follows by max(0.02, 1 - 0.5 * 0.85) = 0.575.
        assert!((a.x - 57.5).abs() < 1e-3, "{}", a.x);
    }

    #[test]
    fn anchor_directional_offset_eases_with_a_deadzone() {
        let settings = MotionSettings {
            enabled: true,
            guide_mode: GuideMode::Anchor,
            anchor_delay: 0.8,
            anchor_smooth: 0.5,
            ..Default::default()
        };
        let mut m = Motion::default();
        m.resolve(StrokePoint::new(50.0, 50.0, 1.0), &settings, 20.0);
        // Move 30 px right: stable direction becomes (1, 0); the offset eases by alpha 0.245,
        // not jumping to the full radius * delay * 1.25 = 10 px.
        let moved = m.resolve(StrokePoint::new(80.0, 50.0, 1.0), &settings, 20.0);
        let base_x = 50.0 + (80.0 - 50.0) * (1.0 - 0.5 * 0.85);
        let expected_x = base_x - 10.0 * (0.42 - 0.5 * 0.35);
        assert!((moved.x - expected_x).abs() < 1e-3, "{} vs {expected_x}", moved.x);
        assert_eq!(moved.pressure, 1.0);
    }

    #[test]
    fn pressure_controls_anchor_delay() {
        let settings = MotionSettings {
            enabled: true,
            guide_mode: GuideMode::Anchor,
            anchor_delay: 0.8,
            anchor_delay_pressure_enabled: true,
            ..Default::default()
        };
        let run = |pressure: f32| {
            let mut m = Motion::default();
            m.resolve(StrokePoint::new(0.0, 0.0, pressure), &settings, 20.0);
            m.resolve(StrokePoint::new(30.0, 0.0, pressure), &settings, 20.0).x
        };
        // Low pressure keeps the full anchor delay (more lag); full pressure cancels it.
        let light = run(0.0);
        let heavy = run(1.0);
        assert!(light < heavy - 1.0, "light {light} heavy {heavy}");
        assert!((heavy - 30.0).abs() < 1e-6, "no delay at full pressure: {heavy}");
    }

    #[test]
    fn ineffective_motion_and_zero_tilt_delay_leave_points_untouched() {
        let mut motion = Motion::default();
        let off = MotionSettings { enabled: true, smoothing: 1.0, ..Default::default() };
        for point in [StrokePoint::new(10.0, 20.0, 0.7), StrokePoint::new(150.0, 40.0, 0.4)] {
            // Guide off with stroke smoothing is active (C3); anchor mode without any anchor
            // parameter and without tilt delay is a passthrough.
            let anchor = MotionSettings { guide_mode: GuideMode::Anchor, ..off.clone() };
            assert_eq!(motion.resolve(point, &anchor, 20.0), point);
        }
        let tilt_only = MotionSettings { enabled: true, tilt_delay: 0.0, ..Default::default() };
        let with_tilt = StrokePoint { tilt_x: 12.0, tilt_y: 7.0, ..StrokePoint::new(3.0, 4.0, 0.5) };
        assert_eq!(motion.resolve(with_tilt, &tilt_only, 20.0), with_tilt);
        assert_eq!(motion.resolve(with_tilt, &MotionSettings::default(), 20.0), with_tilt);
    }

    #[test]
    fn inertia_only_branches_at_turns_and_has_a_distance_cooldown() {
        let c = InertiaSettings { enabled: true, amount: 0.5, ..Default::default() };
        let mut state = Inertia::default();
        assert!(state.append(StrokePoint::new(0., 0., 1.), &c, 10., 2., 1.).is_empty());
        assert!(state.append(StrokePoint::new(20., 0., 1.), &c, 10., 2., 1.).is_empty());
        let branch = state.append(StrokePoint::new(20., 20., 1.), &c, 10., 2., 1.);
        assert_eq!(branch.len(), 25);
        assert!(branch.iter().all(|(p, _, _)| p.y == 0. && p.x > 20.));
        assert!((branch.last().unwrap().0.pressure - 0.4).abs() < 1e-6);
        assert!(state.append(StrokePoint::new(10., 20., 1.), &c, 10., 2., 1.).is_empty());
    }
}