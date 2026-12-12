//! The GPU mixing backend against the same lay written out on the CPU: premultiplied
//! `dst = mix(dst, paint, coverage · deposit)`, dab after dab. Skips, with a message, when there is
//! no adapter or device; a WGSL error still fails everywhere.

use photocraft_geom::Rect;
use photocraft_gpu::transport_slot;
use photocraft_paint::stamp::{DabMix, MixDab, MixFrame, MixParams, MixSlot};

const SIDE: i32 = 48;
const CH: usize = 4;
const DABS: [(f32, f32); 2] = [(16.0, 24.0), (26.0, 24.0)];
const RADIUS: f32 = 10.0;
const DEPOSIT: f32 = 1.0;
const TOL: f32 = 1e-4;

fn base() -> Vec<f32> {
    let mut px = Vec::with_capacity((SIDE * SIDE) as usize * CH);
    for y in 0..SIDE {
        for x in 0..SIDE {
            px.push(x as f32 / SIDE as f32);
            px.push(y as f32 / SIDE as f32);
            px.push(0.5);
            px.push(1.0);
        }
    }
    px
}

fn dab_rect(cx: f32, cy: f32) -> Rect {
    let r = RADIUS.ceil() as i32 + 1;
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

fn paint(i: usize) -> MixParams {
    let colour = if i == 0 { [0.9, 0.1, 0.1] } else { [0.1, 0.2, 0.9] };
    MixParams {
        shift: if i == 0 { [2.0, 0.0] } else { [0.0, 3.0] },
        amount: 1.0,
        carried: 1.0,
        tint: colour,
        tint_weight: 0.5,
        colour,
        flow: 1.0,
        ceiling: 1.0,
        laying: 0.0,
        smudge_only: 0.0,
    }
}

fn mix_dabs() -> Vec<MixDab> {
    DABS.iter()
        .enumerate()
        .map(|(i, &(cx, cy))| {
            let rect = dab_rect(cx, cy);
            MixDab { rect, paint: paint(i), dab: None, coverage: coverage(rect, cx, cy) }
        })
        .collect()
}

/// The same transport and deposit the shader runs, dab after dab, written out independently here.
fn expected(pixels: &mut [f32], snapshot: &[f32], dabs: &[MixDab], region: Rect) -> Rect {
    let mut changed = Rect::EMPTY;
    for dab in dabs {
        let rect = dab.rect.intersect(&region);
        if rect.is_empty() {
            continue;
        }
        let w = (dab.rect.x1 - dab.rect.x0) as usize;
        for y in rect.y0..rect.y1 {
            for x in rect.x0..rect.x1 {
                let c = dab.coverage[(y - dab.rect.y0) as usize * w + (x - dab.rect.x0) as usize];
                if c <= 0.0 {
                    continue;
                }
                let o = (y * SIDE + x) as usize * CH;
                let dst = [pixels[o], pixels[o + 1], pixels[o + 2], pixels[o + 3]];
                let base = [snapshot[o], snapshot[o + 1], snapshot[o + 2], snapshot[o + 3]];
                let sample = |px: f32, py: f32| -> [f32; 4] {
                    let fx = px.clamp(0.0, (SIDE - 1) as f32);
                    let fy = py.clamp(0.0, (SIDE - 1) as f32);
                    let x0 = fx.floor() as i32;
                    let y0 = fy.floor() as i32;
                    let x1 = (x0 + 1).min(SIDE - 1);
                    let y1 = (y0 + 1).min(SIDE - 1);
                    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
                    let at = |x: i32, y: i32| {
                        let o = ((y * SIDE) + x) as usize * CH;
                        [snapshot[o], snapshot[o + 1], snapshot[o + 2], snapshot[o + 3]]
                    };
                    let (c00, c10) = (at(x0, y0), at(x1, y0));
                    let (c01, c11) = (at(x0, y1), at(x1, y1));
                    let mut out = [0.0f32; 4];
                    for i in 0..4 {
                        let top = c00[i] + (c10[i] - c00[i]) * tx;
                        let bottom = c01[i] + (c11[i] - c01[i]) * tx;
                        out[i] = top + (bottom - top) * ty;
                    }
                    out
                };
                let moved = sample(x as f32 + 0.5 - dab.paint.shift[0], y as f32 + 0.5 - dab.paint.shift[1]);
                let laid = photocraft_paint::sai_mix::transport(dst, moved, (c * dab.paint.amount).clamp(0.0, 1.0), dab.paint.carried);
                let tinted = photocraft_paint::sai_mix::tint(laid, dab.paint.tint, (c * dab.paint.tint_weight).clamp(0.0, 1.0));
                let out = if dab.paint.smudge_only > 0.5 {
                    tinted
                } else {
                    photocraft_paint::sai_mix::deposit(tinted, base, dab.paint.colour, c, dab.paint.flow, dab.paint.ceiling)
                };
                pixels[o] = out[0];
                pixels[o + 1] = out[1];
                pixels[o + 2] = out[2];
                pixels[o + 3] = out[3];
            }
        }
        changed = changed.union(&rect);
    }
    changed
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
            eprintln!("skipping mixing GPU tests: no adapter ({e})");
            return None;
        }
    };
    let (device, queue) = match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) {
        Ok(d) => d,
        Err(e) => {
            assert!(!required, "WGPU_BACKEND is set but {} has no device: {e}", adapter.get_info().name);
            eprintln!("skipping mixing GPU tests: no device");
            return None;
        }
    };
    Some(Gpu { device, queue, _lock: lock })
}

#[test]
fn the_gpu_lays_the_paint_it_is_given() {
    let Some(gpu) = gpu() else { return };
    let mut pixels = base();
    let mut want = base();
    let dabs = mix_dabs();
    let snapshot = base();
    let changed = expected(&mut want, &snapshot, &dabs, Rect::new(0, 0, SIDE, SIDE));

    let slot: MixSlot = transport_slot(gpu.device.clone(), gpu.queue.clone());
    let Some(backend) = slot.backend() else { panic!("transport_slot is empty") };
    let mut frame = MixFrame {
        lane: 7,
        region: Rect::new(0, 0, SIDE, SIDE),
        channels: CH,
        pixels: &mut pixels,
        snapshot: &snapshot,
        current: &snapshot,
        upload: true,
        changed,
        dabs: &dabs,
    };
    assert!(backend.mix(&mut frame), "the backend refused the frame");

    let mut worst = 0.0f32;
    let mut at = (0, 0);
    for y in 0..SIDE {
        for x in 0..SIDE {
            if !(changed.x0..changed.x1).contains(&x) || !(changed.y0..changed.y1).contains(&y) {
                continue;
            }
            let o = (y * SIDE + x) as usize * CH;
            for ch in 0..CH {
                let d = (pixels[o + ch] - want[o + ch]).abs();
                if d > worst {
                    worst = d;
                    at = (x, y);
                }
            }
        }
    }
    assert!(worst <= TOL, "gpu and cpu disagree by {worst} at {at:?}");
}

#[test]
fn a_second_frame_lays_over_the_first() {
    let Some(gpu) = gpu() else { return };
    let slot: MixSlot = transport_slot(gpu.device.clone(), gpu.queue.clone());
    let Some(backend) = slot.backend() else { panic!("transport_slot is empty") };
    let region = Rect::new(0, 0, SIDE, SIDE);
    let all = mix_dabs();

    let mut two = base();
    for (k, dab) in all.iter().enumerate() {
        let slot_snapshot = base();
        let mut frame = MixFrame {
            lane: 11,
            region,
            channels: CH,
            pixels: &mut two,
            snapshot: &slot_snapshot,
            current: &slot_snapshot,
            upload: k == 0,
            changed: dab.rect.intersect(&region),
            dabs: std::slice::from_ref(dab),
        };
        assert!(backend.mix(&mut frame), "the backend refused frame {k}");
    }

    let mut once = base();
    let once_snapshot = base();
    let mut frame = MixFrame {
        lane: 12,
        region,
        channels: CH,
        pixels: &mut once,
        snapshot: &once_snapshot,
        current: &once_snapshot,
        upload: true,
        changed: Rect::new(0, 0, SIDE, SIDE),
        dabs: &all,
    };
    assert!(backend.mix(&mut frame), "the backend refused the whole frame");

    let mut worst = 0.0f32;
    for (a, b) in two.iter().zip(once.iter()) {
        worst = worst.max((a - b).abs());
    }
    assert!(worst <= TOL, "one frame and two frames disagree by {worst}");
}

/// A stroke that starts anywhere but the canvas corner: the working region's origin is then not
/// (0,0), and every readback offset has to be taken relative to it.
#[test]
fn a_region_that_does_not_start_at_the_corner() {
    let Some(gpu) = gpu() else { return };
    let slot: MixSlot = transport_slot(gpu.device.clone(), gpu.queue.clone());
    let Some(backend) = slot.backend() else { panic!("transport_slot is empty") };
    let region = Rect::new(40, 40, 40 + SIDE, 40 + SIDE);
    let mut px = base();
    let before = px.clone();
    let dabs = mix_dabs().into_iter().map(|d| shift(d, 40, 40)).collect::<Vec<_>>();
    let offset_snapshot = base();
    let mut frame = MixFrame {
        lane: 41,
        region,
        channels: CH,
        pixels: &mut px,
        snapshot: &offset_snapshot,
        current: &offset_snapshot,
        upload: true,
        changed: region,
        dabs: &dabs,
    };
    assert!(backend.mix(&mut frame), "the backend refused an offset region");
    let mut touched = 0;
    for (a, b) in px.iter().zip(before.iter()) {
        if (a - b).abs() > 1e-4 {
            touched += 1;
        }
    }
    assert!(touched > 0, "the offset frame changed nothing");
}

fn shift(mut dab: MixDab, dx: i32, dy: i32) -> MixDab {
    dab.rect = Rect::new(dab.rect.x0 + dx, dab.rect.y0 + dy, dab.rect.x1 + dx, dab.rect.y1 + dy);
    dab
}

#[test]
fn a_lane_survives_a_region_that_shrinks_and_grows() {
    let Some(gpu) = gpu() else { return };
    let slot: MixSlot = transport_slot(gpu.device.clone(), gpu.queue.clone());
    let Some(backend) = slot.backend() else { panic!("transport_slot is empty") };
    let dabs = mix_dabs();
    for side in [SIDE, SIDE * 2, SIDE, SIDE * 3] {
        let region = Rect::new(0, 0, side, side);
        let mut px = vec![0.25f32; (side * side) as usize * CH];
        let lane_snapshot = vec![0.25f32; (side * side) as usize * CH];
        let mut frame = MixFrame {
            lane: 31,
            region,
            channels: CH,
            pixels: &mut px,
            snapshot: &lane_snapshot,
            current: &lane_snapshot,
            upload: true,
            changed: region,
            dabs: &dabs,
        };
        assert!(backend.mix(&mut frame), "the backend refused a {side}px region");
    }
}
