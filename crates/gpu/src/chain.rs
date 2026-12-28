//! Optional `AdjustChain` pipeline: background compilation, runtime capability state and the
//! 16×16 validation self-test required before the planner may emit a fused pass.
//!
//! Nothing here may turn a chain failure into a compositor failure or a CPU fallback: a missing
//! or failed chain only leaves the runtime unusable, and the planner keeps emitting the legacy
//! `Adjust + AdjMix + Lerp` GPU passes.

use super::batch::chain_stage_words;
use super::consts::STRIDE;
use super::convert::words;
use super::kit::{self, BuildJob, chain_group, uniform_group, vertex_shader};
use super::paging::first_error;
use super::{I, plan};

use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub(crate) struct ChainGpu {
    pub(crate) layout: wgpu::BindGroupLayout,
    pub(crate) pipeline: wgpu::RenderPipeline,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Building,
    Ready,
    Testing,
    Passed,
    Failed,
}

struct State {
    phase: Phase,
    gpu: Option<ChainGpu>,
}

/// Shared capability of the optional chain pipeline. Cloned compositors (siblings) share it.
#[derive(Clone)]
pub(crate) struct AdjustChainRuntime {
    inner: Arc<Mutex<State>>,
}

impl AdjustChainRuntime {
    pub(crate) fn new() -> Self {
        Self { inner: Arc::new(Mutex::new(State { phase: Phase::Building, gpu: None })) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn install(&self, gpu: ChainGpu) {
        let mut s = self.lock();
        if s.phase == Phase::Building {
            s.gpu = Some(gpu);
            s.phase = Phase::Ready;
        }
    }

    pub(crate) fn build_failed(&self) {
        let mut s = self.lock();
        if s.phase == Phase::Building {
            s.gpu = None;
            s.phase = Phase::Failed;
        }
    }

    pub(crate) fn usable(&self) -> bool {
        self.lock().phase == Phase::Passed
    }

    pub(crate) fn failed(&self) -> bool {
        self.lock().phase == Phase::Failed
    }

    /// Claim the one-time self-test. Returns `None` if the pipeline is unavailable or the test
    /// was already claimed/passed/failed.
    pub(crate) fn begin_test(&self) -> Option<ChainGpu> {
        let mut s = self.lock();
        if s.phase == Phase::Ready {
            s.phase = Phase::Testing;
            s.gpu.clone()
        } else {
            None
        }
    }

    pub(crate) fn finish_test(&self, ok: bool) {
        let mut s = self.lock();
        if s.phase != Phase::Testing {
            return;
        }
        if ok {
            s.phase = Phase::Passed;
        } else {
            // Drop the pipeline's references on failure; the core compositor is untouched.
            s.gpu = None;
            s.phase = Phase::Failed;
        }
    }

    /// Snapshot for rendering a pass the planner already emitted (never fails after `Passed`).
    pub(crate) fn gpu(&self) -> Option<ChainGpu> {
        let s = self.lock();
        if matches!(s.phase, Phase::Ready | Phase::Testing | Phase::Passed) { s.gpu.clone() } else { None }
    }
}

/// Build the optional pipeline in its own error scope and install it on `rt`. Safe to call on a
/// background thread: `first_error` scopes are per thread and nothing here touches the core
/// compositor's error state or failure classification.
pub(crate) fn build_pipeline(
    device: &wgpu::Device,
    bgl0: &wgpu::BindGroupLayout,
    bgl1: &wgpu::BindGroupLayout,
    acc_format: wgpu::TextureFormat,
) -> Option<ChainGpu> {
    let (built, error) = first_error(device, || {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pc_compose_adjust_chain"),
            source: wgpu::ShaderSource::Wgsl(kit::chain_shader().into()),
        });
        let vertex = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pc_compose_adjust_chain_vertex"),
            source: wgpu::ShaderSource::Wgsl(vertex_shader(&[BuildJob { vertex: "vs_chain".into(), keys: Vec::new() }]).into()),
        });
        let bgl2 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pc_compose_chain_stages"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pc_compose_adjust_chain"),
            bind_group_layouts: &[Some(bgl0), Some(bgl1), Some(&bgl2)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("fs_adjust_chain"),
            layout: Some(&layout),
            vertex: wgpu::VertexState { module: &vertex, entry_point: Some("vs_chain"), buffers: &[], compilation_options: Default::default() },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_adjust_chain"),
                targets: &[Some(wgpu::ColorTargetState { format: acc_format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        ChainGpu { layout: bgl2, pipeline }
    });
    if let Some(e) = error {
        log::info!("GPU compositor: AdjustChain pipeline unavailable ({e}); using legacy GPU adjustment passes");
        None
    } else {
        Some(built)
    }
}

/// Run a real 16×16 fused pass (Invert + depth quantization) in isolated error scopes and verify
/// its pixels before the chain is enabled for documents.
pub(crate) fn self_test(device: &wgpu::Device, queue: &wgpu::Queue, kit: &kit::Kit, gpu: &ChainGpu, acc_format: wgpu::TextureFormat) -> bool {
    let (ok, err) = first_error(device, || self_test_inner(device, queue, kit, gpu, acc_format));
    if let Some(e) = err {
        log::info!("GPU compositor: AdjustChain self-test error ({e}); using legacy GPU adjustment passes");
        return false;
    }
    if !ok {
        log::info!("GPU compositor: AdjustChain self-test mismatch; using legacy GPU adjustment passes");
    }
    ok
}

fn self_test_inner(device: &wgpu::Device, queue: &wgpu::Queue, kit: &kit::Kit, gpu: &ChainGpu, acc_format: wgpu::TextureFormat) -> bool {
    const N: u32 = 16;
    let src = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pc_chain_selftest_src"),
        size: wgpu::Extent3d { width: N, height: N, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let dst = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pc_chain_selftest_dst"),
        size: wgpu::Extent3d { width: N, height: N, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: acc_format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let px: [f32; 4] = [0.25, 0.5, 0.75, 1.0];
    let mut pixels = Vec::with_capacity((N * N * 4) as usize);
    for _ in 0..N * N {
        pixels.extend_from_slice(&px);
    }
    let src_bytes: Vec<u8> = pixels.iter().flat_map(|v| v.to_le_bytes()).collect();
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &src, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        &src_bytes,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(N * 16), rows_per_image: Some(N) },
        wgpu::Extent3d { width: N, height: N, depth_or_array_layers: 1 },
    );

    let mut chunk = vec![0u8; 2 * STRIDE as usize];
    let w = words(&[I(0), I(0), I(N as i32), I(N as i32)]);
    chunk[..w.len()].copy_from_slice(&w);
    let ubuf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pc_chain_selftest_uniforms"),
        size: chunk.len() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&ubuf, 0, &chunk);
    let bg0 = uniform_group(device, &kit.bgl0, &ubuf);

    let stage = plan::ChainStage {
        adjust_kind: 1, // Invert
        params: [[0.0; 4]; 4],
        mode: photocraft_color::BlendMode::Normal,
        opacity: 1.0,
        fill: 1.0,
        flags: 0,
        lut: None,
        lut_base: 0,
        quant: 255.0,
    };
    let stages = chain_stage_words(&stage);
    let sbuf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pc_chain_selftest_stages"),
        size: stages.len() as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&sbuf, 0, &stages);
    let bg2 = chain_group(device, &gpu.layout, &sbuf);

    let src_view = src.create_view(&Default::default());
    let dst_view = dst.create_view(&Default::default());
    let dummy = &kit.dummy;
    let bg1 = kit::texture_group(device, &kit.bgl1, &[&src_view, dummy, dummy, dummy, dummy, dummy, dummy, dummy, dummy]);

    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pc_chain_selftest_readback"),
        size: (N * N * 16) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pc_chain_selftest") });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pc_chain_selftest_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &dst_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&gpu.pipeline);
        pass.set_bind_group(0, &bg0, &[0, 0]);
        pass.set_bind_group(1, &bg1, &[]);
        pass.set_bind_group(2, &bg2, &[]);
        pass.draw(0..3, 0..1);
    }
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: &dst, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(N * 16), rows_per_image: Some(N) },
        },
        wgpu::Extent3d { width: N, height: N, depth_or_array_layers: 1 },
    );
    let sub = queue.submit([encoder.finish()]);
    let slice = staging.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let polled = device.poll(wgpu::PollType::Wait { submission_index: Some(sub), timeout: Some(std::time::Duration::from_secs(2)) });
    if polled.is_err() || !matches!(rx.recv_timeout(std::time::Duration::from_secs(2)), Ok(Ok(()))) {
        return false;
    }
    let Ok(data) = slice.get_mapped_range() else {
        staging.unmap();
        return false;
    };
    // Invert then round to 1/255 (F_QUANT): 0.25 -> 191/255, 0.5 -> 128/255, 0.75 -> 64/255, alpha 1.
    let want = [191.0f32 / 255.0, 128.0 / 255.0, 64.0 / 255.0, 1.0];
    let ok = data.chunks_exact(16).all(|b| {
        want.iter().enumerate().all(|(i, &v)| {
            let got = f32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
            (got - v).abs() <= 1e-4
        })
    });
    drop(data);
    staging.unmap();
    ok
}