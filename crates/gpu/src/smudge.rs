//! ProCraft's smudge, carried into PhotoCraft's dab stream.
//!
//! The brush keeps a square window of cells it carries paint in (`carry`), re-read from the layer
//! through each dab's warp, kept `pull` of the way towards what the dab before carried, and laid
//! back through the tip's shape. This is `procraft-0.0.8-beta/crates/gpu/src/shaders/smudge.wgsl`
//! (`carry_cell`, `carried`, `deposit`) with its grain, paper, plots and wet passes left out, and
//! it replaces the old C3 transport kernel as the mixing backend: that one re-read the layer per
//! dab through a bilinear tap, so nothing ever travelled with the brush, and every frame paid a
//! full sample tile upload plus a synchronous readback for it.
//!
//! What a frame costs now: one upload of the pixels this frame's dabs can touch, `side²` cells of
//! carrying and one deposit per dab, and one readback of the changed rows. The carried window is
//! never uploaded or read back: it lives on the GPU for the whole stroke.

use std::sync::{Arc, Mutex, PoisonError};

use photocraft_geom::Rect;
use photocraft_paint::stamp::{DabMix, MixFrame};

pub const SMUDGE_SHADER: &str = include_str!("smudge.wgsl");

/// Cells a side of a lane's carried window (ProCraft's `SMUDGE_GRID`).
const GRID: u32 = 256;
/// Cells a dab may reach from the window's middle (ProCraft's `SMUDGE_REACH`).
const REACH: f32 = GRID as f32 / 2.0 - 1.0;
/// Bytes between two dabs' uniforms.
const PARAMS_SLOT: u64 = 256;
/// Dabs a frame may run at once.
const MAX_DABS: usize = 64;
/// Lanes a device keeps a carried window for.
const MAX_LANES: usize = 6;

/// One dab's numbers, as `smudge.wgsl` reads them.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    region: [f32; 4],
    bbox: [f32; 4],
    tip: [f32; 4],
    look: [f32; 4],
    drag: [f32; 4],
    paint: [f32; 4],
    window: [f32; 4],
    misc: [f32; 4],
    bias: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<Params>() as u64 <= PARAMS_SLOT);

fn storage(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    })
}

fn readback(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// `rect` cut to `region`, as `(x0, y0, x1, y1)`, or `None` when nothing of it is inside.
fn clean(rect: Rect, region: &Rect) -> Option<(i32, i32, i32, i32)> {
    let (x0, y0) = (rect.x0.max(region.x0), rect.y0.max(region.y0));
    let (x1, y1) = (rect.x1.min(region.x1), rect.y1.min(region.y1));
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1, y1))
}

/// A row of `pixels` (3 or 4 channels) widened to the `vec4` the shader reads.
fn push_row(pixels: &[f32], channels: usize, region: Rect, y: i32, x0: i32, x1: i32, out: &mut Vec<f32>) {
    let stride = region.width() as usize * channels;
    let start = (y - region.y0) as usize * stride + (x0 - region.x0) as usize * channels;
    let end = (y - region.y0) as usize * stride + (x1 - region.x0) as usize * channels;
    for px in pixels[start..end].chunks_exact(channels) {
        out.push(px[0]);
        out.push(px[1]);
        out.push(px[2]);
        out.push(if channels > 3 { px[3] } else { 1.0 });
    }
}

struct Lane {
    pixels: wgpu::Buffer,
    carried: wgpu::Buffer,
    coverage: wgpu::Buffer,
    params: wgpu::Buffer,
    staging: wgpu::Buffer,
    size: (u32, u32),
    uploaded: Option<Rect>,
    coverage_len: u64,
    staging_len: u64,
    /// The stroke whose paint this window carries; a new one starts empty.
    stroke: u64,
    /// Dabs this stroke has carried: the first one takes the whole window from the layer rather
    /// than keeping what a dab before carried (ProCraft's `kept = -1`).
    dabs: u64,
    bind: Option<wgpu::BindGroup>,
    uploads: Vec<f32>,
    uniforms: Vec<u8>,
    covers: Vec<f32>,
}

impl Lane {
    fn new(device: &wgpu::Device, bytes: u64) -> Self {
        Self {
            pixels: storage(device, "pc_smudge_pixels", bytes),
            carried: storage(device, "pc_smudge_carried", u64::from(GRID) * u64::from(GRID) * 16),
            coverage: storage(device, "pc_smudge_coverage", 4),
            params: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pc_smudge_params"),
                size: PARAMS_SLOT * MAX_DABS as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            staging: readback(device, "pc_smudge_staging", 16),
            size: (0, 0),
            uploaded: None,
            coverage_len: 1,
            staging_len: 16,
            stroke: 0,
            dabs: 0,
            bind: None,
            uploads: Vec::new(),
            uniforms: Vec::new(),
            covers: Vec::new(),
        }
    }
}

struct State {
    layout: wgpu::BindGroupLayout,
    carry: wgpu::ComputePipeline,
    deposit: wgpu::ComputePipeline,
}

pub struct GpuSmudge {
    device: wgpu::Device,
    queue: wgpu::Queue,
    state: Arc<Mutex<Option<State>>>,
    lanes: Arc<Mutex<Vec<(u64, Lane)>>>,
}

impl GpuSmudge {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        Self {
            device,
            queue,
            state: Arc::new(Mutex::new(None)),
            lanes: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn build(&self) -> Option<State> {
        let shader = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("pc_smudge"), source: wgpu::ShaderSource::Wgsl(SMUDGE_SHADER.into()) });
        let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pc_smudge_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: std::num::NonZeroU64::new(std::mem::size_of::<Params>() as u64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let pipeline_layout = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pc_smudge_pipelines"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let make = |entry: &str, label: &str| {
            self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                module: &shader,
                entry_point: Some(entry),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            })
        };
        Some(State {
            layout,
            carry: make("cs_carry", "pc_smudge_carry"),
            deposit: make("cs_deposit", "pc_smudge_deposit"),
        })
    }
}

impl DabMix for GpuSmudge {
    fn mix(&self, frame: &mut MixFrame<'_>) -> bool {
        let (w, h) = (frame.region.width(), frame.region.height());
        if w == 0 || h == 0 || frame.dabs.is_empty() || frame.dabs.len() > MAX_DABS {
            return false;
        }
        let channels = frame.channels;
        if channels != 3 && channels != 4 {
            return false;
        }
        let count = u64::from(w) * u64::from(h);
        let want = (count as usize).saturating_mul(channels);
        if frame.pixels.len() != want {
            return false;
        }
        let Some(changed) = clean(frame.changed, &frame.region) else { return true };

        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.is_none() {
            *state = self.build();
        }
        let Some(state) = state.as_ref() else { return false };

        let bytes = count * 16;
        let mut lanes = self.lanes.lock().unwrap_or_else(PoisonError::into_inner);
        if !lanes.iter().any(|(id, _)| *id == frame.lane) {
            if lanes.len() >= MAX_LANES {
                lanes.remove(0);
            }
            lanes.push((frame.lane, Lane::new(&self.device, bytes)));
        }
        let lane = match lanes.iter_mut().find(|(id, _)| *id == frame.lane) {
            Some((_, lane)) => lane,
            None => return false,
        };
        if lane.size != (w as u32, h as u32) || lane.pixels.size() < bytes {
            lane.size = (w as u32, h as u32);
            lane.pixels = storage(&self.device, "pc_smudge_pixels", bytes);
            lane.uploaded = None;
            lane.bind = None;
        }
        let region = frame.region;
        if lane.stroke != frame.lane {
            // a stroke starts with an empty window: nothing of another stroke is carried over
            lane.stroke = frame.lane;
            lane.dabs = 0;
            let blank = vec![0u8; u64::from(GRID) as usize * u64::from(GRID) as usize * 16];
            self.queue.write_buffer(&lane.carried, 0, &blank);
        }

        // What this frame must put on the GPU: the whole region when it has just appeared or the
        // renderer says so, the strips a grown one added, and always the pixels this frame's dabs
        // can touch (the layer side of the carried window is read from them).
        let mut drawn = Rect::EMPTY;
        for dab in frame.dabs {
            if let Some((x0, y0, x1, y1)) = clean(dab.rect, &region) {
                drawn = drawn.union(&Rect::new(x0, y0, x1, y1));
            }
        }
        let previous = lane.uploaded;
        let grown = previous.filter(|old| old.contains_rect(&region));
        let mut fresh = false;
        if previous.is_none() || frame.upload || (grown.is_none() && previous != Some(region)) {
            let mut widened = Vec::with_capacity((want / channels).max(1));
            for px in frame.pixels.chunks_exact(channels) {
                widened.push(px[0]);
                widened.push(px[1]);
                widened.push(px[2]);
                widened.push(if channels > 3 { px[3] } else { 1.0 });
            }
            self.queue.write_buffer(&lane.pixels, 0, bytemuck::cast_slice(&widened));
            fresh = true;
        } else if let Some(old) = grown.filter(|old| *old != region) {
            let mut up = std::mem::take(&mut lane.uploads);
            for (y0, y1) in [(region.y0, old.y0), (old.y1, region.y1)] {
                if y1 <= y0 {
                    continue;
                }
                up.clear();
                for y in y0..y1 {
                    push_row(frame.pixels, channels, region, y, region.x0, region.x1, &mut up);
                }
                let at = (y0 - region.y0) as u64 * u64::from(w) * 16;
                self.queue.write_buffer(&lane.pixels, at, bytemuck::cast_slice(&up));
            }
            for (x0, x1) in [(region.x0, old.x0), (old.x1, region.x1)] {
                if x1 <= x0 {
                    continue;
                }
                for y in old.y0..old.y1 {
                    up.clear();
                    push_row(frame.pixels, channels, region, y, x0, x1, &mut up);
                    let at = ((y - region.y0) as u64 * u64::from(w) + (x0 - region.x0) as u64) * 16;
                    self.queue.write_buffer(&lane.pixels, at, bytemuck::cast_slice(&up));
                }
            }
            lane.uploads = up;
        }
        if !fresh {
            let mut up = std::mem::take(&mut lane.uploads);
            for y in drawn.y0..drawn.y1 {
                up.clear();
                push_row(frame.pixels, channels, region, y, drawn.x0, drawn.x1, &mut up);
                let at = ((y - region.y0) as u64 * u64::from(w) + (drawn.x0 - region.x0) as u64) * 16;
                self.queue.write_buffer(&lane.pixels, at, bytemuck::cast_slice(&up));
            }
            lane.uploads = up;
        }
        lane.uploaded = Some(region);

        let mut table = 0u64;
        let mut uniforms = std::mem::take(&mut lane.uniforms);
        uniforms.clear();
        uniforms.resize(frame.dabs.len() * PARAMS_SLOT as usize, 0);
        let mut covers = std::mem::take(&mut lane.covers);
        covers.clear();
        let mut live: Vec<(usize, (i32, i32, i32, i32))> = Vec::new();
        for (i, dab) in frame.dabs.iter().enumerate() {
            let Some(rect) = clean(dab.rect, &region) else { continue };
            let cw = (rect.2 - rect.0) as usize;
            let rows = (rect.3 - rect.1) as usize;
            if dab.coverage.len() < cw * rows || cw == 0 || rows == 0 {
                continue;
            }
            let at = covers.len();
            covers.resize(at + cw * rows, 0.0);
            let source = dab.rect.width() as usize;
            for y in 0..rows {
                let from = (rect.1 + y as i32 - dab.rect.y0) as usize * source + (rect.0 - dab.rect.x0) as usize;
                covers[at + y * cw..at + y * cw + cw].copy_from_slice(&dab.coverage[from..from + cw]);
            }
            let p = dab.paint;
            let radius = dab.dab.as_ref().map_or(1.0, |d| d.radius).max(0.5);
            let roundness = dab.dab.as_ref().map_or(1.0, |d| d.roundness).clamp(0.05, 1.0);
            let reach = radius + 1.0;
            let scale = (reach / REACH).max(1.0);
            let half = ((reach / scale).ceil() as i32).clamp(1, REACH as i32);
            let center = dab.dab.as_ref().map_or([0.0f32, 0.0f32], |d| [d.center.x as f32, d.center.y as f32]);
            let anchor = if scale <= 1.0 { [center[0].floor(), center[1].floor()] } else { center };
            let angle = dab.dab.as_ref().map_or(0.0, |d| d.angle);
            let hardness = dab.dab.as_ref().map_or(1.0, |d| d.hardness).clamp(0.0, 1.0);
            let alpha = dab.dab.as_ref().map_or(1.0, |d| d.alpha).clamp(0.0, 1.0);
            // ProCraft's `NEW_SMUDGE_PULL` through its `^0.125`: a brush that carries at all
            // carries nearly all of what it picked up, so the paint stays coherent instead of
            // being re-read half from the layer each dab. The stroke's first dab takes the whole
            // window from the layer (`kept = -1`), as ProCraft's does.
            let first = lane.dabs == 0 && live.is_empty();
            let pull = 0.96f32;
            let kept = if first { -1.0 } else { half as f32 };
            let laying = p.laying.clamp(0.0, 1.0);
            let params = Params {
                region: [region.x0 as f32, region.y0 as f32, w as f32, h as f32],
                bbox: [rect.0 as f32, rect.1 as f32, rect.2 as f32, rect.3 as f32],
                tip: [anchor[0] + 0.5, anchor[1] + 0.5, radius, roundness],
                look: [angle, hardness, alpha, p.amount.clamp(0.0, 1.0)],
                drag: [p.shift[0], p.shift[1], pull, kept],
                paint: [p.tint[0], p.tint[1], p.tint[2], p.tint_weight.clamp(0.0, 1.0)],
                window: [anchor[0], anchor[1], scale, half as f32],
                misc: [GRID as f32, laying, table as f32, p.ceiling.clamp(0.0, 1.0)],
                // Laying the brush colour takes it whole; a carrying dab only leans its way, the
                // paint it lays being what the window carries.
                bias: [p.colour[0], p.colour[1], p.colour[2], p.flow.clamp(0.0, 1.0) * (0.1 + 0.9 * laying)],
            };
            let slot = i * PARAMS_SLOT as usize;
            uniforms[slot..slot + std::mem::size_of::<Params>()].copy_from_slice(bytemuck::bytes_of(&params));
            table += (cw * rows) as u64;
            live.push((i, rect));
            lane.dabs += 1;
        }
        if live.is_empty() {
            lane.uniforms = uniforms;
            lane.covers = covers;
            return true;
        }
        self.queue.write_buffer(&lane.params, 0, &uniforms[..frame.dabs.len() * PARAMS_SLOT as usize]);
        if table > lane.coverage_len {
            lane.coverage = storage(&self.device, "pc_smudge_coverage", table * 4);
            lane.coverage_len = table;
            lane.bind = None;
        }
        self.queue.write_buffer(&lane.coverage, 0, bytemuck::cast_slice(&covers[..table as usize]));

        if lane.bind.is_none() {
            lane.bind = Some(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pc_smudge_bind"),
                layout: &state.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &lane.params,
                            offset: 0,
                            size: std::num::NonZeroU64::new(std::mem::size_of::<Params>() as u64),
                        }),
                    },
                    wgpu::BindGroupEntry { binding: 1, resource: lane.pixels.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: lane.carried.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: lane.coverage.as_entire_binding() },
                ],
            }));
        }
        let Some(bind) = lane.bind.as_ref() else { return false };

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pc_smudge_frame") });
        for (slot, rect) in &live {
            let offset = (*slot as u32) * PARAMS_SLOT as u32;
            if let Some(dab) = frame.dabs.get(*slot) {
                if dab.paint.laying <= 0.5 {
                    let reach = dab.dab.as_ref().map_or(1.0, |d| d.radius).max(0.5) + 1.0;
                    let scale = (reach / REACH).max(1.0);
                    let half = ((reach / scale).ceil() as i32).clamp(1, REACH as i32);
                    let side = (2 * half + 1) as u32;
                    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("pc_smudge_carry"),
                        timestamp_writes: None,
                    });
                    pass.set_bind_group(0, bind, &[offset]);
                    pass.set_pipeline(&state.carry);
                    pass.dispatch_workgroups(side.div_ceil(8), side.div_ceil(8), 1);
                }
            }
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("pc_smudge_deposit"),
                timestamp_writes: None,
            });
            pass.set_bind_group(0, bind, &[offset]);
            pass.set_pipeline(&state.deposit);
            let (dw, dh) = ((rect.2 - rect.0) as u32, (rect.3 - rect.1) as u32);
            pass.dispatch_workgroups(dw.div_ceil(8), dh.div_ceil(8), 1);
        }

        // Only the rows this frame drew into come back.
        let (cx, cy, cx1, cy1) = changed;
        let (cx, cy) = ((cx - region.x0) as u64, (cy - region.y0) as u64);
        let cw = (cx1 - region.x0) as u64 - cx;
        let rows = (cy1 - region.y0) as u64 - cy;
        let strip = cw * 16;
        let read = strip * rows;
        if read > lane.staging_len {
            lane.staging = readback(&self.device, "pc_smudge_staging", read);
            lane.staging_len = read;
        }
        for row in 0..rows {
            let from = ((cy + row) * u64::from(w) + cx) * 16;
            encoder.copy_buffer_to_buffer(&lane.pixels, from, &lane.staging, row * strip, strip);
        }
        let index = self.queue.submit([encoder.finish()]);
        lane.staging.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        let wait = self.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
        if wait.is_err() {
            lane.staging.unmap();
            lane.uploaded = None;
            lane.uniforms = uniforms;
            lane.covers = covers;
            return false;
        }
        let ok = {
            let Ok(view) = lane.staging.slice(..).get_mapped_range() else {
                lane.staging.unmap();
                lane.uploaded = None;
                lane.uniforms = uniforms;
                lane.covers = covers;
                return false;
            };
            let data: &[f32] = bytemuck::cast_slice(&view);
            let stride = w as usize * channels;
            if data.len() < (read as usize) / 4 {
                false
            } else {
                for row in 0..rows as usize {
                    let from = row * cw as usize * 4;
                    let to = (cy as usize + row) * stride + cx as usize * channels;
                    for x in 0..cw as usize {
                        let at = to + x * channels;
                        let src = from + x * 4;
                        frame.pixels[at..at + channels].copy_from_slice(&data[src..src + channels]);
                    }
                }
                true
            }
        };
        lane.staging.unmap();
        lane.uniforms = uniforms;
        lane.covers = covers;
        ok
    }
}

/// The mixing backend every renderer takes: ProCraft's carried window.
pub fn smudge_slot(device: wgpu::Device, queue: wgpu::Queue) -> photocraft_paint::stamp::MixSlot {
    photocraft_paint::stamp::MixSlot::new(Arc::new(GpuSmudge::new(device, queue)))
}
