//! The mixing backend: C3's pattern transport on the GPU. The host decides each dab's shift and
//! colour bias; the GPU moves the snapshot sample under every covered pixel, applies C3's alpha
//! rules and biases the colour — or, for the pure-colour algorithm, lays the paint through the
//! coverage.
//!
//! A frame's dabs go into one encoder and one submit, and the host reads back only the pixels the
//! frame changed, so the per-dab cost is one dispatch and no synchronisation.

use std::collections::HashMap;
use std::sync::Mutex;

use photocraft_geom::Rect;
use photocraft_paint::stamp::{DabMix, MixFrame};

/// The mixing shader (see `paint_transport.wgsl`).
pub const TRANSPORT_SHADER: &str = include_str!("paint_transport.wgsl");

/// One dab's uniforms: six `vec4` at 16-byte alignment, so a whole slot is 96 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    region: [f32; 4],
    bbox: [f32; 4],
    movement: [f32; 4],
    bias: [f32; 4],
    paint: [f32; 4],
    misc: [f32; 4],
}

/// `wgpu` wants uniform dynamic offsets 256-byte aligned; 64 dabs a frame is far past what a frame's
/// pointer path produces.
const PARAMS_SLOT: u64 = 256;
const MAX_DABS: usize = 64;
const MAX_LANES: usize = 6;

fn storage_buffer(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: size.max(64),
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn read_buffer(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: size.max(64),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn clean(rect: Rect, region: &Rect) -> Option<(i32, i32, i32, i32)> {
    let r = rect.intersect(region);
    (r.x1 > r.x0 && r.y1 > r.y0).then_some((r.x0, r.y0, r.x1, r.y1))
}

struct Lane {
    size: (u32, u32),
    current: bool,
    uploaded: Option<Rect>,
    pixels: wgpu::Buffer,
    snapshot: wgpu::Buffer,
    sample: wgpu::Buffer,
    params: wgpu::Buffer,
    coverage: wgpu::Buffer,
    coverage_len: u64,
    staging: wgpu::Buffer,
    staging_len: u64,
    bind: Option<wgpu::BindGroup>,
    coverage_host: Vec<f32>,
    params_host: Vec<u8>,
    upload_host: Vec<f32>,
}

impl Lane {
    fn new(device: &wgpu::Device) -> Self {
        Self {
            size: (0, 0),
            current: false,
            uploaded: None,
            pixels: storage_buffer(device, "pc_mix_pixels", 0),
            snapshot: storage_buffer(device, "pc_mix_snapshot", 0),
            sample: storage_buffer(device, "pc_mix_sample", 0),
            params: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pc_mix_params"),
                size: PARAMS_SLOT * MAX_DABS as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            coverage: storage_buffer(device, "pc_mix_coverage", 0),
            coverage_len: 0,
            staging: read_buffer(device, "pc_mix_staging", 0),
            staging_len: 0,
            bind: None,
            coverage_host: Vec::new(),
            params_host: Vec::new(),
            upload_host: Vec::new(),
        }
    }
}

struct State {
    layout: wgpu::BindGroupLayout,
    mix: wgpu::ComputePipeline,
    lanes: HashMap<u64, Lane>,
}

pub struct GpuTransport {
    device: wgpu::Device,
    queue: wgpu::Queue,
    state: Mutex<Option<State>>,
}

impl GpuTransport {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        Self { device, queue, state: Mutex::new(None) }
    }

    fn build(&self) -> State {
        let entry = |binding: u32, ty: wgpu::BufferBindingType, offset: bool| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty,
                has_dynamic_offset: offset,
                min_binding_size: if offset {
                    wgpu::BufferSize::new(std::mem::size_of::<Params>() as u64)
                } else {
                    None
                },
            },
            count: None,
        };
        let layout = self.device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pc_mix_layout"),
            entries: &[
                entry(0, wgpu::BufferBindingType::Uniform, true),
                entry(1, wgpu::BufferBindingType::Storage { read_only: false }, false),
                entry(2, wgpu::BufferBindingType::Storage { read_only: true }, false),
                entry(3, wgpu::BufferBindingType::Storage { read_only: true }, false),
                entry(4, wgpu::BufferBindingType::Storage { read_only: true }, false),
            ],
        });
        let module = self.device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pc_mix_shader"),
            source: wgpu::ShaderSource::Wgsl(TRANSPORT_SHADER.into()),
        });
        let pipeline_layout = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pc_mix"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let mix = self.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("pc_mix"),
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("pc_mix"),
            compilation_options: Default::default(),
            cache: None,
        });
        State { layout, mix, lanes: HashMap::new() }
    }

    fn lane<'a>(&self, state: &'a mut State, id: u64, size: (u32, u32)) -> &'a mut Lane {
        let device = &self.device;
        if state.lanes.len() >= MAX_LANES && !state.lanes.contains_key(&id) {
            state.lanes.clear();
        }
        let entry = state.lanes.entry(id).or_insert_with(|| Lane::new(device));
        if entry.size != size {
            entry.size = size;
            let bytes = u64::from(size.0) * u64::from(size.1) * 16;
            entry.pixels = storage_buffer(device, "pc_mix_pixels", bytes);
            entry.snapshot = storage_buffer(device, "pc_mix_snapshot", bytes);
            entry.sample = storage_buffer(device, "pc_mix_sample", bytes);
            entry.current = false;
            entry.uploaded = None;
            entry.bind = None;
        }
        entry
    }

    fn upload_all(&self, host: &mut Vec<f32>, target: &wgpu::Buffer, pixels: &[f32], channels: usize) {
        let mut up = std::mem::take(host);
        up.clear();
        up.reserve(pixels.len() / channels * 4);
        for px in pixels.chunks_exact(channels) {
            up.push(px[0]);
            up.push(px[1]);
            up.push(px[2]);
            up.push(if channels > 3 { px[3] } else { 1.0 });
        }
        self.queue.write_buffer(target, 0, bytemuck::cast_slice(&up));
        *host = up;
    }

    /// Writes one rectangle of `pixels` (region-relative) into `target`: what a frame actually
    /// draws into, instead of the whole region.
    fn upload_rect(
        &self,
        host: &mut Vec<f32>,
        target: &wgpu::Buffer,
        pixels: &[f32],
        channels: usize,
        region: Rect,
        rect: (i32, i32, i32, i32),
    ) {
        let w = region.width() as u64;
        let mut up = std::mem::take(host);
        for y in rect.1..rect.3 {
            up.clear();
            push_row(pixels, channels, region, y, rect.0, rect.2, &mut up);
            let at = ((y - region.y0) as u64 * w + (rect.0 - region.x0) as u64) * 16;
            self.queue.write_buffer(target, at, bytemuck::cast_slice(&up));
        }
        *host = up;
    }

    fn upload_strips(
        &self,
        host: &mut Vec<f32>,
        target: &wgpu::Buffer,
        pixels: &[f32],
        channels: usize,
        region: Rect,
        old: Rect,
    ) {
        let w = region.width() as u64;
        let mut up = std::mem::take(host);
        for (y0, y1) in [(region.y0, old.y0), (old.y1, region.y1)] {
            if y1 <= y0 {
                continue;
            }
            up.clear();
            for y in y0..y1 {
                push_row(pixels, channels, region, y, region.x0, region.x1, &mut up);
            }
            let at = (y0 - region.y0) as u64 * w * 16;
            self.queue.write_buffer(target, at, bytemuck::cast_slice(&up));
        }
        for (x0, x1) in [(region.x0, old.x0), (old.x1, region.x1)] {
            if x1 <= x0 {
                continue;
            }
            for y in old.y0..old.y1 {
                up.clear();
                push_row(pixels, channels, region, y, x0, x1, &mut up);
                let at = ((y - region.y0) as u64 * w + (x0 - region.x0) as u64) * 16;
                self.queue.write_buffer(target, at, bytemuck::cast_slice(&up));
            }
        }
        *host = up;
    }

    fn bind(&self, layout: &wgpu::BindGroupLayout, lane: &mut Lane) -> wgpu::BindGroup {
        if let Some(bind) = &lane.bind {
            return bind.clone();
        }
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pc_mix_bind"),
            layout,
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
                wgpu::BindGroupEntry { binding: 2, resource: lane.coverage.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: lane.snapshot.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: lane.sample.as_entire_binding() },
            ],
        });
        lane.bind = Some(bind.clone());
        bind
    }
}

impl DabMix for GpuTransport {
    fn mix(&self, frame: &mut MixFrame<'_>) -> bool {
        let (w, h) = (frame.region.width(), frame.region.height());
        if w <= 0 || h <= 0 || frame.dabs.is_empty() || frame.dabs.len() > MAX_DABS {
            return false;
        }
        let channels = frame.channels;
        if channels != 3 && channels != 4 {
            return false;
        }
        let count = u64::from(w as u32) * u64::from(h as u32);
        let want = (count as usize).saturating_mul(channels);
        if frame.pixels.len() != want || frame.snapshot.len() != want || frame.current.len() != want {
            return false;
        }
        let Some(changed) = clean(frame.changed, &frame.region) else { return true };

        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some(self.build());
        }
        let Some(state) = guard.as_mut() else { return false };
        let region = frame.region;
        let layout = state.layout.clone();
        let pipeline = state.mix.clone();
        let lane = self.lane(state, frame.lane, (w as u32, h as u32));

        let bytes = u64::from(w as u32) * u64::from(h as u32) * 16;
        if lane.pixels.size() < bytes || lane.snapshot.size() < bytes || lane.sample.size() < bytes {
            log::error!(
                "pc_mix lane {}: buffers are {} B but the region {}x{} needs {} B",
                frame.lane,
                lane.pixels.size(),
                w,
                h,
                bytes
            );
            lane.size = (w as u32, h as u32);
            lane.pixels = storage_buffer(&self.device, "pc_mix_pixels", bytes);
            lane.snapshot = storage_buffer(&self.device, "pc_mix_snapshot", bytes);
            lane.sample = storage_buffer(&self.device, "pc_mix_sample", bytes);
            lane.current = false;
            lane.uploaded = None;
            lane.bind = None;
        }

        if frame.upload || !lane.current {
            let grown = lane.uploaded.filter(|old| {
                old.x0 >= region.x0 && old.y0 >= region.y0 && old.x1 <= region.x1 && old.y1 <= region.y1
            });
            let (pixels, snapshot, sample) =
                (lane.pixels.clone(), lane.snapshot.clone(), lane.sample.clone());
            match grown {
                Some(old) => {
                    // The region only ever grows as the stroke goes: everything already on the GPU
                    // stays there, and only the new strips are sent. `upload_all` here re-sent the
                    // whole surface three times per frame — the frame's real cost.
                    self.upload_strips(&mut lane.upload_host, &pixels, frame.pixels, channels, region, old);
                    self.upload_strips(&mut lane.upload_host, &snapshot, frame.snapshot, channels, region, old);
                    self.upload_strips(&mut lane.upload_host, &sample, frame.current, channels, region, old);
                }
                None => {
                    self.upload_all(&mut lane.upload_host, &pixels, frame.pixels, channels);
                    self.upload_all(&mut lane.upload_host, &snapshot, frame.snapshot, channels);
                    self.upload_all(&mut lane.upload_host, &sample, frame.current, channels);
                }
            }
            lane.uploaded = Some(region);
            lane.current = true;
        } else {
            // The sample tile is the lane as this frame began, so a light second pass drags the paint
            // the stroke already laid rather than the canvas underneath it. Only the pixels this
            // frame draws into can differ from it: the rest of the tile is what the last frame read
            // back. A whole-region copy here was the cost that made the GPU lane slower than the CPU
            // mixer.
            let sample = lane.sample.clone();
            self.upload_rect(&mut lane.upload_host, &sample, frame.current, channels, region, changed);
        }

        let mut coverage_at = 0u64;
        let mut params_host = std::mem::take(&mut lane.params_host);
        params_host.clear();
        params_host.resize(frame.dabs.len() * PARAMS_SLOT as usize, 0);
        let mut coverage_host = std::mem::take(&mut lane.coverage_host);
        coverage_host.clear();
        let mut live: Vec<(usize, (i32, i32, i32, i32))> = Vec::new();
        for (i, dab) in frame.dabs.iter().enumerate() {
            let Some(rect) = clean(dab.rect, &region) else { continue };
            let cw = (rect.2 - rect.0) as usize;
            let rows = (rect.3 - rect.1) as usize;
            if dab.coverage.len() < cw * rows || cw == 0 || rows == 0 {
                continue;
            }
            let at = coverage_at as usize;
            coverage_host.resize(at + cw * rows, 0.0);
            let source_width = dab.rect.width() as usize;
            for y in 0..rows {
                let src = (rect.1 + y as i32 - dab.rect.y0) as usize * source_width + (rect.0 - dab.rect.x0) as usize;
                coverage_host[at + y * cw..at + y * cw + cw].copy_from_slice(&dab.coverage[src..src + cw]);
            }
            let p = dab.paint;
            let params = Params {
                region: [region.x0 as f32, region.y0 as f32, w as f32, h as f32],
                bbox: [rect.0 as f32, rect.1 as f32, rect.2 as f32, rect.3 as f32],
                movement: [p.shift[0], p.shift[1], p.amount.clamp(0.0, 1.0), p.carried.clamp(0.0, 1.0)],
                bias: [p.tint[0], p.tint[1], p.tint[2], p.tint_weight.clamp(0.0, 1.0)],
                paint: [p.colour[0], p.colour[1], p.colour[2], p.flow.clamp(0.0, 1.0)],
                misc: [p.ceiling.clamp(0.0, 1.0), p.laying, coverage_at as f32, p.smudge_only],
            };
            let slot = i * PARAMS_SLOT as usize;
            params_host[slot..slot + std::mem::size_of::<Params>()].copy_from_slice(bytemuck::bytes_of(&params));
            coverage_at += (cw * rows) as u64;
            live.push((i, rect));
        }
        if live.is_empty() {
            lane.params_host = params_host;
            lane.coverage_host = coverage_host;
            return true;
        }
        self.queue.write_buffer(&lane.params, 0, &params_host[..frame.dabs.len() * PARAMS_SLOT as usize]);
        if coverage_at > lane.coverage_len {
            lane.coverage = storage_buffer(&self.device, "pc_mix_coverage", coverage_at * 4);
            lane.coverage_len = coverage_at;
            lane.bind = None;
        }
        self.queue.write_buffer(&lane.coverage, 0, bytemuck::cast_slice(&coverage_host[..coverage_at as usize]));

        let bind = self.bind(&layout, lane);
        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pc_mix_frame") });
        for (slot, rect) in &live {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("pc_mix"),
                timestamp_writes: None,
            });
            pass.set_bind_group(0, &bind, &[(*slot as u32) * PARAMS_SLOT as u32]);
            pass.set_pipeline(&pipeline);
            let (dw, dh) = ((rect.2 - rect.0) as u32, (rect.3 - rect.1) as u32);
            pass.dispatch_workgroups(dw.div_ceil(8), dh.div_ceil(8), 1);
        }

        let (cx, cy, cx1, cy1) = changed;
        let (cx, cy) = ((cx - region.x0) as u64, (cy - region.y0) as u64);
        let cw = (cx1 - region.x0) as u64 - cx;
        let rows = (cy1 - region.y0) as u64 - cy;
        let strip = cw * 16;
        let read = strip * rows;
        if read > lane.staging_len {
            lane.staging = read_buffer(&self.device, "pc_mix_staging", read);
            lane.staging_len = read;
        }
        for row in 0..rows {
            let source = ((cy + row) * w as u64 + cx) * 16;
            encoder.copy_buffer_to_buffer(&lane.pixels, source, &lane.staging, row * strip, strip);
        }
        let index = self.queue.submit([encoder.finish()]);
        lane.staging.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        if self.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None }).is_err() {
            lane.staging.unmap();
            lane.current = false;
            lane.uploaded = None;
            lane.params_host = params_host;
            lane.coverage_host = coverage_host;
            return false;
        }
        let ok = {
            let Ok(view) = lane.staging.slice(..).get_mapped_range() else {
                lane.staging.unmap();
                lane.current = false;
                lane.uploaded = None;
                lane.params_host = params_host;
                lane.coverage_host = coverage_host;
                return false;
            };
            let data: &[f32] = bytemuck::cast_slice(&view);
            let stride = w as usize * channels;
            if data.len() < (read as usize) / 4 {
                false
            } else {
                for row in 0..rows as usize {
                    let src = row * cw as usize * 4;
                    let dst = (cy as usize + row) * stride + cx as usize * channels;
                    for x in 0..cw as usize {
                        let at = dst + x * channels;
                        let from = src + x * 4;
                        frame.pixels[at..at + channels].copy_from_slice(&data[from..from + channels]);
                    }
                }
                true
            }
        };
        lane.staging.unmap();
        lane.params_host = params_host;
        lane.coverage_host = coverage_host;
        ok
    }
}

pub fn transport_slot(device: wgpu::Device, queue: wgpu::Queue) -> photocraft_paint::stamp::MixSlot {
    photocraft_paint::stamp::MixSlot::new(std::sync::Arc::new(GpuTransport::new(device, queue)))
}

fn push_row(pixels: &[f32], channels: usize, region: Rect, y: i32, x0: i32, x1: i32, out: &mut Vec<f32>) {
    let stride = region.width() as usize;
    for x in x0..x1 {
        let o = ((y - region.y0) as usize * stride + (x - region.x0) as usize) * channels;
        out.push(pixels[o]);
        out.push(pixels[o + 1]);
        out.push(pixels[o + 2]);
        out.push(if channels > 3 { pixels[o + 3] } else { 1.0 });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_fit_their_slot() {
        assert!(std::mem::size_of::<Params>() as u64 <= PARAMS_SLOT);
        assert_eq!(std::mem::size_of::<Params>(), 96);
    }
}
