//! A stroke's paint page at any document size: `PaintSurface` tiles, allocated only where a dab
//! reaches. `PaintSurface` itself is one GPU texture, so a 20,000 px canvas or a 5,000 px brush
//! would pass the device's texture limit; this page keeps each tile under that limit and stamps a
//! dab only into the tiles its rectangle overlaps.
//!
//! The tile is a *window* on the document: a `DabStamp` keeps its document-space centre and its
//! clipped rectangle is moved into tile pixels, with `atlas.zw` carrying the tile origin so the
//! fragment shader still computes `doc = tile_pixel + origin` exactly as it does on a whole-document
//! surface.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use wgpu::util::DeviceExt;

use photocraft_geom::Rect;

use crate::paint_surface::SurfacePipelines;
use crate::{DabStamp, PaintSurface, Unsupported};

/// The side of one page tile. 1024 keeps every tile's three lanes at ~18 MB, so a page can hold
/// many of them; the page itself has no size limit. Pages up to [`SMALL_PAGE_SIDE`] use
/// [`SMALL_TILE_SIDE`] instead: a 3,000 px brush then wastes far less texture around its edge.
pub const TILE_SIDE: u32 = 1024;
/// The tile side for pages that fit in [`SMALL_PAGE_SIDE`] pixels on both axes.
pub const SMALL_TILE_SIDE: u32 = 512;
/// Pages this large or smaller pick [`SMALL_TILE_SIDE`].
pub const SMALL_PAGE_SIDE: i32 = 4096;

/// One page tile read back for the commit: its document rectangle, plus the lanes either straight
/// (`cov`, `paint`) or as one packed buffer the commit reads in place.
#[derive(Clone, Debug, Default)]
pub struct PagePixels {
    pub rect: Rect,
    pub cov: Vec<f32>,
    pub paint: Vec<f32>,
    /// The single-copy read: `(paint.rgb, coverage)` half floats per pixel, or coverage alone, with
    /// rows `packed_row` bytes apart. Empty when the read fell back to the per-tile path.
    pub packed: Vec<u8>,
    pub packed_row: usize,
    pub packed_paint: bool,
}

/// A document-sized paint page made of `PaintSurface` tiles.
pub struct PaintTiles {
    width: i32,
    height: i32,
    side: u32,
    ceiling: f32,
    color: [f32; 3],
    pipelines: Option<Arc<SurfacePipelines>>,
    tiles: BTreeMap<(i32, i32), PaintSurface>,
    dirty: BTreeSet<(i32, i32)>,
    pattern_view: Option<Arc<wgpu::TextureView>>,
    pattern_tex: Option<wgpu::Texture>,
    pattern_max: f32,
    /// Where the dabs laid so far reach, in document pixels: the pen-up readback copies only this.
    hit: Rect,
}

impl PaintTiles {
    /// A page for `width`×`height` document pixels. No texture is allocated until a dab lands.
    /// Pages that fit [`SMALL_PAGE_SIDE`] use [`SMALL_TILE_SIDE`] tiles, so a 3,000 px dab's edge
    /// doesn't round up to a mostly empty 1,024 px ring; larger pages keep the 1,024 px tile.
    pub fn new(width: i32, height: i32) -> Self {
        let side = if width <= SMALL_PAGE_SIDE && height <= SMALL_PAGE_SIDE { SMALL_TILE_SIDE } else { TILE_SIDE };
        Self::with_side(width, height, side)
    }

    pub fn with_side(width: i32, height: i32, side: u32) -> Self {
        Self {
            width: width.max(0),
            height: height.max(0),
            side: side.clamp(64, 4096),
            ceiling: 1.0,
            color: [0.0; 3],
            pipelines: None,
            tiles: BTreeMap::new(),
            dirty: BTreeSet::new(),
            pattern_view: None,
            pattern_tex: None,
            pattern_max: 1.0,
            hit: Rect::EMPTY,
        }
    }

    pub fn side(&self) -> u32 {
        self.side
    }

    pub fn set_ceiling(&mut self, queue: &wgpu::Queue, ceiling: f32) {
        self.ceiling = ceiling;
        for tile in self.tiles.values_mut() {
            tile.set_ceiling(queue, ceiling);
        }
    }

    pub fn set_color(&mut self, queue: &wgpu::Queue, color: [f32; 3]) {
        self.color = color;
        for tile in self.tiles.values_mut() {
            tile.set_color(queue, color);
        }
    }

    /// The stroke's sampled colour pattern, shared by every tile of this page. `None` returns to
    /// each dab's own colour. The texture is kept here for the page's lifetime; tiles only hold
    /// its view.
    pub fn set_pattern(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, pattern: Option<&photocraft_paint::ColorPattern>) {
        let valid = pattern.filter(|p| p.is_valid() && p.width > 0 && p.height > 0);
        if let Some(p) = valid {
            let mut data = Vec::with_capacity(p.pixels.len() * 8);
            for px in p.pixels.iter() {
                for c in px {
                    data.extend_from_slice(&half::f16::from_f32(*c).to_ne_bytes());
                }
            }
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("pc_paint_tiles_pattern"),
                size: wgpu::Extent3d { width: p.width, height: p.height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba16Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                &data,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(p.width * 8), rows_per_image: Some(p.height) },
                wgpu::Extent3d { width: p.width, height: p.height, depth_or_array_layers: 1 },
            );
            self.pattern_view = Some(Arc::new(texture.create_view(&wgpu::TextureViewDescriptor::default())));
            self.pattern_tex = Some(texture);
            self.pattern_max = p.width.max(p.height) as f32;
        } else {
            self.pattern_view = None;
            self.pattern_tex = None;
            self.pattern_max = 1.0;
            // Existing tiles keep their bind group; switch every one back to the 1×1 white patch so
            // a cached page reused by an unpatterned stroke doesn't keep the last stroke's pattern.
            let dummy = Arc::new(super::paint_surface::dummy_pattern(device, queue));
            for tile in self.tiles.values_mut() {
                tile.set_pattern_view(device, Arc::clone(&dummy), 1.0, false);
            }
        }
        if let Some(view) = &self.pattern_view {
            for tile in self.tiles.values_mut() {
                tile.set_pattern_view(device, Arc::clone(view), self.pattern_max, true);
            }
        }
    }

    /// The tile key `(tx, ty)` and its document rectangle (clipped to the page at the edge).
    pub fn tile_rect(&self, key: (i32, i32)) -> Rect {
        let side = self.side as i32;
        Rect::new(key.0 * side, key.1 * side, (key.0 + 1) * side, (key.1 + 1) * side)
            .intersect(&Rect::new(0, 0, self.width, self.height))
    }

    /// The texture size of a tile: the last row/column is only as large as the page needs, so a
    /// 100 px document doesn't allocate a full 1,024² surface.
    pub fn tile_size(&self, key: (i32, i32)) -> (u32, u32) {
        let rect = self.tile_rect(key);
        ((rect.x1 - rect.x0) as u32, (rect.y1 - rect.y0) as u32)
    }

    /// The tiles this dab's rectangle overlaps.
    fn keys_for(&self, rect: Rect) -> Vec<(i32, i32)> {
        if rect.is_empty() {
            return Vec::new();
        }
        let side = self.side as i32;
        let (t0x, t0y) = (rect.x0.div_euclid(side), rect.y0.div_euclid(side));
        let (t1x, t1y) = ((rect.x1 - 1).div_euclid(side), (rect.y1 - 1).div_euclid(side));
        (t0y..=t1y).flat_map(|ty| (t0x..=t1x).map(move |tx| (tx, ty))).collect()
    }

    /// Draw `dabs` (document-space stamps, `atlas` zero) into every tile they reach. One dab that
    /// crosses four tiles is four clipped draws with the same centre; the fragment shader's
    /// document-space maths is unchanged.
    pub fn stamp(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, dabs: &[DabStamp]) -> Result<(), Unsupported> {
        let mut per_tile: BTreeMap<(i32, i32), Vec<DabStamp>> = BTreeMap::new();
        for dab in dabs {
            let rect = Rect::new(dab.rect[0] as i32, dab.rect[1] as i32, dab.rect[2] as i32, dab.rect[3] as i32);
            if rect.is_empty() {
                continue;
            }
            self.hit = self.hit.union(&rect.intersect(&Rect::new(0, 0, self.width, self.height)));
            for key in self.keys_for(rect) {
                let tile_rect = self.tile_rect(key);
                let part = rect.intersect(&tile_rect);
                if part.is_empty() {
                    continue;
                }
                if !self.tiles.contains_key(&key) {
                    let pipelines = match &self.pipelines {
                        Some(p) => Arc::clone(p),
                        None => {
                            let p = Arc::new(SurfacePipelines::new(device));
                            self.pipelines = Some(Arc::clone(&p));
                            p
                        }
                    };
                    let (tw, th) = self.tile_size(key);
                    let mut tile = PaintSurface::new_with(device, queue, tw, th, pipelines)?;
                    // A new texture starts undefined; coverage and paint both accumulate over it.
                    tile.clear(device, queue);
                    tile.set_ceiling(queue, self.ceiling);
                    tile.set_color(queue, self.color);
                    if let Some(view) = &self.pattern_view {
                        tile.set_pattern_view(device, Arc::clone(view), self.pattern_max, true);
                    }
                    self.tiles.insert(key, tile);
                }
                let (ox, oy) = (key.0 * self.side as i32, key.1 * self.side as i32);
                let mut local = *dab;
                local.rect = [(part.x0 - ox) as f32, (part.y0 - oy) as f32, (part.x1 - ox) as f32, (part.y1 - oy) as f32];
                // The quad is in tile pixels; the fragment adds the tile origin back, so the dab's
                // centre stays in document space.
                local.atlas = [0.0, 0.0, ox as f32, oy as f32];
                self.dirty.insert(key);
                per_tile.entry(key).or_default().push(local);
            }
        }
        if per_tile.is_empty() {
            return Ok(());
        }
        // One command buffer for every tile the frame touched: a huge page with hundreds of tiles
        // still submits once.
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pc_paint_tiles_encoder") });
        for (key, local) in &per_tile {
            if let Some(tile) = self.tiles.get_mut(key) {
                tile.encode_stamp(device, queue, &mut encoder, local)?;
            }
        }
        queue.submit([encoder.finish()]);
        Ok(())
    }

    pub fn clear(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let keys: Vec<_> = self.tiles.keys().copied().collect();
        if keys.is_empty() {
            return;
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pc_paint_tiles_clear") });
        for tile in self.tiles.values() {
            tile.encode_clear(&mut encoder);
        }
        queue.submit([encoder.finish()]);
        self.dirty.extend(keys);
        self.hit = Rect::EMPTY;
    }

    /// Where the dabs laid so far reach, in document pixels.
    pub fn painted_bounds(&self) -> Rect {
        self.hit
    }

    /// Tiles touched since the last [`take_dirty`](Self::take_dirty): the caller composites only
    /// these, not the whole page.
    pub fn take_dirty(&mut self) -> BTreeSet<(i32, i32)> {
        std::mem::take(&mut self.dirty)
    }

    /// Bytes the allocated tiles hold; a page with no dabs yet holds none. The shared pattern
    /// texture is counted once (RGBA16F, 8 bytes per texel).
    pub fn gpu_bytes(&self) -> u64 {
        let tiles: u64 = self.tiles.values().map(PaintSurface::gpu_bytes).sum();
        let pattern = self
            .pattern_tex
            .as_ref()
            .map_or(0, |t| u64::from(t.width()) * u64::from(t.height()) * 8);
        tiles + pattern
    }

    pub fn dirty_tiles(&self) -> impl Iterator<Item = &(i32, i32)> {
        self.dirty.iter()
    }

    pub fn tile(&self, key: (i32, i32)) -> Option<&PaintSurface> {
        self.tiles.get(&key)
    }

    /// Read every tile the stroke laid back to the CPU: the commit's one readback, never a frame's.
    /// Each entry is the tile's document rectangle, its coverage (one float per pixel) and its
    /// paint lane (three floats per pixel, colour × coverage), row-major over the rectangle.
    ///
    /// All tiles share one staging buffer, one submit and one wait: a per-tile readback stalls the
    /// device once per lane per tile, which for a 3,000 px brush dominating a page cost ~190 ms.
    pub fn read_tiles(&self, device: &wgpu::Device, queue: &wgpu::Queue, with_paint: bool) -> Result<Vec<PagePixels>, Unsupported> {
        let clip = if self.hit.is_empty() { Rect::new(0, 0, self.width, self.height) } else { self.hit.intersect(&Rect::new(0, 0, self.width, self.height)) };
        if clip.is_empty() || self.tiles.is_empty() {
            return Ok(Vec::new());
        }
        let Some(pipelines) = self.pipelines.clone() else { return Ok(Vec::new()) };
        let (w, h) = (clip.width(), clip.height());
        let bytes_per_px = if with_paint { 8 } else { 2 };
        let row = align_row(u64::from(w) * bytes_per_px);
        let total = row * u64::from(h);
        if total > MAX_READ_BYTES {
            return self.read_tiles_in_turn(device, queue, with_paint);
        }
        // The pack pass writes `(paint.rgb, coverage)` — or coverage alone — so the copy moves half
        // the bytes of the two `Rgba16Float` lanes it replaces (a quarter for a single colour).
        let pack = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pc_paint_tiles_pack"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: if with_paint { wgpu::TextureFormat::Rgba16Float } else { wgpu::TextureFormat::R16Float },
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let pack_view = pack.create_view(&wgpu::TextureViewDescriptor::default());
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pc_paint_tiles_read_tiles"),
            size: total,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pc_paint_tiles_read_tiles") });
        {
            let pipeline = pipelines.pack_pipeline(device, !with_paint);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pc_paint_tiles_pack_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &pack_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipeline);
            for (key, tile) in &self.tiles {
                let rect = self.tile_rect(*key);
                let part = rect.intersect(&clip);
                if part.is_empty() {
                    continue;
                }
                let (tw, th) = tile.size();
                let values = [
                    rect.x0 as f32,
                    rect.y0 as f32,
                    tw as f32,
                    th as f32,
                    clip.x0 as f32,
                    clip.y0 as f32,
                    0.0,
                    0.0,
                ];
                let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("pc_paint_tiles_pack_uniform"),
                    contents: bytemuck::cast_slice(&values),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                let (cov, paint) = tile.cov_paint_views();
                let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("pc_paint_tiles_pack_bind"),
                    layout: &pipelines.pack_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(cov) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(paint) },
                        wgpu::BindGroupEntry { binding: 2, resource: uniform.as_entire_binding() },
                    ],
                });
                pass.set_bind_group(0, &bind, &[]);
                pass.set_scissor_rect((part.x0 - clip.x0) as u32, (part.y0 - clip.y0) as u32, part.width(), part.height());
                pass.draw(0..3, 0..1);
            }
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &pack, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row as u32), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        let index = queue.submit([encoder.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        device
            .poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None })
            .map_err(|e| Unsupported(format!("GPU wait failed: {e}")))?;
        let data = buffer.slice(..).get_mapped_range().map_err(|e| Unsupported(format!("GPU readback failed: {e:?}")))?;
        let packed = data.get(..total as usize).ok_or_else(|| Unsupported("the readback buffer is short".into()))?;
        let bytes = packed.to_vec();
        drop(data);
        buffer.unmap();
        // The commit decodes these half floats in place: no `f32` lanes to allocate, and the
        // buffer moves a quarter of the bytes the two `Rgba16Float` lanes would.
        Ok(vec![PagePixels { rect: clip, cov: Vec::new(), paint: Vec::new(), packed: bytes, packed_row: row as usize, packed_paint: with_paint }])
    }

    /// One tile at a time: the fallback for a page whose lanes are too large for a single staging
    /// buffer. Slow by nature, so it only runs when the batch would be bigger than that limit.
    fn read_tiles_in_turn(&self, device: &wgpu::Device, queue: &wgpu::Queue, with_paint: bool) -> Result<Vec<PagePixels>, Unsupported> {
        let mut out = Vec::with_capacity(self.tiles.len());
        for (key, tile) in &self.tiles {
            let (w, h) = tile.size();
            let (cov, _depth, paint) = tile.read_masks_color(device, queue, (w, h))?;
            // `read_masks_color` hands back straight colour; the commit's format wants colour ×
            // coverage, which is what the page's composite pass reads.
            let paint = if with_paint {
                paint.chunks_exact(3).zip(&cov).flat_map(|(c, k)| [c[0] * k, c[1] * k, c[2] * k]).collect()
            } else {
                Vec::new()
            };
            out.push(PagePixels { rect: self.tile_rect(*key), cov, paint, ..Default::default() });
        }
        Ok(out)
    }

    /// Composite one tile's stroke over its pre-stroke pixels. `pre` and `out` are tile-sized
    /// views; the caller draws the visible tiles and never needs a canvas-sized texture.
    pub fn composite_tile(&self, device: &wgpu::Device, queue: &wgpu::Queue, key: (i32, i32), pre: &wgpu::TextureView, out: &wgpu::TextureView, opacity: f32, color_alpha: f32) -> Result<(), Unsupported> {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pc_paint_tiles_composite") });
        self.encode_composite(device, &mut encoder, key, pre, out, opacity, color_alpha)?;
        queue.submit([encoder.finish()]);
        Ok(())
    }

    /// Record one tile's composite into `encoder`, so a frame's dirty tiles share one submit.
    pub fn encode_composite(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        key: (i32, i32),
        pre: &wgpu::TextureView,
        out: &wgpu::TextureView,
        opacity: f32,
        color_alpha: f32,
    ) -> Result<(), Unsupported> {
        let Some(tile) = self.tiles.get(&key) else { return Ok(()) };
        let (w, h) = tile.size();
        tile.encode_composite(device, encoder, pre, out, Rect::new(0, 0, w as i32, h as i32), opacity, color_alpha)
    }

    /// Draw the whole page over `display` (`format`) for a topmost plain layer. `display_doc` is
    /// the document rectangle the display texture covers; every tile is clipped to it and to
    /// `clip`, the rectangle the display was just re-rendered from the document in — the page
    /// paints *over* the document, so a pixel may take it once per freshly re-rendered frame, not
    /// once per frame. One render pass, one submit, and no canvas-sized intermediate: the live page
    /// goes straight onto the document the canvas already shows.
    ///
    /// This is only exact when nothing sits above the stroke's layer and the layer is Normal,
    /// opacity 1, fill 1, unmasked, unclipped and effect-free; the caller falls back to the CPU
    /// preview otherwise.
    pub fn encode_overlay(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        display: &wgpu::TextureView,
        display_doc: Rect,
        clip: Rect,
        format: wgpu::TextureFormat,
        opacity: f32,
        color_alpha: f32,
    ) -> Result<(), Unsupported> {
        if display_doc.is_empty() || clip.is_empty() || self.tiles.is_empty() {
            return Ok(());
        }
        let Some(pipelines) = self.pipelines.clone() else { return Ok(()) };
        let pipeline = pipelines.overlay_pipeline(device, format);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pc_paint_tiles_overlay_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: display,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipeline);
        for (key, tile) in &self.tiles {
            let tile_rect = self.tile_rect(*key);
            // Only where the display was just re-rendered from the document: the page composites
            // *over* the document there, so every pixel takes the stroke exactly once. Drawing it
            // further would composite the same dense coverage again over the last frame's result
            // and the stroke would darken in blocks as it grows.
            let visible = tile_rect.intersect(&display_doc).intersect(&clip);
            if visible.is_empty() {
                continue;
            }
            let (w, h) = tile.size();
            let values = [
                tile_rect.x0 as f32,
                tile_rect.y0 as f32,
                w as f32,
                h as f32,
                display_doc.x0 as f32,
                display_doc.y0 as f32,
                opacity.clamp(0.0, 1.0),
                color_alpha.clamp(0.0, 1.0),
                self.ceiling.max(1e-6),
                0.0,
                0.0,
                0.0,
            ];
            let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("pc_paint_tiles_overlay_uniform"),
                contents: bytemuck::cast_slice(&values),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let (cov, paint) = tile.cov_paint_views();
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pc_paint_tiles_overlay_bind"),
                layout: &pipelines.overlay_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(cov) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(paint) },
                    wgpu::BindGroupEntry { binding: 2, resource: uniform.as_entire_binding() },
                ],
            });
            pass.set_bind_group(0, &bind, &[]);
            pass.set_scissor_rect(
                (visible.x0 - display_doc.x0) as u32,
                (visible.y0 - display_doc.y0) as u32,
                visible.width(),
                visible.height(),
            );
            pass.draw(0..3, 0..1);
        }
        Ok(())
    }

    pub fn tiles(&self) -> impl Iterator<Item = (&(i32, i32), &PaintSurface)> {
        self.tiles.iter()
    }

    pub fn tile_count(&self) -> usize {
        self.tiles.len()
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }
}

/// A row of a `copy_texture_to_buffer` must be a multiple of 256 bytes.
fn align_row(bytes: u64) -> u64 {
    bytes.div_ceil(256) * 256
}

/// The biggest lane batch read back in one buffer. A page that would need more falls back to
/// reading its tiles one at a time.
const MAX_READ_BYTES: u64 = 512 * 1024 * 1024;




