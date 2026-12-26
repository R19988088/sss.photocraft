//! User texture assets for the brush texture picker.
//!
//! The picker scans a dedicated folder (`Presets/textures/`, provided by the shell rather than
//! hard-coded here) for image files and Photoshop `.pat` files. Each file becomes a grayscale tile the brush texture can sample; refreshing in
//! the panel re-runs [`scan_dir`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use photocraft_paint::GrayTile;

/// Largest side kept for a texture tile: keeps memory and the `tools.setBrush` payload bounded.
pub const MAX_TEXTURE_SIDE: u32 = 1024;
/// Files larger than this are skipped rather than read into memory.
pub const MAX_FILE_BYTES: u64 = 64 << 20;
/// Side of the grid thumbnail cached per asset.
pub const THUMB_SIDE: u32 = 64;

/// One usable texture asset from the folder.
#[derive(Clone)]
pub struct TextureAsset {
    /// Display name (file stem, without extension).
    pub name: String,
    /// File on disk; clicking the asset reloads the full tile from here.
    pub path: PathBuf,
    /// Content key (`tip_hash` of the full tile), matching `Pattern::Tile` / `Pattern::Stored`.
    pub key: String,
    /// Small grayscale preview for the picker grid.
    pub thumb: Arc<GrayTile>,
}

/// Whether `path` has an extension the texture scanner understands.
pub fn is_supported(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else { return false };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "bmp" | "webp" | "tif" | "tiff" | "tga" | "pat"
    )
}

/// Scan `dir` (non-recursive) for supported texture assets, sorted by file name. Missing or
/// unreadable directories yield an empty list; individual broken files are skipped.
pub fn scan_dir(dir: &Path) -> Vec<TextureAsset> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_supported(path))
        .collect();
    files.sort_by_key(|path| path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default());
    let mut out = Vec::new();
    for path in files {
        let Ok(tile) = load_tile(&path) else { continue };
        let key = crate::preset_store::tip_hash(&tile);
        let thumb = Arc::new(tile.preview(THUMB_SIDE));
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Texture".into());
        out.push(TextureAsset { name, path, key, thumb });
    }
    out
}

/// Load one asset file into a grayscale tile (luminance × alpha, capped at [`MAX_TEXTURE_SIDE`]).
pub fn load_tile(path: &Path) -> Result<GrayTile, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{path:?}: {e}"))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!("{:?}: file is too large", path));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{path:?}: {e}"))?;
    let is_pat = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pat"));
    if is_pat {
        return load_pat_tile(&bytes);
    }
    let image = photocraft_codecs::decode(&bytes).map_err(|e| format!("{:?}: {e:?}", path))?;
    let (w, h) = (image.width(), image.height());
    if w == 0 || h == 0 {
        return Err(format!("{path:?}: empty image"));
    }
    let rgba = image.to_rgba8();
    if rgba.len() != w as usize * h as usize * 4 {
        return Err(format!("{path:?}: unexpected pixel layout"));
    }
    let scale = (MAX_TEXTURE_SIDE as f32 / w.max(h) as f32).min(1.0);
    let tw = ((w as f32 * scale).round() as u32).max(1);
    let th = ((h as f32 * scale).round() as u32).max(1);
    let mut data = Vec::with_capacity((tw * th) as usize);
    for y in 0..th {
        let sy = (y as u64 * h as u64 / th as u64) as u32;
        for x in 0..tw {
            let sx = (x as u64 * w as u64 / tw as u64) as u32;
            let i = ((sy * w + sx) * 4) as usize;
            let lum = (0.2126 * rgba[i] as f32 + 0.7152 * rgba[i + 1] as f32 + 0.0722 * rgba[i + 2] as f32) / 255.0;
            let a = rgba[i + 3] as f32 / 255.0;
            data.push(lum * a);
        }
    }
    Ok(GrayTile::from_f32(tw, th, &data))
}

fn load_pat_tile(bytes: &[u8]) -> Result<GrayTile, String> {
    let patterns = photocraft_io::pattern_map::read_pat(bytes).map_err(|e| e.to_string())?;
    let pat = patterns.first().ok_or_else(|| "empty .pat file".to_string())?;
    let (w, h) = (pat.width.max(1), pat.height.max(1));
    let scale = (MAX_TEXTURE_SIDE as f32 / w.max(h) as f32).min(1.0);
    let tw = ((w as f32 * scale).round() as u32).max(1);
    let th = ((h as f32 * scale).round() as u32).max(1);
    let fmt = pat.surface.format();
    let mut data = Vec::with_capacity((tw * th) as usize);
    for y in 0..th {
        let sy = (y as u64 * h as u64 / th as u64) as i32;
        for x in 0..tw {
            let sx = (x as u64 * w as u64 / tw as u64) as i32;
            let px = pat.surface.read_region(photocraft_geom::Rect::from_xywh(sx, sy, 1, 1));
            let rgba = photocraft_raster::to_rgba(&fmt, &px);
            let lum = (0.2126 * rgba[0] as f32 + 0.7152 * rgba[1] as f32 + 0.0722 * rgba[2] as f32) / 255.0;
            data.push(lum * rgba[3] as f32 / 255.0);
        }
    }
    Ok(GrayTile::from_f32(tw, th, &data))
}