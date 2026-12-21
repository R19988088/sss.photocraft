//! Home screen Recent Files thumbnail loading, search results, and calendar/list rendering.
//!
//! Provides thumbnail preview loading and caching, interactive day cells with thumbnail
//! images, plus the flat search-result list. The calendar is the default Home view; the
//! plain list remains available to state/tests but has no toolbar toggle.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chrono::{Datelike, NaiveDate};
use egui::{Color32, ColorImage, Rect, Response, Sense, Stroke, TextureHandle, TextureOptions, Ui, Vec2, pos2, vec2};

use crate::theme::Tokens;
use crate::{PhotocraftApp, icons};

/// Cache key identifying the origin state of a loaded thumbnail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CacheKey {
    /// Rendered from an active in-memory document with a specific revision.
    OpenDoc { revision: u64 },
    /// Read from a file on disk with modification time and file size.
    #[cfg(not(target_arch = "wasm32"))]
    DiskFile { modified: Option<std::time::SystemTime>, len: u64 },
}

#[cfg(not(target_arch = "wasm32"))]
const THUMB_CACHE_MAGIC: &[u8; 8] = b"PCTHMB01";
#[cfg(not(target_arch = "wasm32"))]
const THUMB_CACHE_VERSION: u32 = 1;
#[cfg(not(target_arch = "wasm32"))]
const THUMB_CACHE_HEADER: usize = 40;

/// A stable, path-only cache name. The stamp lives in the header, so a modified file overwrites
/// the same cache entry instead of leaving old versions behind.
#[cfg(not(target_arch = "wasm32"))]
fn thumbnail_cache_path(dir: &Path, path: &str) -> PathBuf {
    let normalized = path.replace('\\', "/").to_ascii_lowercase();
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in normalized.bytes().chain(b"pcthumb-v1".iter().copied()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    dir.join(format!("{hash:016x}.pcthumb"))
}

#[cfg(not(target_arch = "wasm32"))]
fn cache_stamp(modified: Option<std::time::SystemTime>) -> (i64, u32) {
    match modified.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()) {
        Some(d) => (d.as_secs() as i64, d.subsec_nanos()),
        None => (0, 0),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_persistent_thumbnail(cache_dir: Option<&Path>, path: &str, key: CacheKey) -> Option<ColorImage> {
    let CacheKey::DiskFile { modified, len } = key else { return None };
    let bytes = std::fs::read(thumbnail_cache_path(cache_dir?, path)).ok()?;
    if bytes.len() < THUMB_CACHE_HEADER || &bytes[0..8] != THUMB_CACHE_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    if version != THUMB_CACHE_VERSION {
        return None;
    }
    let secs = i64::from_le_bytes(bytes[12..20].try_into().ok()?);
    let nanos = u32::from_le_bytes(bytes[20..24].try_into().ok()?);
    let cached_len = u64::from_le_bytes(bytes[24..32].try_into().ok()?);
    let width = u32::from_le_bytes(bytes[32..36].try_into().ok()?) as usize;
    let height = u32::from_le_bytes(bytes[36..40].try_into().ok()?) as usize;
    let (now_secs, now_nanos) = cache_stamp(modified);
    if cached_len != len || secs != now_secs || nanos != now_nanos || width == 0 || height == 0 || width > 4096 || height > 4096 {
        return None;
    }
    let img = photocraft_codecs::decode_with(&bytes[THUMB_CACHE_HEADER..], &photocraft_codecs::DecodeOptions::default()).ok()?;
    if img.width() as usize != width || img.height() as usize != height {
        return None;
    }
    let rgba = img.convert(photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8);
    if rgba.data().len() != width * height * 4 {
        return None;
    }
    Some(ColorImage::from_rgba_unmultiplied([width, height], rgba.data()))
}

#[cfg(not(target_arch = "wasm32"))]
fn write_persistent_thumbnail(cache_dir: Option<&Path>, path: &str, key: CacheKey, image: &ColorImage) {
    let (Some(dir), CacheKey::DiskFile { modified, len }) = (cache_dir, key) else { return };
    let (secs, nanos) = cache_stamp(modified);
    let width = image.size[0] as u32;
    let height = image.size[1] as u32;
    let rgba: Vec<u8> = image.pixels.iter().flat_map(|px| px.to_array()).collect();
    let Some(codec_img) = photocraft_codecs::Image::from_u8(width, height, photocraft_codecs::ChannelLayout::Rgba, rgba).ok() else {
        return;
    };
    let Ok(png) = photocraft_codecs::encode(&codec_img, photocraft_codecs::Format::Png, &photocraft_codecs::EncodeOptions::default()) else {
        return;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let mut bytes = Vec::with_capacity(THUMB_CACHE_HEADER + png.len());
    bytes.extend_from_slice(THUMB_CACHE_MAGIC);
    bytes.extend_from_slice(&THUMB_CACHE_VERSION.to_le_bytes());
    bytes.extend_from_slice(&secs.to_le_bytes());
    bytes.extend_from_slice(&nanos.to_le_bytes());
    bytes.extend_from_slice(&len.to_le_bytes());
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    bytes.extend_from_slice(&png);

    let dest = thumbnail_cache_path(dir, path);
    let tmp = dest.with_extension(format!("tmp-{}", std::process::id()));
    if std::fs::write(&tmp, &bytes).is_err() {
        return;
    }
    if std::fs::rename(&tmp, &dest).is_err() {
        let _ = std::fs::remove_file(&dest);
        let _ = std::fs::rename(&tmp, &dest);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn load_or_cache_thumbnail(path: &str, file_len: u64, key: CacheKey, cache_dir: Option<PathBuf>) -> Option<ColorImage> {
    if let Some(image) = read_persistent_thumbnail(cache_dir.as_deref(), path, key) {
        return Some(image);
    }
    let image = load_thumbnail_image_bounded(path, file_len)?;
    write_persistent_thumbnail(cache_dir.as_deref(), path, key, &image);
    Some(image)
}

#[derive(Clone)]
pub(crate) struct ThumbnailEntry {
    pub(crate) key: CacheKey,
    pub(crate) texture: Option<TextureHandle>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) last_checked: std::time::Instant,
}

/// Cache for loaded recent file preview textures.
#[derive(Default)]
pub(crate) struct ThumbnailCache {
    pub(crate) entries: HashMap<String, ThumbnailEntry>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) was_focused: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) in_flight: HashMap<String, u64>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) next_req_id: u64,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) pending: Vec<(String, u64, CacheKey, Option<ColorImage>)>,
}

#[cfg(not(target_arch = "wasm32"))]
const MAX_CONCURRENT_THUMBNAIL_LOADS: usize = 1;

/// Minimum time between two live-document thumbnail compositions for the same path.
#[cfg(all(not(target_arch = "wasm32"), not(test)))]
const OPEN_DOC_REGEN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);
#[cfg(all(not(target_arch = "wasm32"), test))]
const OPEN_DOC_REGEN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

#[cfg(not(target_arch = "wasm32"))]
fn load_thumbnail_catching_panic(load: impl FnOnce() -> Option<ColorImage>) -> Option<ColorImage> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(load)).ok().flatten()
}

impl ThumbnailCache {
    /// Invalidate the cached thumbnail for a single path (e.g. after save, open, or remove).
    /// Matches slash direction and Windows letter case too, so a save under a differently
    /// spelled path cannot leave the calendar showing the old cover.
    pub(crate) fn invalidate(&mut self, path: &str) {
        self.entries.retain(|key, _| !paths_match(key, path));
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.in_flight.retain(|key, _| !paths_match(key, path));
            self.pending.retain(|(p, ..)| !paths_match(p, path));
        }
    }

    /// Clear all cached thumbnails (e.g. on Clear Recent Files).
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.in_flight.clear();
            self.pending.clear();
        }
    }
}

/// Check if two path strings match, tolerating slash direction and Windows case differences.
pub(crate) fn paths_match(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    #[cfg(windows)]
    {
        let a_norm = a.replace('\\', "/");
        let b_norm = b.replace('\\', "/");
        a_norm.eq_ignore_ascii_case(&b_norm)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Downscale an RGBA8 buffer to fit within `max_dim` on its longest side.
#[cfg(not(target_arch = "wasm32"))]
fn downsample_rgba(w: u32, h: u32, src_data: &[u8], max_dim: u32) -> Option<ColorImage> {
    if w == 0 || h == 0 || src_data.len() != (w as usize) * (h as usize) * 4 {
        return None;
    }
    let (tw, th) = if w > max_dim || h > max_dim {
        let scale = (max_dim as f32) / (w.max(h) as f32);
        (((w as f32) * scale).round().max(1.0) as u32, ((h as f32) * scale).round().max(1.0) as u32)
    } else {
        (w, h)
    };
    if tw == w && th == h {
        Some(ColorImage::from_rgba_unmultiplied([w as usize, h as usize], src_data))
    } else {
        let mut thumb_px = vec![0u8; (tw as usize) * (th as usize) * 4];
        for y in 0..th {
            let sy = ((y as f32 / th as f32) * h as f32) as usize;
            for x in 0..tw {
                let sx = ((x as f32 / tw as f32) * w as f32) as usize;
                let src_idx = (sy * w as usize + sx) * 4;
                let dst_idx = (y as usize * tw as usize + x as usize) * 4;
                if src_idx + 4 <= src_data.len()
                    && dst_idx + 4 <= thumb_px.len()
                    && let Some(src) = src_data.get(src_idx..src_idx + 4)
                    && let Some(dst) = thumb_px.get_mut(dst_idx..dst_idx + 4)
                {
                    dst.copy_from_slice(src);
                }
            }
        }
        Some(ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &thumb_px))
    }
}

/// Read a PSD/PSB thumbnail preview by streaming only the header and image resources section.
///
/// Bounded range reader: inspects the 26-byte header and reads only the resource blocks
/// section (up to 32 MB), extracting resource 1036 (JFIF JPEG) or 1033 without reading
/// the layer records, channel data, or multi-gigabyte merged payload. If no embedded thumbnail
/// exists, fallback composite decoding is only permitted if header dimensions are <= 2048x2048
/// and the total file size on disk is <= 64 MB.
#[cfg(not(target_arch = "wasm32"))]
fn read_psd_thumbnail_bounded(path: &Path, file_len: u64, max_dim: u32) -> Option<ColorImage> {
    use std::fs::File;
    use std::io::{Read, Seek, SeekFrom};

    let mut file = File::open(path).ok()?;

    // 1. Read 26-byte header
    let mut header = [0u8; 26];
    file.read_exact(&mut header).ok()?;

    if &header[0..4] != b"8BPS" {
        return None;
    }
    let version = u16::from_be_bytes([header[4], header[5]]);
    if version != 1 && version != 2 {
        return None;
    }
    let channels = u16::from_be_bytes([header[12], header[13]]);
    let height = u32::from_be_bytes([header[14], header[15], header[16], header[17]]);
    let width = u32::from_be_bytes([header[18], header[19], header[20], header[21]]);
    let depth = u16::from_be_bytes([header[22], header[23]]);

    // 2. Read color mode data length (4 bytes)
    let mut cmd_len_buf = [0u8; 4];
    file.read_exact(&mut cmd_len_buf).ok()?;
    let cmd_len = u32::from_be_bytes(cmd_len_buf);
    if cmd_len > 16 * 1024 * 1024 {
        return None;
    }
    file.seek(SeekFrom::Current(cmd_len as i64)).ok()?;

    // 3. Read image resources section length (4 bytes)
    let mut res_len_buf = [0u8; 4];
    file.read_exact(&mut res_len_buf).ok()?;
    let res_len = u32::from_be_bytes(res_len_buf);

    // 4. Read only the resources section (bounded up to 32 MB and within file length)
    if res_len > 0 && res_len <= 32 * 1024 * 1024 && (res_len as u64) <= file_len {
        let mut res_bytes = vec![0u8; res_len as usize];
        if file.read_exact(&mut res_bytes).is_ok()
            && let Ok((resources, _)) = photocraft_psd::tiff::resources_from_bytes(&res_bytes)
        {
            let decode_opts = photocraft_codecs::DecodeOptions {
                limits: photocraft_codecs::Limits { max_width: 4096, max_height: 4096, max_pixels: 4096 * 4096, max_alloc: 4096 * 4096 * 4 },
                ..Default::default()
            };
            for r in &resources {
                if (r.id == photocraft_psd::resources::ids::THUMBNAIL || r.id == photocraft_psd::resources::ids::THUMBNAIL_PS4)
                    && let Some(jfif) = r.data.get(28..)
                    && let Ok(img) = photocraft_codecs::decode_with(jfif, &decode_opts)
                {
                    let rgba = img.convert(photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8);
                    if rgba.data().len() == rgba.width() as usize * rgba.height() as usize * 4 {
                        return downsample_rgba(rgba.width(), rgba.height(), rgba.data(), max_dim);
                    }
                }
            }
        }
    }

    // 5. Fallback for PSDs without embedded JFIF preview:
    // First, check header dimensions: must be <= 2048x2048 before reading any more of the file!
    if width == 0 || height == 0 || width > 2048 || height > 2048 {
        return None;
    }

    // Second, enforce input budget: if the file size on disk exceeds 64 MB, do NOT allocate/read the whole document
    const MAX_FALLBACK_FILE_SIZE: u64 = 64 * 1024 * 1024;
    if file_len > MAX_FALLBACK_FILE_SIZE {
        return None;
    }

    // Third, guard against uncompressed memory spikes / bombs from high channel counts or 32-bit depth:
    let sample_bytes: u64 = match depth {
        1 | 8 => 1,
        16 => 2,
        32 => 4,
        _ => return None,
    };
    const MAX_FALLBACK_DECODED_BYTES: u64 = 64 * 1024 * 1024;
    let decoded_bytes = (width as u64).checked_mul(height as u64)?.checked_mul(channels as u64)?.checked_mul(sample_bytes)?;
    if decoded_bytes > MAX_FALLBACK_DECODED_BYTES {
        return None;
    }

    // Fourth, within budget and safe dimensions: read file and decode merged composite
    let bytes = std::fs::read(path).ok()?;
    if let Ok(file) = photocraft_psd::PsdFile::from_bytes(&bytes)
        && let Ok(comp) = photocraft_io::merged_composite(&file)
    {
        let w = file.header.width;
        let h = file.header.height;
        if w > 0 && h > 0 && comp.len() == (w as usize) * (h as usize) {
            let mut raw_bytes = Vec::with_capacity(comp.len() * 4);
            for &[r, g, b, a] in comp.iter() {
                raw_bytes.push((r.clamp(0.0, 1.0) * 255.0).round() as u8);
                raw_bytes.push((g.clamp(0.0, 1.0) * 255.0).round() as u8);
                raw_bytes.push((b.clamp(0.0, 1.0) * 255.0).round() as u8);
                raw_bytes.push((a.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
            return downsample_rgba(w, h, &raw_bytes, max_dim);
        }
    }

    None
}

/// Load thumbnail image with bounded streaming I/O and strict size limits.
#[cfg(not(target_arch = "wasm32"))]
fn load_thumbnail_image_bounded(path: &str, file_len: u64) -> Option<ColorImage> {
    load_scaled_image_bounded(path, file_len, 256)
}

/// Load `path` scaled into `max_dim` for the Home screen's large preview.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn load_preview_image_bounded(path: &str, file_len: u64) -> Option<ColorImage> {
    load_scaled_image_bounded(path, file_len, 1024)
}

/// TIFFs are often much larger than the generic thumbnail budget: a 6000 × 4000 RGB scan is
/// 72 MB with no compression, and 16-bit or CMYK files are larger still. They do not take the
/// generic 4096 px / 64 MB full-image path; see [`load_tiff_scaled_bounded`].
///
/// The codec decodes from a byte slice, so this path does hold one copy of the file in memory.
/// Layered TIFF artwork routinely reaches several hundred megabytes (16-bit scans and layered
/// saves run past 700 MB), so the budget is a gigabyte rather than the old 256 MB, which silently
/// dropped every larger file's thumbnail. One thumbnail load runs at a time, and the result is
/// cached on disk; past this budget the cell keeps its placeholder instead of risking the whole
/// file in memory.
#[cfg(not(target_arch = "wasm32"))]
const MAX_TIFF_THUMBNAIL_FILE_SIZE: u64 = 1024 * 1024 * 1024;

/// Decode `path` at a bounded size: PSD resources / `.pcraft` thumbnails are downsampled from
/// their embedded preview, flat rasters from their full image. Inputs and allocations stay under
/// the same budgets as thumbnails, so a large preview never reads a multi-gigabyte file.
#[cfg(not(target_arch = "wasm32"))]
fn load_scaled_image_bounded(path: &str, file_len: u64, max_dim: u32) -> Option<ColorImage> {
    let std_path = Path::new(path);
    let ext = std_path.extension().and_then(|e| e.to_str()).unwrap_or("");

    // 1. PSD / PSB: read header and resources with bounded range reading
    if ext.eq_ignore_ascii_case("psd") || ext.eq_ignore_ascii_case("psb") {
        return read_psd_thumbnail_bounded(std_path, file_len, max_dim);
    }

    // 2. SSSP: C3 stores one PNG preview per save head. Reading that page beats assembling
    //    RGBA16Float tiles, and a project is routinely far past the generic file budget.
    if ext.eq_ignore_ascii_case("sssp") {
        return read_sssp_thumbnail_bounded(std_path, max_dim);
    }

    // 3. TIFF / BigTIFF: use an embedded pyramid page or decode in bands, not a full image.
    //    A file merely named `.tif` falls through to the generic detector when this fails.
    if ext.eq_ignore_ascii_case("tif") || ext.eq_ignore_ascii_case("tiff") {
        if let Some(thumb) = load_tiff_scaled_bounded(std_path, file_len, max_dim) {
            return Some(thumb);
        }
    }

    // Enforce 64 MB input budget for all other file types (.pcraft, PNG, JPEG, etc.)
    const MAX_THUMBNAIL_FILE_SIZE: u64 = 64 * 1024 * 1024;
    if file_len > MAX_THUMBNAIL_FILE_SIZE {
        return None;
    }

    // Guard against decompression bombs: bound decoder allocation and dimensions up front
    let decode_opts = photocraft_codecs::DecodeOptions {
        limits: photocraft_codecs::Limits { max_width: 4096, max_height: 4096, max_pixels: 4096 * 4096, max_alloc: 4096 * 4096 * 4 },
        ..Default::default()
    };

    // 3. If .pcraft, read the embedded thumbnail PNG
    if ext.eq_ignore_ascii_case("pcraft") {
        if std_path.is_dir() {
            let thumb_path = std_path.join("thumb.png");
            if let Ok(thumb_meta) = std::fs::metadata(&thumb_path)
                && thumb_meta.len() <= MAX_THUMBNAIL_FILE_SIZE
                && let Ok(bytes) = std::fs::read(&thumb_path)
                && let Ok(img) = photocraft_codecs::decode_with(&bytes, &decode_opts)
            {
                let rgba = img.convert(photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8);
                if rgba.data().len() == rgba.width() as usize * rgba.height() as usize * 4 {
                    return downsample_rgba(rgba.width(), rgba.height(), rgba.data(), max_dim);
                }
            }
        } else if let Ok(bytes) = std::fs::read(std_path)
            && let Ok(Some(png_bytes)) = photocraft_format::read_thumbnail(&bytes)
            && let Ok(img) = photocraft_codecs::decode_with(&png_bytes, &decode_opts)
        {
            let rgba = img.convert(photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8);
            if rgba.data().len() == rgba.width() as usize * rgba.height() as usize * 4 {
                return downsample_rgba(rgba.width(), rgba.height(), rgba.data(), max_dim);
            }
        }
        return None;
    }

    // 4. Flat raster formats (PNG, JPG, WebP, TIFF, GIF, BMP, etc.)
    if let Ok(bytes) = std::fs::read(std_path)
        && let Ok(img) = photocraft_codecs::decode_with(&bytes, &decode_opts)
    {
        let (w, h) = img.dimensions();
        // Guard against decompression bombs: don't expand > 4096 images to gigabytes of RGBA
        if w > 0 && h > 0 && w <= 4096 && h <= 4096 {
            let rgba = img.convert(photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8);
            return downsample_rgba(w, h, rgba.data(), max_dim);
        }
    }

    None
}

/// An `.sssp` file's thumbnail, whatever wrote it. `photocraft_io::sssp::thumbnail_png` answers
/// with C3's SQLite container preview, a composite of that container's layers when it has none, or
/// the OpenRaster composite the iOS build's `.sssp` archives need — none of which is a flat image
/// the generic decoders below could open.
#[cfg(not(target_arch = "wasm32"))]
fn read_sssp_thumbnail_bounded(path: &Path, max_dim: u32) -> Option<ColorImage> {
    const MAX_PREVIEW_BYTES: usize = 64 * 1024 * 1024;
    let bytes = photocraft_io::sssp::thumbnail_png(path, max_dim)?;
    if bytes.len() > MAX_PREVIEW_BYTES {
        return None;
    }
    let decode_opts = photocraft_codecs::DecodeOptions {
        limits: photocraft_codecs::Limits {
            max_width: 8192,
            max_height: 8192,
            max_pixels: 8192 * 8192,
            max_alloc: 256 * 1024 * 1024,
        },
        ..Default::default()
    };
    let img = photocraft_codecs::decode_with(&bytes, &decode_opts).ok()?;
    let (w, h) = img.dimensions();
    let rgba = img.convert(photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8);
    if w == 0 || h == 0 || rgba.data().len() != w as usize * h as usize * 4 {
        return None;
    }
    downsample_rgba(w, h, rgba.data(), max_dim)
}

#[cfg(not(target_arch = "wasm32"))]
const TIFF_THUMBNAIL_DECODE_BUDGET: u64 = 256 * 1024 * 1024;

#[cfg(not(target_arch = "wasm32"))]
fn tiff_thumbnail_limits() -> photocraft_codecs::Limits {
    let mut limits = photocraft_codecs::Limits::banded();
    limits.max_alloc = TIFF_THUMBNAIL_DECODE_BUDGET;
    limits
}

/// Load a TIFF thumbnail without decoding its full-resolution image into one RGBA buffer.
///
/// A Photoshop-style image pyramid's reduced page is used when it is large enough; otherwise
/// [`TiffBands`](photocraft_codecs::TiffBands) hands over bands that are sampled straight into
/// the target size. This keeps a 6000 × 4000 scan from tripping the generic 4096 px / 64 MB path.
#[cfg(not(target_arch = "wasm32"))]
fn load_tiff_scaled_bounded(path: &Path, file_len: u64, max_dim: u32) -> Option<ColorImage> {
    if file_len > MAX_TIFF_THUMBNAIL_FILE_SIZE || max_dim == 0 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;

    // A reduced-resolution page (NewSubfileType 1, Photoshop's "Save Image Pyramid") is already
    // close to the requested size. Pick the smallest one that still covers the long side.
    if let Ok(info) = photocraft_codecs::tiff_info(&bytes)
        && let Some((page, _)) = info
            .pages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.kind == photocraft_codecs::TiffPageKind::ReducedResolution)
            .filter(|(_, p)| p.width > 0 && p.height > 0 && p.width.max(p.height) >= max_dim && p.width <= 8192 && p.height <= 8192)
            .min_by_key(|(_, p)| u64::from(p.width) * u64::from(p.height))
    {
        let opts = photocraft_codecs::DecodeOptions {
            limits: photocraft_codecs::Limits { max_width: 8192, max_height: 8192, max_pixels: 8192 * 8192, max_alloc: TIFF_THUMBNAIL_DECODE_BUDGET },
            ..Default::default()
        };
        if let Ok(img) = photocraft_codecs::decode_tiff_page(&bytes, page, &opts) {
            let (w, h) = img.dimensions();
            let rgba = img.convert(photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8);
            if rgba.data().len() == w as usize * h as usize * 4 {
                return downsample_rgba(w, h, rgba.data(), max_dim);
            }
        }
    }

    // No usable pyramid page: sample each decoded band into the thumbnail as it arrives.
    let mut bands = photocraft_codecs::TiffBands::open(&bytes, None, &tiff_thumbnail_limits()).ok()?.upright();
    let (w, h) = bands.dimensions();
    let (tw, th) = thumbnail_size(w, h, max_dim);
    if tw == 0 || th == 0 {
        return None;
    }
    let mut out = vec![0u8; tw as usize * th as usize * 4];
    let mut covered = false;
    bands
        .decode(|x, y, group| -> Result<(), photocraft_codecs::CodecError> {
            let rgba = group.convert(photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8);
            let (gw, gh) = rgba.dimensions();
            let data = rgba.data();
            if data.len() != gw as usize * gh as usize * 4 {
                return Ok(());
            }
            for ty in 0..th {
                let sy = sample_at(ty, th, h);
                if sy < y || sy >= y.saturating_add(gh) {
                    continue;
                }
                let ly = (sy - y) as usize;
                for tx in 0..tw {
                    let sx = sample_at(tx, tw, w);
                    if sx < x || sx >= x.saturating_add(gw) {
                        continue;
                    }
                    let lx = (sx - x) as usize;
                    let si = (ly * gw as usize + lx) * 4;
                    let di = (ty as usize * tw as usize + tx as usize) * 4;
                    if let (Some(src), Some(dst)) = (data.get(si..si + 4), out.get_mut(di..di + 4)) {
                        dst.copy_from_slice(src);
                        covered = true;
                    }
                }
            }
            Ok(())
        })
        .ok()?;
    covered.then(|| ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &out))
}

/// Target size for a thumbnail, preserving the aspect ratio and never upscaling.
#[cfg(not(target_arch = "wasm32"))]
fn thumbnail_size(w: u32, h: u32, max_dim: u32) -> (u32, u32) {
    if w == 0 || h == 0 || max_dim == 0 {
        return (0, 0);
    }
    if w <= max_dim && h <= max_dim {
        return (w, h);
    }
    let long = w.max(h);
    let (tw, th) = if w >= h {
        (max_dim, (u64::from(h) * u64::from(max_dim) / u64::from(long)) as u32)
    } else {
        ((u64::from(w) * u64::from(max_dim) / u64::from(long)) as u32, max_dim)
    };
    (tw.max(1), th.max(1))
}

/// Nearest source pixel for a target pixel at `target` of `target_len` over `source_len`.
#[cfg(not(target_arch = "wasm32"))]
fn sample_at(target: u32, target_len: u32, source_len: u32) -> u32 {
    if target_len == 0 {
        return 0;
    }
    ((u64::from(target) * u64::from(source_len)) / u64::from(target_len)) as u32
}

/// Drain completed asynchronous thumbnail results and update the texture cache on the UI thread.
#[cfg(not(target_arch = "wasm32"))]
fn drain_pending_thumbnails(app: &PhotocraftApp, ctx: &egui::Context, opts: TextureOptions) {
    let pending: Vec<(String, u64, CacheKey, Option<ColorImage>)> = {
        let mut cache = app.thumbnail_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.pending.is_empty() {
            return;
        }
        std::mem::take(&mut cache.pending)
    };

    let mut cache = app.thumbnail_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    for (path, req_id, key, opt_img) in pending {
        if cache.in_flight.get(&path).copied() == Some(req_id) {
            cache.in_flight.remove(&path);
        } else {
            continue;
        }
        // If the document is currently open in the session, do not overwrite its live in-memory thumbnail
        if app.session.documents().iter().any(|d| d.path.as_deref().is_some_and(|p| paths_match(p, &path))) {
            continue;
        }
        let tex = opt_img.map(|ci| {
            if let Some(existing) = cache.entries.get_mut(&path).and_then(|e| e.texture.as_mut()) {
                existing.set(ci, opts);
                existing.clone()
            } else {
                ctx.load_texture(format!("recent_thumb_{path}"), ci, opts)
            }
        });
        cache.entries.insert(path, ThumbnailEntry { key, texture: tex, last_checked: std::time::Instant::now() });
    }
}

/// The sampling Home's thumbnails are uploaded with: linear both ways, clamped, with mipmaps
/// (a 256 px cover is shrunk into a 46–132 px cell).
fn thumbnail_texture_options() -> TextureOptions {
    TextureOptions {
        magnification: egui::TextureFilter::Linear,
        minification: egui::TextureFilter::Linear,
        wrap_mode: egui::TextureWrapMode::ClampToEdge,
        mipmap_mode: Some(egui::TextureFilter::Linear),
    }
}

/// Apply finished background thumbnail decodes without starting a new load. The calendar lays out
/// months it does not show, so the cell that asked for a result may have scrolled away by the time
/// it lands; this keeps the queue moving even when no visible cell asks this frame.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn pump_thumbnail_results(app: &PhotocraftApp, ctx: &egui::Context) {
    drain_pending_thumbnails(app, ctx, thumbnail_texture_options());
}

/// Retrieve, lazily load, or regenerate the preview texture for `path`.
///
/// If `path` is currently open in `app.session`, the thumbnail is rendered from
/// the live document composite and re-rendered whenever its revision changes.
/// If `path` is closed, the thumbnail is decoded from disk in the background (or inline
/// in non-background test environments), with bounded range reads and input budgets.
pub(crate) fn get_or_load_thumbnail(app: &PhotocraftApp, ctx: &egui::Context, path: &str) -> Option<TextureHandle> {
    let opts = thumbnail_texture_options();

    #[cfg(not(target_arch = "wasm32"))]
    drain_pending_thumbnails(app, ctx, opts);

    // 1. Is this document currently open in the session?
    if let Some(st) = app.session.documents().iter().find(|d| d.path.as_deref().is_some_and(|p| paths_match(p, path))) {
        let current_key = CacheKey::OpenDoc { revision: st.revision };
        let mut cache = app.thumbnail_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = cache.entries.get(path)
            && entry.key == current_key
        {
            return entry.texture.clone();
        }

        // Composing the live document runs on the UI thread, so while the document is
        // being edited regenerate at most once per interval and show the previous preview
        // in between. A repaint is scheduled so the final revision is still picked up.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(entry) = cache.entries.get(path)
            && matches!(entry.key, CacheKey::OpenDoc { .. })
            && entry.texture.is_some()
        {
            let since = entry.last_checked.elapsed();
            if since < OPEN_DOC_REGEN_INTERVAL {
                ctx.request_repaint_after(OPEN_DOC_REGEN_INTERVAL.saturating_sub(since));
                return entry.texture.clone();
            }
        }

        let rgba = photocraft_compose::thumbnail(&st.doc, 256);
        let color_image = ColorImage::from_rgba_unmultiplied([rgba.width as usize, rgba.height as usize], &rgba.pixels);

        let tex = if let Some(existing) = cache.entries.get_mut(path).and_then(|e| e.texture.as_mut()) {
            existing.set(color_image, opts);
            existing.clone()
        } else {
            ctx.load_texture(format!("recent_thumb_{path}"), color_image, opts)
        };

        cache.entries.insert(
            path.to_string(),
            ThumbnailEntry {
                key: current_key,
                texture: Some(tex.clone()),
                #[cfg(not(target_arch = "wasm32"))]
                last_checked: std::time::Instant::now(),
            },
        );
        return Some(tex);
    }

    // 2. Otherwise inspect the file on disk
    #[cfg(not(target_arch = "wasm32"))]
    {
        #[cfg(test)]
        const RECHECK_INTERVAL: std::time::Duration = std::time::Duration::from_millis(10);
        #[cfg(not(test))]
        const RECHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);

        let (focus_gained, cached_entry, is_in_flight) = {
            let mut cache = app.thumbnail_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let focused = ctx.input(|i| i.focused);
            let focus_gained = focused && !cache.was_focused;
            if focus_gained {
                cache.was_focused = true;
            } else if !focused {
                cache.was_focused = false;
            }

            let entry = cache.entries.get(path).cloned();
            let in_flight = cache.in_flight.contains_key(path);
            (focus_gained, entry, in_flight)
        };

        // Fast path: if already cached and neither focus gained nor recheck interval elapsed,
        // return the texture immediately from memory without touching the filesystem.
        if !focus_gained
            && let Some(entry) = &cached_entry
            && entry.last_checked.elapsed() < RECHECK_INTERVAL
        {
            // Wake up when the recheck interval ends, so a file edited outside the app (or
            // before an in-app save hook ran) gets its new cover without waiting for input.
            ctx.request_repaint_after(RECHECK_INTERVAL.saturating_sub(entry.last_checked.elapsed()));
            return entry.texture.clone();
        }

        let std_path = Path::new(path);
        let Ok(meta) = std::fs::metadata(std_path) else {
            let mut cache = app.thumbnail_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.entries.remove(path);
            cache.in_flight.remove(path);
            return None;
        };

        let current_key = CacheKey::DiskFile { modified: meta.modified().ok(), len: meta.len() };

        if let Some(entry) = &cached_entry
            && entry.key == current_key
        {
            let mut cache = app.thumbnail_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(e) = cache.entries.get_mut(path) {
                e.last_checked = std::time::Instant::now();
            }
            return entry.texture.clone();
        }

        if is_in_flight {
            return cached_entry.and_then(|e| e.texture);
        }

        if app.background_jobs {
            let req_id = {
                let mut cache = app.thumbnail_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if cache.in_flight.len() >= MAX_CONCURRENT_THUMBNAIL_LOADS {
                    return cached_entry.and_then(|e| e.texture);
                }
                let id = cache.next_req_id;
                cache.next_req_id = cache.next_req_id.wrapping_add(1);
                cache.in_flight.insert(path.to_string(), id);
                id
            };
            let cache_arc = std::sync::Arc::clone(&app.thumbnail_cache);
            let ctx_clone = ctx.clone();
            let path_str = path.to_string();
            let key_clone = current_key;
            let file_len = meta.len();
            let cache_dir = app.thumbnail_cache_dir.clone();
            std::thread::spawn(move || {
                let opt_img = load_thumbnail_catching_panic(|| load_or_cache_thumbnail(&path_str, file_len, key_clone, cache_dir));
                let mut cache = cache_arc.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                // Only enqueue if this request generation is still the active one
                if cache.in_flight.get(&path_str).copied() == Some(req_id) {
                    cache.pending.push((path_str, req_id, key_clone, opt_img));
                    ctx_clone.request_repaint();
                }
            });
            cached_entry.and_then(|e| e.texture)
        } else {
            let cache_dir = app.thumbnail_cache_dir.clone();
            let opt_img = load_or_cache_thumbnail(path, meta.len(), current_key, cache_dir);
            let tex = opt_img.map(|ci| {
                let mut cache = app.thumbnail_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(existing) = cache.entries.get_mut(path).and_then(|e| e.texture.as_mut()) {
                    existing.set(ci, opts);
                    existing.clone()
                } else {
                    ctx.load_texture(format!("recent_thumb_{path}"), ci, opts)
                }
            });
            let mut cache = app.thumbnail_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.entries.insert(path.to_string(), ThumbnailEntry { key: current_key, texture: tex.clone(), last_checked: std::time::Instant::now() });
            tex
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = ctx;
        let _ = path;
        None
    }
}

/// Action output from the recent files view.
pub(crate) enum RecentAction {
    Open(String),
    Remove(String),
    Clear,
    /// Today's calendar cell "+": opens the New Document dialog.
    NewDocument,
}

/// Row height in list view.
pub const LIST_ROW_HEIGHT: f32 = 34.0;

fn fit_image_rect(image_size: Vec2, bounds: Rect) -> Rect {
    if image_size.x > 0.0 && image_size.y > 0.0 {
        let scale = (bounds.width() / image_size.x).min(bounds.height() / image_size.y);
        Rect::from_center_size(bounds.center(), image_size * scale)
    } else {
        bounds
    }
}

/// The formats the Home search can filter by: every readable codec plus the layered,
/// document and camera-raw families that PhotoCraft opens with its own readers.
pub(crate) fn supported_formats() -> Vec<(&'static str, String)> {
    let mut formats = vec![
        ("RAW", "dng, cr2, cr3, nef, arw, raf, orf, rw2".to_owned()),
        ("PSD", "psd, psb".to_owned()),
        ("PCRAFT", "pcraft".to_owned()),
        ("ORA", "ora".to_owned()),
        ("SSSP", "sssp".to_owned()),
    ];
    for format in photocraft_codecs::Format::ALL {
        if format.caps().read {
            formats.push((format.name(), format.extensions().join(", ")));
        }
    }
    formats
}

fn is_raw_extension(extension: &str) -> bool {
    matches!(
        extension,
        "dng" | "cr2" | "cr3" | "nef" | "nrw" | "arw" | "srf" | "sr2" | "raf" | "orf" | "rw2" | "pef" | "raw" | "3fr" | "fff" | "iiq" | "mos" | "mrw" | "x3f"
    )
}

/// A human-readable format name for a file, used by search results and the format filter.
pub(crate) fn file_format_label(path: &str) -> &'static str {
    let extension = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    if is_raw_extension(&extension) {
        return "RAW";
    }
    match extension.as_str() {
        "psd" | "psb" => return "PSD",
        "pcraft" => return "PCRAFT",
        "ora" => return "ORA",
        "sssp" => return "SSSP",
        _ => {}
    }
    photocraft_codecs::from_extension(&extension).map(|format| format.name()).unwrap_or("FILE")
}

fn search_matches(path: &str, date: NaiveDate, query: &str, format: Option<&str>) -> bool {
    if let Some(format) = format
        && !file_format_label(path).eq_ignore_ascii_case(format)
    {
        return false;
    }
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }

    let name = crate::file_open::display_name(path).to_lowercase();
    let extension = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    let format_label = file_format_label(path).to_lowercase();
    if name.contains(&query) || extension.contains(&query) || format_label.contains(&query) {
        return true;
    }

    let year = date.year();
    let month = date.month();
    let day = date.day();
    let dates = [
        format!("{year:04}-{month:02}-{day:02}"),
        format!("{year:04}/{month:02}/{day:02}"),
        format!("{year}年{month}月{day}日"),
        format!("{month}月{day}日"),
        format!("{year:04}-{month:02}"),
        format!("{year}年{month}月"),
        format!("{year:04}/{month:02}"),
    ];
    dates.iter().any(|text| text.contains(&query))
}

/// Rows of files matching the toolbar's text and format filters, newest first.
fn show_search_results(app: &mut PhotocraftApp, ui: &mut Ui, data: &crate::home_recent_calendar::CalendarData, width: f32) -> Option<RecentAction> {
    let t = Tokens::get(ui.ctx());
    let query = app.home_calendar.query.trim().to_lowercase();
    let format = app.home_calendar.format.clone();

    let matches: Vec<&(NaiveDate, String)> = data.dated.iter().filter(|(date, path)| search_matches(path, *date, &query, format.as_deref())).collect();

    ui.label(egui::RichText::new(format!("{} {}", matches.len(), tl!("Results"))).size(12.0).color(t.text_dim));
    ui.add_space(8.0);

    if matches.is_empty() {
        ui.label(egui::RichText::new(tl!("No matching files")).size(13.0).color(t.text_dim));
        return None;
    }

    let lang = crate::i18n::current();
    let mut action = None;
    for (date, path) in matches {
        let thumb = get_or_load_thumbnail(app, ui.ctx(), path);
        if let Some(act) = render_search_row(ui, path, *date, thumb.as_ref(), width, lang.code()) {
            action = Some(act);
        }
    }
    action
}

fn render_search_row(ui: &mut Ui, path: &str, date: NaiveDate, thumb: Option<&TextureHandle>, width: f32, lang: &str) -> Option<RecentAction> {
    let t = Tokens::get(ui.ctx());
    let (row, resp) = ui.allocate_exact_size(vec2(width, 44.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(row, t.radius_sm, t.hover);
    }

    let thumb_box = Rect::from_center_size(pos2(row.left() + 22.0, row.center().y), vec2(32.0, 32.0));
    ui.painter().rect_filled(thumb_box, t.radius_sm, t.field);
    if let Some(texture) = thumb {
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        ui.painter().image(texture.id(), fit_image_rect(texture.size_vec2(), thumb_box), uv, Color32::WHITE);
    } else {
        icons::paint(ui, thumb_box, "file", 16.0, t.text_dim);
    }

    let name = crate::file_open::display_name(path);
    let format = file_format_label(path);
    let date_label = crate::home_recent_calendar::day_caption(lang, date);

    let format_width = 64.0;
    let date_width = 96.0;
    let format_rect = Rect::from_min_max(pos2(row.right() - format_width - 12.0, row.top() + 14.0), pos2(row.right() - 12.0, row.bottom() - 14.0));
    let date_right = format_rect.left() - 12.0;
    let name_max = (date_right - date_width - (row.left() + 46.0)).max(60.0);
    let name_galley = crate::tab_strip::elided(ui, &name, crate::theme::semibold(12.5), t.text, name_max);
    ui.painter().galley(pos2(row.left() + 46.0, row.center().y - name_galley.size().y / 2.0), name_galley, t.text);

    let date_galley = ui.painter().layout_no_wrap(date_label, egui::FontId::proportional(11.5), t.text_dim);
    ui.painter().galley(pos2(date_right - date_galley.size().x, row.center().y - date_galley.size().y / 2.0), date_galley, t.text_dim);

    ui.painter().rect_filled(format_rect, 3.0, t.field);
    ui.painter().rect_stroke(format_rect, 3.0, Stroke::new(1.0, t.field_border), egui::StrokeKind::Inside);
    let format_galley = ui.painter().layout_no_wrap(format.to_owned(), egui::FontId::proportional(10.5), t.text_dim);
    ui.painter().galley(
        pos2(format_rect.center().x - format_galley.size().x / 2.0, format_rect.center().y - format_galley.size().y / 2.0),
        format_galley,
        t.text_dim,
    );

    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
    let resp = resp.on_hover_text(path).on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() { Some(RecentAction::Open(path.to_owned())) } else { None }
}

/// Render a single row in list view with thumbnail icon.
pub(crate) fn render_list_row(
    ui: &mut Ui,
    path: &str,
    name: &str,
    folder: &str,
    thumb: Option<&TextureHandle>,
    row_width: f32,
    removable: bool,
) -> (Response, Option<RecentAction>) {
    let t = Tokens::get(ui.ctx());
    let (row, resp) = ui.allocate_exact_size(vec2(row_width, LIST_ROW_HEIGHT), Sense::click());
    let hovered = ui.rect_contains_pointer(row);
    if hovered {
        ui.painter().rect_filled(row, t.radius_sm, t.hover);
    }

    let close_rect = Rect::from_center_size(pos2(row.right() - 16.0, row.center().y), vec2(22.0, 22.0));
    let right_limit = if removable && hovered { close_rect.left() - 4.0 } else { row.right() - 10.0 };

    // Thumbnail icon on the left (24x24)
    let thumb_box = Rect::from_center_size(pos2(row.left() + 18.0, row.center().y), vec2(24.0, 24.0));
    ui.painter().rect_filled(thumb_box, t.radius_sm, t.field);
    if let Some(tex) = thumb {
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        ui.painter().image(tex.id(), fit_image_rect(tex.size_vec2(), thumb_box), uv, Color32::WHITE);
    } else {
        icons::paint(ui, thumb_box, "file", 14.0, t.text_dim);
    }

    let text_x = row.left() + 38.0;
    let name_g = crate::tab_strip::elided(ui, name, crate::theme::semibold(12.5), t.text, 220.0);
    let name_w = name_g.size().x;
    ui.painter().galley(pos2(text_x, row.center().y - name_g.size().y / 2.0), name_g, t.text);

    let folder_max = (right_limit - (text_x + name_w + 14.0)).max(0.0);
    if folder_max > 20.0 && !folder.is_empty() {
        let fg = crate::tab_strip::elided(ui, folder, egui::FontId::proportional(11.5), t.text_faint, folder_max);
        ui.painter().galley(pos2(right_limit - fg.size().x, row.center().y - fg.size().y / 2.0), fg, t.text_faint);
    }

    let mut action = None;
    if removable && hovered {
        let x_resp = ui.interact(close_rect, resp.id.with("remove"), Sense::click());
        let label = crate::i18n::fmt(tl!("Remove {name} from Recent"), &[("name", name)]);
        x_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
        let color = icons::button_chrome(ui, close_rect, false, x_resp.hovered());
        icons::paint(ui, close_rect, "x", 12.0, color);
        if x_resp.on_hover_text(tl!("Remove from Recent")).clicked() {
            action = Some(RecentAction::Remove(path.to_string()));
        }
    }

    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    let resp = resp.on_hover_text(path).on_hover_cursor(egui::CursorIcon::PointingHand);

    if resp.clicked() && action.is_none() {
        action = Some(RecentAction::Open(path.to_string()));
    }

    (resp, action)
}

/// Run a Recent-files menu or open action.
pub(crate) fn apply_recent_action(app: &mut PhotocraftApp, action: RecentAction) {
    match action {
        RecentAction::Open(path) => {
            if let Err(e) = app.open_path(&path) {
                app.open_failed(&crate::file_open::display_name(&path), &e);
            }
        }
        RecentAction::Remove(path) => app.remove_recent(&path),
        RecentAction::Clear => app.clear_recent(),
        RecentAction::NewDocument => {
            let fields = app.new_document_fields();
            app.ui.open_dialog(crate::state::DialogKind::NewDocument, fields);
        }
    }
}

/// The main entry point to render the Home Recent Files calendar or list.
pub(crate) fn show_home_recent(app: &mut PhotocraftApp, ui: &mut Ui, _recent: &[String], avail_width: f32, data: &crate::home_recent_calendar::CalendarData) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let opts = TextureOptions {
            magnification: egui::TextureFilter::Linear,
            minification: egui::TextureFilter::Linear,
            wrap_mode: egui::TextureWrapMode::ClampToEdge,
            mipmap_mode: Some(egui::TextureFilter::Linear),
        };
        drain_pending_thumbnails(app, ui.ctx(), opts);
    }

    let content_width = avail_width;
    // A source change scrolls the calendar back to its top.
    if app.home_calendar.take_scroll_top() {
        ui.scroll_to_cursor(Some(egui::Align::TOP));
    }

    // The search covers title, date and format; while it is active the calendar is replaced
    // by a flat result list. Clearing the field returns to the normal Home view.
    if !app.home_calendar.query.trim().is_empty() || app.home_calendar.format.is_some() {
        if let Some(action) = show_search_results(app, ui, data, content_width) {
            apply_recent_action(app, action);
        }
        return;
    }

    let view = app.ui.chrome.home_recent_view;

    if data.paths.is_empty() {
        let t = Tokens::get(ui.ctx());
        ui.label(egui::RichText::new(data.empty_message()).color(t.text_dim).size(13.0));
        return;
    }

    let removable = data.folder.is_none();
    let action_to_take = match view {
        crate::chrome_ui::HomeRecentView::Calendar => crate::home_recent_calendar::show_calendar(app, ui, content_width, data),
        crate::chrome_ui::HomeRecentView::List => {
            let mut action_to_take = None;
            for path in &data.paths {
                let name = crate::file_open::display_name(path);
                let folder = Path::new(path).parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
                let thumb = get_or_load_thumbnail(app, ui.ctx(), path);

                let (resp, action) = render_list_row(ui, path, &name, &folder, thumb.as_ref(), content_width, removable);
                if let Some(act) = action {
                    action_to_take = Some(act);
                }

                if removable {
                    let path_clone = path.clone();
                    resp.context_menu(|ui| {
                        if ui.button(tl!("Remove from Recent")).clicked() {
                            action_to_take = Some(RecentAction::Remove(path_clone));
                            ui.close();
                        }
                        if ui.button(tl!("Clear Recent Files")).clicked() {
                            action_to_take = Some(RecentAction::Clear);
                            ui.close();
                        }
                    });
                }
            }
            action_to_take
        }
    };

    if let Some(action) = action_to_take {
        apply_recent_action(app, action);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;
    #[cfg(not(target_arch = "wasm32"))]
    use std::time::SystemTime;

    #[test]
    fn list_thumbnail_fit_preserves_aspect_ratio() {
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(24.0, 24.0));
        let fitted = fit_image_rect(vec2(256.0, 144.0), bounds);
        assert_eq!(fitted.size(), vec2(24.0, 13.5));
        assert_eq!(fitted.center(), bounds.center());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn panicking_thumbnail_load_returns_no_preview() {
        let loaded = load_thumbnail_catching_panic(|| panic!("simulated decoder panic"));
        assert!(loaded.is_none());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn tiff_wider_than_generic_limit_gets_a_thumbnail() {
        let path = std::env::temp_dir().join(format!("photocraft-tiff-thumb-{}.tif", std::process::id()));
        let mut img = photocraft_codecs::Image::new(5000, 300, photocraft_codecs::ChannelLayout::Rgb, photocraft_codecs::SampleType::U8).unwrap();
        for (i, px) in img.data_mut().chunks_exact_mut(3).enumerate() {
            px.copy_from_slice(&[(i % 251) as u8, (i % 199) as u8, (i % 157) as u8]);
        }
        let bytes = photocraft_codecs::encode(&img, photocraft_codecs::Format::Tiff, &photocraft_codecs::EncodeOptions::default()).unwrap();
        std::fs::write(&path, &bytes).unwrap();

        let thumb = load_thumbnail_image_bounded(path.to_str().unwrap(), bytes.len() as u64);
        let _ = std::fs::remove_file(&path);
        let thumb = thumb.expect("a 5000 px wide TIFF should still get a thumbnail");
        assert_eq!(thumb.size, [256, 15]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn tiff_over_the_old_256_mb_cap_gets_a_thumbnail() {
        let path = std::env::temp_dir().join(format!("photocraft-tiff-700mb-{}.tif", std::process::id()));
        let mut img = photocraft_codecs::Image::new(64, 64, photocraft_codecs::ChannelLayout::Rgb, photocraft_codecs::SampleType::U8).unwrap();
        for (i, px) in img.data_mut().chunks_exact_mut(3).enumerate() {
            px.copy_from_slice(&[(i % 251) as u8, (i % 199) as u8, (i % 157) as u8]);
        }
        let bytes = photocraft_codecs::encode(&img, photocraft_codecs::Format::Tiff, &photocraft_codecs::EncodeOptions::default()).unwrap();
        std::fs::write(&path, &bytes).unwrap();

        // The caller's stat says 700 MB: layered TIFFs run past the old 256 MB file cap, and the
        // badge stayed a generic icon because of it. The real file here is small, so a pass
        // proves the cap no longer rejects the size the caller reports.
        let thumb = load_thumbnail_image_bounded(path.to_str().unwrap(), 700 * 1024 * 1024);
        let _ = std::fs::remove_file(&path);
        let thumb = thumb.expect("a 700 MB TIFF should still get a thumbnail");
        assert_eq!(thumb.size, [64, 64]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn tiff_pyramid_reads_a_reduced_page() {
        let path = std::env::temp_dir().join(format!("photocraft-tiff-pyramid-{}.tif", std::process::id()));
        let mut img = photocraft_codecs::Image::new(5000, 300, photocraft_codecs::ChannelLayout::Rgb, photocraft_codecs::SampleType::U8).unwrap();
        for (i, px) in img.data_mut().chunks_exact_mut(3).enumerate() {
            px.copy_from_slice(&[(i % 251) as u8, (i % 199) as u8, (i % 157) as u8]);
        }
        let opts = photocraft_codecs::EncodeOptions { tiff_pyramid: true, ..Default::default() };
        let bytes = photocraft_codecs::encode(&img, photocraft_codecs::Format::Tiff, &opts).unwrap();
        std::fs::write(&path, &bytes).unwrap();

        let thumb = load_thumbnail_image_bounded(path.to_str().unwrap(), bytes.len() as u64);
        let _ = std::fs::remove_file(&path);
        let thumb = thumb.expect("a pyramid TIFF should get a thumbnail from its reduced page");
        assert_eq!(thumb.size[0], 256);
        assert!((15..=16).contains(&thumb.size[1]), "unexpected height {:?}", thumb.size);
    }

    #[test]
    fn home_calendar_is_the_default_view_without_a_toggle() {
        use crate::chrome_ui::HomeRecentView;

        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.push_recent("/tmp/photocraft-recent-grid/a.png");
        app.push_recent("/tmp/photocraft-recent-grid/b.psd");

        let mut h = egui_kittest::Harness::builder().with_size(vec2(900.0, 760.0)).build_ui_state(
            |ui, (app, ready): &mut (PhotocraftApp, bool)| {
                if *ready {
                    let recent: Vec<String> = app.ui.recent_files.clone();
                    let data = crate::home_recent_calendar::refresh(app);
                    show_home_recent(app, ui, &recent, 600.0, data.as_ref());
                }
            },
            (app, false),
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
        h.state_mut().1 = true;
        h.run_steps(2);

        assert_eq!(h.state().0.ui.chrome.home_recent_view, HomeRecentView::Calendar);
        assert!(h.query_by_label("b.psd").is_some());
        assert!(h.query_by_label("a.png").is_some());
        assert!(h.query_by_label("Calendar view").is_none(), "the grid/list toggle is gone");
        assert!(h.query_by_label("List view").is_none(), "the grid/list toggle is gone");
    }

    #[test]
    fn home_calendar_shows_recent_file_name() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.push_recent("/tmp/photocraft-work/document.psd");

        let mut h = egui_kittest::Harness::builder().with_size(vec2(900.0, 760.0)).build_ui_state(
            |ui, (app, ready): &mut (PhotocraftApp, bool)| {
                if *ready {
                    let recent: Vec<String> = app.ui.recent_files.clone();
                    let data = crate::home_recent_calendar::refresh(app);
                    show_home_recent(app, ui, &recent, 600.0, data.as_ref());
                }
            },
            (app, false),
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
        h.state_mut().1 = true;
        h.run_steps(2);

        assert!(h.query_by_label("document.psd").is_some());
    }

    #[test]
    fn search_filter_covers_title_date_and_format() {
        use chrono::NaiveDate;

        let date = NaiveDate::from_ymd_opt(2026, 5, 12).unwrap();
        let path = "/tmp/PhotoCraft/晨雾中的山脊.tif";

        assert!(search_matches(path, date, "山脊", None), "title match");
        assert!(search_matches(path, date, "2026-05-12", None), "full date match");
        assert!(search_matches(path, date, "5月12日", None), "localized date match");
        assert!(search_matches(path, date, "tif", None), "extension match");
        assert!(search_matches(path, date, "tiff", None), "format-name match");
        assert!(!search_matches(path, date, "psd", None), "unrelated format");
        assert!(search_matches(path, date, "tif", Some("TIFF")), "format filter hit");
        assert!(!search_matches(path, date, "tif", Some("PNG")), "format filter miss");
    }

    #[test]
    fn supported_formats_include_every_readable_codec() {
        let formats = supported_formats();
        for name in ["PNG", "JPEG", "TIFF", "PSD", "RAW", "PCRAFT", "ORA", "SSSP"] {
            assert!(formats.iter().any(|(label, _)| *label == name), "{name} must be searchable");
        }
    }

    #[test]
    fn search_query_switches_home_to_result_rows() {
        use egui_kittest::kittest::Queryable;

        let dir = std::env::temp_dir().join(format!("photocraft-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mist.png");
        std::fs::write(&path, b"").unwrap();

        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.push_recent(&path.to_string_lossy());
        app.home_calendar.query = "mist".to_owned();

        let mut h = egui_kittest::Harness::builder().with_size(vec2(900.0, 760.0)).build_ui_state(
            |ui, (app, ready): &mut (PhotocraftApp, bool)| {
                if *ready {
                    let recent: Vec<String> = app.ui.recent_files.clone();
                    let data = crate::home_recent_calendar::refresh(app);
                    show_home_recent(app, ui, &recent, 600.0, data.as_ref());
                }
            },
            (app, false),
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
        h.state_mut().1 = true;
        h.run_steps(2);

        assert!(h.query_by_label("1 Results").is_some(), "the toolbar query must switch to the result list");
        assert!(h.query_by_label("mist.png").is_some(), "the matching file is listed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_thumbnail_cleared_on_remove_and_clear_recent() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let path1 = "/tmp/photocraft-test/thumb1.psd";
        let path2 = "/tmp/photocraft-test/thumb2.psd";

        app.push_recent(path1);
        app.push_recent(path2);

        // Pre-populate dummy entries in thumbnail_cache
        {
            let mut cache = app.thumbnail_cache.lock().unwrap();
            cache.entries.insert(
                path1.to_string(),
                ThumbnailEntry {
                    key: CacheKey::DiskFile { modified: None, len: 100 },
                    texture: None,
                    #[cfg(not(target_arch = "wasm32"))]
                    last_checked: std::time::Instant::now(),
                },
            );
            cache.entries.insert(
                path2.to_string(),
                ThumbnailEntry {
                    key: CacheKey::DiskFile { modified: None, len: 200 },
                    texture: None,
                    #[cfg(not(target_arch = "wasm32"))]
                    last_checked: std::time::Instant::now(),
                },
            );
        }

        // Verify entries exist
        assert!(app.thumbnail_cache.lock().unwrap().entries.contains_key(path1));
        assert!(app.thumbnail_cache.lock().unwrap().entries.contains_key(path2));

        // remove_recent removes from thumbnail_cache
        app.remove_recent(path1);
        assert!(!app.thumbnail_cache.lock().unwrap().entries.contains_key(path1));
        assert!(app.thumbnail_cache.lock().unwrap().entries.contains_key(path2));

        // clear_recent clears all entries from thumbnail_cache
        app.clear_recent();
        assert!(app.thumbnail_cache.lock().unwrap().entries.is_empty());
    }

    #[test]
    fn recent_thumbnail_updates_when_open_document_revision_changes() {
        use photocraft_doc::{ColorMode, Document, SampleType, Size};

        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let path = "/tmp/photocraft-test/open_doc.psd";
        app.push_recent(path);

        let doc = Document::new("open_doc.psd", Size::new(64, 64), ColorMode::Rgb, SampleType::U8);
        app.session.open_document(doc, Some(path.to_string()));
        if let Some(st) = app.session.active_mut() {
            st.path = Some(path.to_string());
            st.revision = 0;
        }

        let ctx = egui::Context::default();
        let tex1 = get_or_load_thumbnail(&app, &ctx, path);
        assert!(tex1.is_some());

        // Verify cache key matches revision 0
        {
            let cache = app.thumbnail_cache.lock().unwrap();
            let entry = cache.entries.get(path).unwrap();
            assert_eq!(entry.key, CacheKey::OpenDoc { revision: 0 });
        }

        // Increment revision (simulate an edit to the open document)
        if let Some(st) = app.session.active_mut() {
            st.revision = 1;
        }

        #[cfg(not(target_arch = "wasm32"))]
        std::thread::sleep(OPEN_DOC_REGEN_INTERVAL + std::time::Duration::from_millis(20));
        let tex2 = get_or_load_thumbnail(&app, &ctx, path);
        assert!(tex2.is_some());

        // Verify cache key updated to revision 1
        {
            let cache = app.thumbnail_cache.lock().unwrap();
            let entry = cache.entries.get(path).unwrap();
            assert_eq!(entry.key, CacheKey::OpenDoc { revision: 1 });
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn open_document_thumbnail_regeneration_is_rate_limited() {
        use photocraft_doc::{ColorMode, Document, SampleType, Size};

        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let path = "/tmp/photocraft-test/open_doc_throttle.psd";
        app.push_recent(path);
        let doc = Document::new("open_doc_throttle.psd", Size::new(64, 64), ColorMode::Rgb, SampleType::U8);
        app.session.open_document(doc, Some(path.to_string()));
        if let Some(st) = app.session.active_mut() {
            st.path = Some(path.to_string());
            st.revision = 0;
        }
        let ctx = egui::Context::default();
        assert!(get_or_load_thumbnail(&app, &ctx, path).is_some());

        // Rapid edits: the previous preview is served instead of recomposing every frame.
        for rev in 1..=5 {
            if let Some(st) = app.session.active_mut() {
                st.revision = rev;
            }
            assert!(get_or_load_thumbnail(&app, &ctx, path).is_some());
            let cache = app.thumbnail_cache.lock().unwrap();
            assert_eq!(cache.entries.get(path).unwrap().key, CacheKey::OpenDoc { revision: 0 });
        }

        // Once the interval has passed the latest revision is composed.
        std::thread::sleep(OPEN_DOC_REGEN_INTERVAL + std::time::Duration::from_millis(20));
        assert!(get_or_load_thumbnail(&app, &ctx, path).is_some());
        let cache = app.thumbnail_cache.lock().unwrap();
        assert_eq!(cache.entries.get(path).unwrap().key, CacheKey::OpenDoc { revision: 5 });
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn persistent_thumbnail_survives_without_the_source_file_and_checks_its_stamp() {
        let dir = std::env::temp_dir().join(format!("photocraft_thumb_cache_test_{}", std::process::id()));
        let cache_dir = dir.join("thumbnails");
        let _ = std::fs::remove_dir_all(&dir);
        let source = dir.join("not-on-disk.png");
        let source_str = source.to_string_lossy().into_owned();
        let key = CacheKey::DiskFile { modified: Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)), len: 1234 };
        let image = ColorImage::from_rgba_unmultiplied([4, 4], &[255u8, 0, 0, 255].repeat(16));

        write_persistent_thumbnail(Some(&cache_dir), &source_str, key, &image);
        assert!(std::fs::read_dir(&cache_dir).unwrap().next().is_some());

        // Reading the cache never stats or decodes the source: the file above does not exist.
        let cached = read_persistent_thumbnail(Some(&cache_dir), &source_str, key).expect("cache should hit");
        assert_eq!(cached.size, [4, 4]);

        // A changed size or modification time invalidates the cached pixels.
        assert!(read_persistent_thumbnail(Some(&cache_dir), &source_str, CacheKey::DiskFile { modified: Some(SystemTime::UNIX_EPOCH), len: 1234 }).is_none());
        assert!(read_persistent_thumbnail(Some(&cache_dir), &source_str, CacheKey::DiskFile { modified: Some(key_disk_time()), len: 4321 }).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn key_disk_time() -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn load_or_cache_thumbnail_uses_the_persisted_copy_after_the_source_disappears() {
        let dir = std::env::temp_dir().join(format!("photocraft_thumb_cache_e2e_{}", std::process::id()));
        let cache_dir = dir.join("thumbnails");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.png");
        let png = {
            let img = photocraft_codecs::Image::from_u8(2, 2, photocraft_codecs::ChannelLayout::Rgba, vec![0, 128, 255, 255].repeat(4)).unwrap();
            photocraft_codecs::encode(&img, photocraft_codecs::Format::Png, &Default::default()).unwrap()
        };
        std::fs::write(&source, &png).unwrap();
        let meta = std::fs::metadata(&source).unwrap();
        let key = CacheKey::DiskFile { modified: meta.modified().ok(), len: meta.len() };
        let source_str = source.to_string_lossy().into_owned();

        let first = load_or_cache_thumbnail(&source_str, meta.len(), key, Some(cache_dir.clone())).expect("first load decodes the source");
        assert_eq!(first.size, [2, 2]);
        std::fs::remove_file(&source).unwrap();

        // A restart sees no source, but the persisted thumbnail is still a hit and never asks the decoder.
        let second = load_or_cache_thumbnail(&source_str, meta.len(), key, Some(cache_dir)).expect("persisted cache should hit");
        assert_eq!(second.size, [2, 2]);
        assert_eq!(second.pixels, first.pixels);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_thumbnail_regenerates_when_disk_file_changes() {
        let temp_dir = std::env::temp_dir().join(format!("photocraft_thumb_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let file_path = temp_dir.join("test_file.png");
        let path_str = file_path.to_string_lossy().into_owned();

        // Write an initial 4x4 red PNG
        let red_png = {
            let img = photocraft_codecs::Image::from_raw(
                4,
                4,
                photocraft_codecs::ChannelLayout::Rgba,
                photocraft_codecs::SampleType::U8,
                [255, 0, 0, 255].repeat(16),
            )
            .unwrap();
            photocraft_codecs::encode(&img, photocraft_codecs::Format::Png, &photocraft_codecs::EncodeOptions::default()).unwrap()
        };
        std::fs::write(&file_path, &red_png).unwrap();

        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.push_recent(&path_str);

        let ctx = egui::Context::default();
        let tex1 = get_or_load_thumbnail(&app, &ctx, &path_str);
        assert!(tex1.is_some());

        let initial_len = {
            let cache = app.thumbnail_cache.lock().unwrap();
            let entry = cache.entries.get(&path_str).unwrap();
            match entry.key {
                CacheKey::DiskFile { len, .. } => len,
                _ => panic!("expected DiskFile cache key"),
            }
        };

        // Write a larger 32x32 multi-color PNG to change file size and content
        let blue_png = {
            let mut px = Vec::with_capacity(32 * 32 * 4);
            for i in 0..(32 * 32) {
                px.extend_from_slice(&[(i % 256) as u8, ((i * 7) % 256) as u8, ((i * 13) % 256) as u8, 255]);
            }
            let img = photocraft_codecs::Image::from_raw(32, 32, photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8, px).unwrap();
            photocraft_codecs::encode(&img, photocraft_codecs::Format::Png, &photocraft_codecs::EncodeOptions::default()).unwrap()
        };
        std::fs::write(&file_path, &blue_png).unwrap();

        // Let the recheck interval elapse (10ms in tests)
        std::thread::sleep(std::time::Duration::from_millis(20));

        // get_or_load_thumbnail detects the disk metadata change and regenerates
        let tex2 = get_or_load_thumbnail(&app, &ctx, &path_str);
        assert!(tex2.is_some());

        let new_len = {
            let cache = app.thumbnail_cache.lock().unwrap();
            let entry = cache.entries.get(&path_str).unwrap();
            match entry.key {
                CacheKey::DiskFile { len, .. } => len,
                _ => panic!("expected DiskFile cache key"),
            }
        };

        assert_ne!(initial_len, new_len, "thumbnail cache must reflect the updated file size on disk");
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_thumbnail_recheck_interval_avoids_per_frame_disk_io() {
        let temp_dir = std::env::temp_dir().join(format!("photocraft_fast_thumb_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let file_path = temp_dir.join("test_file.png");
        let path_str = file_path.to_string_lossy().into_owned();

        let img =
            photocraft_codecs::Image::from_raw(4, 4, photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8, [0, 255, 0, 255].repeat(16))
                .unwrap();
        let png = photocraft_codecs::encode(&img, photocraft_codecs::Format::Png, &photocraft_codecs::EncodeOptions::default()).unwrap();
        std::fs::write(&file_path, &png).unwrap();

        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.push_recent(&path_str);

        let ctx = egui::Context::default();
        let tex1 = get_or_load_thumbnail(&app, &ctx, &path_str);
        assert!(tex1.is_some());

        // Immediately remove the file from disk
        std::fs::remove_file(&file_path).unwrap();

        // Calling get_or_load_thumbnail immediately within the recheck window serves from
        // memory without touching disk or erroring out
        let tex2 = get_or_load_thumbnail(&app, &ctx, &path_str);
        assert!(tex2.is_some(), "subsequent frame within recheck interval must serve from cache");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_thumbnail_skips_composite_for_oversized_psd_without_preview() {
        let temp_dir = std::env::temp_dir().join(format!("photocraft_psd_bound_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let file_path = temp_dir.join("oversized.psd");
        let path_str = file_path.to_string_lossy().into_owned();

        // Create an oversized PSD (3000 x 3000) with no thumbnail resource
        let header = photocraft_psd::Header::new(photocraft_psd::Version::Psd, 3000, 3000, 3, 8, photocraft_psd::ColorMode::Rgb);
        let file = photocraft_psd::PsdFile {
            header,
            color_mode_data: Vec::new(),
            resources: Vec::new(),
            layer_info: None,
            layer_info_placement: photocraft_psd::LayerInfoPlacement::Section,
            global_layer_mask: None,
            global_blocks: Vec::new(),
            layer_mask_trailing: Vec::new(),
            image_data: photocraft_psd::ImageData { compression: photocraft_psd::Compression::Raw, data: Vec::new(), stored: None },
            write_as_psb: false,
        };
        let mut bytes = file.to_bytes().unwrap();
        // Append a 2 MB dummy/corrupt image payload to simulate a real multi-megabyte payload
        bytes.extend_from_slice(&vec![0xAA; 2 * 1024 * 1024]);
        std::fs::write(&file_path, &bytes).unwrap();

        // load_thumbnail_image_bounded should return None due to <= 2048 bound checked from 26-byte header,
        // without attempting to read or parse the 2 MB payload.
        let thumb = load_thumbnail_image_bounded(&path_str, bytes.len() as u64);
        assert!(thumb.is_none(), "oversized PSD with payload must skip composite fallback");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_thumbnail_skips_composite_for_high_channel_psd_without_preview() {
        let temp_dir = std::env::temp_dir().join(format!("photocraft_psd_channels_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let file_path = temp_dir.join("high_channels.psd");
        let path_str = file_path.to_string_lossy().into_owned();

        // 2000 x 2000 with 56 channels: decoded uncompressed size = 2000 * 2000 * 56 = 224 MB (> 64 MB cap)
        let header = photocraft_psd::Header::new(photocraft_psd::Version::Psd, 2000, 2000, 56, 8, photocraft_psd::ColorMode::Rgb);
        let file = photocraft_psd::PsdFile {
            header,
            color_mode_data: Vec::new(),
            resources: Vec::new(),
            layer_info: None,
            layer_info_placement: photocraft_psd::LayerInfoPlacement::Section,
            global_layer_mask: None,
            global_blocks: Vec::new(),
            layer_mask_trailing: Vec::new(),
            image_data: photocraft_psd::ImageData { compression: photocraft_psd::Compression::Raw, data: Vec::new(), stored: None },
            write_as_psb: false,
        };
        let bytes = file.to_bytes().unwrap();
        std::fs::write(&file_path, &bytes).unwrap();

        let thumb = load_thumbnail_image_bounded(&path_str, bytes.len() as u64);
        assert!(thumb.is_none(), "high-channel PSD exceeding decoded memory budget must skip composite fallback");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_thumbnail_extracts_embedded_preview_from_large_psd_without_reading_payload() {
        let temp_dir = std::env::temp_dir().join(format!("photocraft_psd_large_preview_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let file_path = temp_dir.join("large_payload.psd");
        let path_str = file_path.to_string_lossy().into_owned();

        let img = photocraft_codecs::Image::from_raw(
            512,
            512,
            photocraft_codecs::ChannelLayout::Rgb,
            photocraft_codecs::SampleType::U8,
            [255, 0, 0].repeat(512 * 512),
        )
        .unwrap();
        let jfif = photocraft_codecs::encode(&img, photocraft_codecs::Format::Jpeg, &photocraft_codecs::EncodeOptions::default()).unwrap();
        let mut res_data = vec![0u8; 28];
        res_data[0..4].copy_from_slice(&1u32.to_be_bytes()); // format: 1 (kJpegRGB)
        res_data[4..8].copy_from_slice(&512u32.to_be_bytes()); // width: 512
        res_data[8..12].copy_from_slice(&512u32.to_be_bytes()); // height: 512
        res_data.extend_from_slice(&jfif);
        let resource = photocraft_psd::resources::ImageResource::new(photocraft_psd::resources::ids::THUMBNAIL, res_data);

        let header = photocraft_psd::Header::new(photocraft_psd::Version::Psd, 400, 400, 3, 8, photocraft_psd::ColorMode::Rgb);
        let file = photocraft_psd::PsdFile {
            header,
            color_mode_data: Vec::new(),
            resources: vec![resource],
            layer_info: None,
            layer_info_placement: photocraft_psd::LayerInfoPlacement::Section,
            global_layer_mask: None,
            global_blocks: Vec::new(),
            layer_mask_trailing: Vec::new(),
            image_data: photocraft_psd::ImageData { compression: photocraft_psd::Compression::Raw, data: Vec::new(), stored: None },
            write_as_psb: false,
        };
        let mut bytes = file.to_bytes().unwrap();
        // Append 3 MB of corrupt payload bytes after the resources section
        bytes.extend_from_slice(&vec![0xEE; 3 * 1024 * 1024]);
        std::fs::write(&file_path, &bytes).unwrap();

        // The bounded streaming range reader must extract the embedded 1036 JFIF preview
        // from the initial resources section without erroring on or allocating the 3 MB trailing payload.
        let thumb = load_thumbnail_image_bounded(&path_str, bytes.len() as u64);
        assert!(thumb.is_some(), "must extract embedded JFIF preview despite trailing multi-megabyte payload");
        let thumb_img = thumb.unwrap();
        assert_eq!(thumb_img.size, [256, 256], "embedded previews must be downsampled before texture creation");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_thumbnail_loads_in_background_when_background_jobs_enabled() {
        let temp_dir = std::env::temp_dir().join(format!("photocraft_async_thumb_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let file_path = temp_dir.join("bg_test.png");
        let path_str = file_path.to_string_lossy().into_owned();

        let img =
            photocraft_codecs::Image::from_raw(8, 8, photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8, [0, 0, 255, 255].repeat(64))
                .unwrap();
        let png = photocraft_codecs::encode(&img, photocraft_codecs::Format::Png, &photocraft_codecs::EncodeOptions::default()).unwrap();
        std::fs::write(&file_path, &png).unwrap();

        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.background_jobs = true;

        let ctx = egui::Context::default();
        // First call on cache miss: should dispatch to background worker and return None immediately (no UI stall)
        let tex1 = get_or_load_thumbnail(&app, &ctx, &path_str);
        assert!(tex1.is_none(), "cache miss with background_jobs must not block the UI thread");

        // Wait for worker thread to complete
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(2) {
            let pending_done = {
                let cache = app.thumbnail_cache.lock().unwrap();
                !cache.pending.is_empty() || cache.entries.contains_key(&path_str)
            };
            if pending_done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // Second call: drains pending and returns the loaded texture
        let tex2 = get_or_load_thumbnail(&app, &ctx, &path_str);
        assert!(tex2.is_some(), "subsequent frame receives the loaded thumbnail from background worker");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_thumbnail_discards_background_result_if_invalidated_while_loading() {
        let temp_dir = std::env::temp_dir().join(format!("photocraft_inval_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let file_path = temp_dir.join("inval_test.png");
        let path_str = file_path.to_string_lossy().into_owned();

        let img =
            photocraft_codecs::Image::from_raw(8, 8, photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8, [255, 0, 0, 255].repeat(64))
                .unwrap();
        let png = photocraft_codecs::encode(&img, photocraft_codecs::Format::Png, &photocraft_codecs::EncodeOptions::default()).unwrap();
        std::fs::write(&file_path, &png).unwrap();

        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.background_jobs = true;

        let ctx = egui::Context::default();
        let tex1 = get_or_load_thumbnail(&app, &ctx, &path_str);
        assert!(tex1.is_none());

        // Immediately invalidate while thread is in flight
        app.thumbnail_cache.lock().unwrap().invalidate(&path_str);

        // Wait a short time for thread to complete
        std::thread::sleep(std::time::Duration::from_millis(50));

        // The background thread should have detected it was removed from in_flight and discarded its result
        let cache = app.thumbnail_cache.lock().unwrap();
        assert!(!cache.in_flight.contains_key(&path_str));
        assert!(cache.pending.iter().all(|(p, ..)| p != &path_str));
        assert!(!cache.entries.contains_key(&path_str));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_thumbnail_does_not_overwrite_active_document_in_drain() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let doc_path = "C:/fake/path/active_project.psd".to_string();

        let doc = photocraft_doc::Document::new(
            "active_project",
            photocraft_geom::Size::new(100, 100),
            photocraft_color::ColorMode::Rgb,
            photocraft_color::SampleType::U8,
        );
        let (doc_id, _) = app.session.open_document(doc, Some(doc_path.clone()));
        let st = app.session.active().unwrap();
        let revision = st.revision;

        let ctx = egui::Context::default();
        // Load initial thumbnail for open document
        let open_tex = get_or_load_thumbnail(&app, &ctx, &doc_path);
        assert!(open_tex.is_some());

        // Simulate an obsolete disk result queued in pending with active in_flight matching generation 1
        {
            let mut cache = app.thumbnail_cache.lock().unwrap();
            let disk_key = CacheKey::DiskFile { modified: None, len: 1000 };
            cache.in_flight.insert(doc_path.clone(), 1);
            cache.pending.push((doc_path.clone(), 1, disk_key, None));
        }

        // Drain pending thumbnails
        let opts = egui::TextureOptions::default();
        drain_pending_thumbnails(&app, &ctx, opts);

        // Verify the cache still holds the OpenDoc entry, NOT overwritten by disk entry
        let cache = app.thumbnail_cache.lock().unwrap();
        let entry = cache.entries.get(&doc_path).expect("entry must exist");
        assert_eq!(entry.key, CacheKey::OpenDoc { revision });

        let _ = app.session.close(0);
        let _ = doc_id;
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_thumbnail_superseded_generation_is_discarded() {
        let app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let test_path = "C:/fake/path/image.png".to_string();
        let ctx = egui::Context::default();
        let opts = egui::TextureOptions::default();

        // Simulate request generation 1 was superseded by generation 2
        {
            let mut cache = app.thumbnail_cache.lock().unwrap();
            cache.in_flight.insert(test_path.clone(), 2);
            // Stale worker 1 pushes with req_id 1
            let disk_key = CacheKey::DiskFile { modified: None, len: 500 };
            cache.pending.push((test_path.clone(), 1, disk_key, None));
        }

        // Drain pending: request 1 should be discarded because generation 2 is active
        drain_pending_thumbnails(&app, &ctx, opts);

        let cache = app.thumbnail_cache.lock().unwrap();
        // Generation 2 must remain in flight and not be removed or overwritten by generation 1
        assert_eq!(cache.in_flight.get(&test_path).copied(), Some(2));
        assert!(!cache.entries.contains_key(&test_path));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_thumbnail_skips_flat_image_larger_than_4k_dimensions() {
        let temp_dir = std::env::temp_dir().join(format!("photocraft_huge_img_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let file_path = temp_dir.join("huge_img.png");
        let path_str = file_path.to_string_lossy().into_owned();

        // Write a PNG with 4097x1 dimensions (exceeds 4096 cap on longest side)
        let img = photocraft_codecs::Image::from_raw(4097, 1, photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8, vec![0u8; 4097 * 4])
            .unwrap();
        let png = photocraft_codecs::encode(&img, photocraft_codecs::Format::Png, &photocraft_codecs::EncodeOptions::default()).unwrap();
        std::fs::write(&file_path, &png).unwrap();

        let thumb = load_thumbnail_image_bounded(&path_str, png.len() as u64);
        assert!(thumb.is_none(), "flat images exceeding 4096 on longest side must be skipped");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_thumbnail_skips_oversized_thumb_in_pcraft_dir() {
        let temp_dir = std::env::temp_dir().join(format!("photocraft_oversized_pcraft_test_{}.pcraft", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let thumb_path = temp_dir.join("thumb.png");
        let path_str = temp_dir.to_string_lossy().into_owned();

        // Create a 65 MiB thumb.png (exceeds 64 MiB input budget) using set_len (instant sparse file)
        let f = std::fs::File::create(&thumb_path).unwrap();
        f.set_len(65 * 1024 * 1024).unwrap();
        drop(f);

        // Directory metadata len is small (typically 0 or 4096), but the inner thumb.png exceeds budget
        let dir_len = std::fs::metadata(&temp_dir).map(|m| m.len()).unwrap_or(0);
        let thumb = load_thumbnail_image_bounded(&path_str, dir_len);
        assert!(thumb.is_none(), "oversized thumb.png in .pcraft directory must be rejected before reading");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    /// A saved `.sssp` carries the PNG page C3's picker draws, so the calendar must read that
    /// instead of trying the flat decoders (which never open a SQLite container). The canvas here
    /// is past the compose bound on purpose: only the embedded preview can answer it.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_thumbnail_reads_an_sssp_projects_embedded_preview() {
        let temp_dir = std::env::temp_dir().join(format!("photocraft_sssp_preview_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let _ = std::fs::create_dir_all(&temp_dir);
        let file_path = temp_dir.join("art.sssp");

        let mut doc = photocraft_doc::Document::new(
            "art",
            photocraft_geom::Size::new(700, 500),
            photocraft_color::ColorMode::Rgb,
            photocraft_color::SampleType::F32,
        );
        let mut surface = photocraft_raster::Surface::new(photocraft_color::PixelFormat::RGBA32F);
        let samples: Vec<f32> = (0..700 * 500).flat_map(|_| [0.2, 0.6, 0.3, 1.0]).collect();
        surface
            .try_write_region(photocraft_geom::Rect { x0: 0, y0: 0, x1: 700, y1: 500 }, &samples)
            .unwrap();
        doc.layers.push(photocraft_doc::Layer::new("paint", photocraft_doc::LayerContent::Raster(surface)));

        let exported = photocraft_io::sssp::export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        std::fs::write(&file_path, &exported.bytes).unwrap();

        let thumb = load_thumbnail_image_bounded(file_path.to_str().unwrap(), exported.bytes.len() as u64);
        let _ = std::fs::remove_dir_all(&temp_dir);
        let thumb = thumb.expect("an SSSP save must give the calendar a thumbnail");
        assert_eq!(thumb.size[0], 256);
        assert!((182..=183).contains(&thumb.size[1]), "unexpected height {:?}", thumb.size);
    }

    /// A project saved before previews were written still gets a thumbnail while its layers fit the
/// compose budget; past it the calendar keeps the generic icon instead of allocating gigabytes.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn recent_thumbnail_composes_a_small_sssp_and_skips_one_past_the_budget() {
        let temp_dir = std::env::temp_dir().join(format!("photocraft_sssp_no_preview_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let _ = std::fs::create_dir_all(&temp_dir);
        let small_path = temp_dir.join("legacy.sssp");
        let huge_path = temp_dir.join("huge.sssp");

        photocraft_sssp::write(&small_path, &photocraft_sssp::Project::new_document(64, 48, 256)).unwrap();
        let mut huge = photocraft_sssp::Project::new_document(8000, 5000, 256);
        huge.metadata["layers"] = serde_json::json!([
            { "id": "paint", "name": "paint", "type": "raster", "visible": true, "opacity": 1.0 }
        ]);
        photocraft_sssp::write(&huge_path, &huge).unwrap();

        let thumb = load_thumbnail_image_bounded(small_path.to_str().unwrap(), std::fs::metadata(&small_path).unwrap().len());
        let huge_thumb = load_thumbnail_image_bounded(huge_path.to_str().unwrap(), std::fs::metadata(&huge_path).unwrap().len());
        let _ = std::fs::remove_dir_all(&temp_dir);

        let thumb = thumb.expect("a small project without a preview is composed from its layers");
        assert_eq!(thumb.size, [64, 48]);
        assert!(huge_thumb.is_none(), "8000 × 5000 with a raster layer must stay inside the budget");
    }
}
