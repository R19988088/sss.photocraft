//! ProCraft's carried window as the mixing backend: what a dab picks up travels with the brush,
//! a light dab never clears what is already there, and laying a colour lays that colour.
//!
//! Skips, with a message, when there is no adapter or device; a WGSL error still fails everywhere.

use photocraft_geom::{Point, Rect};
use photocraft_gpu::smudge_slot;
use photocraft_paint::stamp::{DabMix, MixDab, MixFrame, MixParams, MixSlot};
use photocraft_paint::Dab;

const SIDE: i32 = 64;
const CH: usize = 4;
const RADIUS: f32 = 8.0;

/// A canvas with paint already on it: a blue wash that gets redder to the right, so where a dab
/// took its paint from is readable off the colour it leaves.
fn canvas() -> Vec<f32> {
    let mut px = Vec::with_capacity((SIDE * SIDE) as usize * CH);
    for y in 0..SIDE {
        for x in 0..SIDE {
            px.push(x as f32 / SIDE as f32 * 0.8);
            px.push(y as f32 / SIDE as f32 * 0.2);
            px.push(0.9);
            px.push(1.0);
        }
    }
    px
}

fn rect(cx: f32, cy: f32) -> Rect {
    let r = RADIUS.ceil() as i32 + 2;
    Rect::new(cx.floor() as i32 - r, cy.floor() as i32 - r, cx.floor() as i32 + r, cy.floor() as i32 + r)
}

fn coverage(rect: Rect, cx: f32, cy: f32) -> Vec<f32> {
    let mut cov = Vec::with_capacity((rect.width() * rect.height()) as usize);
    for y in rect.y0..rect.y1 {
        for x in rect.x0..rect.x1 {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            cov.push((1.0 - d / RADIUS).clamp(0.0, 1.0));
        }
    }
    cov
}

fn params(shift: [f32; 2], amount: f32, laying: f32, tint_weight: f32) -> MixParams {
    MixParams {
        shift,
        amount,
        carried: 1.0,
        tint: [0.9, 0.1, 0.1],
        tint_weight,
        colour: [0.9, 0.1, 0.1],
        flow: 1.0,
        ceiling: 1.0,
        laying,
        smudge_only: 0.0,
    }
}

fn mix_dab(cx: f32, cy: f32, paint: MixParams) -> MixDab {
    let r = rect(cx, cy);
    MixDab {
        rect: r,
        paint,
        dab: Some(Dab::round(Point::new(cx as f64, cy as f64), RADIUS, 1.0)),
        coverage: coverage(r, cx, cy),
    }
}

fn pixel(pixels: &[f32], x: i32, y: i32) -> [f32; 4] {
    let o = (y * SIDE + x) as usize * CH;
    [pixels[o], pixels[o + 1], pixels[o + 2], pixels[o + 3]]
}

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    _lock: std::sync::MutexGuard<'static, ()>,
}

fn gpu() -> Option<Gpu> {
    let lock = crate::GPU_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let required = std::env::var_os("WGPU_BACKEND").is_some();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) {
        Ok(a) => a,
        Err(e) => {
            assert!(!required, "WGPU_BACKEND is set but has no adapter: {e}");
            eprintln!("skipping smudge GPU tests: no adapter ({e})");
            return None;
        }
    };
    let (device, queue) = match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) {
        Ok(d) => d,
        Err(e) => {
            assert!(!required, "WGPU_BACKEND is set but {} has no device: {e}", adapter.get_info().name);
            eprintln!("skipping smudge GPU tests: no device");
            return None;
        }
    };
    Some(Gpu { device, queue, _lock: lock })
}

fn run(backend: &dyn DabMix, lane: u64, pixels: &mut Vec<f32>, dabs: &[MixDab], upload: bool) {
    let area = Rect::new(0, 0, SIDE, SIDE);
    let changed = dabs.iter().fold(Rect::EMPTY, |r, d| r.union(&d.rect.intersect(&area)));
    let snapshot = pixels.clone();
    let current = pixels.clone();
    let mut frame = MixFrame {
        lane,
        region: area,
        channels: CH,
        pixels,
        snapshot: &snapshot,
        current: &current,
        upload,
        changed,
        dabs,
    };
    assert!(backend.mix(&mut frame), "the backend refused the frame");
}

/// Laying the brush colour puts it down; nothing of the carried window stands in its way.
#[test]
fn a_laid_dab_lays_the_brush_colour() {
    let Some(gpu) = gpu() else { return };
    let slot: MixSlot = smudge_slot(gpu.device.clone(), gpu.queue.clone());
    let Some(backend) = slot.backend() else { panic!("smudge_slot is empty") };
    let mut pixels = canvas();
    let dabs = [mix_dab(32.0, 32.0, params([0.0, 0.0], 1.0, 1.0, 0.0))];
    run(backend, 1, &mut pixels, &dabs, true);
    let at = pixel(&pixels, 32, 32);
    assert!((at[0] - 0.9).abs() < 0.02, "the laid colour is {at:?}, not the brush's red");
    assert!(at[2] < 0.15, "the canvas blue is still showing at {at:?}");
}

/// A carrying dab moves the paint it lifted by the pen's travel: the colour at the dab's middle is
/// the canvas from where it picked up, not from where it now is.
#[test]
fn a_carrying_dab_drags_the_paint_it_lifted() {
    let Some(gpu) = gpu() else { return };
    let slot: MixSlot = smudge_slot(gpu.device.clone(), gpu.queue.clone());
    let Some(backend) = slot.backend() else { panic!("smudge_slot is empty") };
    let mut pixels = canvas();
    let from = pixel(&pixels, 26, 32);
    let dabs = [mix_dab(32.0, 32.0, params([6.0, 0.0], 1.0, 0.0, 0.0))];
    run(backend, 2, &mut pixels, &dabs, true);
    let at = pixel(&pixels, 32, 32);
    // The window is read 6 pixels to the left and laid where the dab is: the blue there is what
    // the dab must show, its red mixed towards the brush's by the deposit's lean only.
    assert!(at[0] < from[0] + 0.12, "the dab left {at:?}, not the paint it lifted from {from:?}");
    assert!(at[2] > 0.7, "the carried blue is gone at {at:?}");
}

/// A light dab only leans the pixel: it never takes away the paint the stroke already put there.
#[test]
fn a_light_dab_keeps_what_is_there() {
    let Some(gpu) = gpu() else { return };
    let slot: MixSlot = smudge_slot(gpu.device.clone(), gpu.queue.clone());
    let Some(backend) = slot.backend() else { panic!("smudge_slot is empty") };
    let mut pixels = canvas();
    let before = pixel(&pixels, 32, 32);
    let dabs = [mix_dab(32.0, 32.0, params([2.0, 0.0], 0.03, 0.0, 0.0))];
    run(backend, 3, &mut pixels, &dabs, true);
    let at = pixel(&pixels, 32, 32);
    let moved = (at[0] - before[0]).abs() + (at[1] - before[1]).abs() + (at[2] - before[2]).abs();
    assert!(moved < 0.08, "a light dab moved the pixel by {moved}: {before:?} -> {at:?}");
}

/// What the first dab picked up is carried into the second: the paint travels with the brush
/// instead of being re-read from the layer under each dab.
#[test]
fn the_second_dab_carries_what_the_first_picked_up() {
    let Some(gpu) = gpu() else { return };
    let slot: MixSlot = smudge_slot(gpu.device.clone(), gpu.queue.clone());
    let Some(backend) = slot.backend() else { panic!("smudge_slot is empty") };
    let mut pixels = canvas();
    let lifted = pixel(&pixels, 24, 32);
    let first = mix_dab(24.0, 32.0, params([0.0, 0.0], 1.0, 0.0, 0.0));
    run(backend, 4, &mut pixels, std::slice::from_ref(&first), true);
    // A second dab 12 pixels on, with no travel of its own: the window still holds what the first
    // lifted (the blue at x = 24), so the paint it lays is that, not the canvas under it.
    let second = mix_dab(36.0, 32.0, params([0.0, 0.0], 1.0, 0.0, 0.0));
    run(backend, 4, &mut pixels, std::slice::from_ref(&second), false);
    let at = pixel(&pixels, 36, 32);
    assert!(at[2] > 0.7, "the second dab's blue is gone at {at:?} (lifted {lifted:?})");
    assert!(at[0] < 0.5, "the second dab took the canvas under it ({at:?}), not what it carried");
}
