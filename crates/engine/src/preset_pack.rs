//! Shared `.pcpresets` pack container.
//!
//! A pack is a ZIP archive:
//!
//! ```text
//! presets.json         the preset manifest (compact JSON, DEFLATE)
//! images/<hash>.png    every brush tip / texture tile as a grayscale PNG (STORE)
//! ```
//!
//! The manifest has the same fields as a legacy `.pcpresets` JSON file, except that each
//! bitmap tile is a reference `{"width": w, "height": h, "image": "images/<hash>.png"}`
//! instead of a base64 `data` string. PNG stores 8-bit levels compactly and exact 16-bit
//! samples otherwise, so the tiles round-trip unchanged; identical tiles share one entry.
//!
//! Legacy `.pcpresets` files (one JSON object with inline bitmaps) still decode through
//! [`decode_presets`], and a `presets.json` manifest is only accepted in a ZIP pack.

use std::collections::HashMap;
use std::sync::Arc;

use photocraft_paint::brush::{BrushSettings, Pattern, TipShape};
use photocraft_paint::tile::{GrayTile, StoredTile};
use serde_json::{Map, Value, json};

use crate::cmd::edit_menu_cmds::{PRESET_FORMAT, PresetFile};

/// Manifest entry name in the ZIP pack.
pub const MANIFEST_NAME: &str = "presets.json";
/// Prefix of the bitmap entries in the ZIP pack.
pub const IMAGES_PREFIX: &str = "images/";
/// Manifest `version` of the archive format.
pub const PACK_VERSION: u32 = 2;

/// Upper bound of the manifest JSON text read from a pack.
const MAX_MANIFEST_BYTES: usize = 512 << 20;
/// Upper bound of one PNG entry read from a pack.
const MAX_IMAGE_BYTES: usize = 512 << 20;

/// True when `bytes` is a ZIP `.pcpresets` pack (a ZIP holding a [`MANIFEST_NAME`] entry).
pub fn is_pack(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04")
        && photocraft_format::zip::ZipReader::new(bytes).ok().is_some_and(|zip| zip.find(MANIFEST_NAME).is_some())
}

/// Encodes `file` as a `.pcpresets` pack: `presets.json` plus `images/<hash>.png`.
///
/// Every brush bitmap (tip, dual-brush tip and full parameters, texture pattern, stored
/// tile previews) moves out of the JSON into an image entry. The caller's file is consumed.
pub fn encode_presets(mut file: PresetFile) -> Result<Vec<u8>, String> {
    file.version = PACK_VERSION;
    let mut images = TileImages::default();
    for preset in &mut file.brushes {
        stash_settings(&mut preset.brush, &mut images)?;
    }
    let mut doc = serde_json::to_value(&file).map_err(|e| format!("preset manifest: {e}"))?;
    images.replace_markers(&mut doc)?;
    let manifest = serde_json::to_vec(&doc).map_err(|e| format!("preset manifest: {e}"))?;
    let mut zip = photocraft_format::zip::ZipWriter::new();
    zip.add_deflated(MANIFEST_NAME, &manifest).map_err(|e| e.to_string())?;
    for (name, png) in &images.files {
        // PNG data is already compressed; storing it avoids a second pass over every pixel.
        zip.add(name, png).map_err(|e| e.to_string())?;
    }
    zip.finish().map_err(|e| e.to_string())
}

/// Decodes a `.pcpresets` file: a ZIP pack or a legacy JSON pack (inline base64 bitmaps).
pub fn decode_presets(bytes: &[u8]) -> Result<PresetFile, String> {
    if bytes.starts_with(b"PK\x03\x04") { decode_pack(bytes) } else { decode_legacy(bytes) }
}

fn decode_legacy(bytes: &[u8]) -> Result<PresetFile, String> {
    let file: PresetFile = serde_json::from_slice(bytes).map_err(|e| format!("not a preset file: {e}"))?;
    check_format(&file)?;
    Ok(file)
}

fn decode_pack(bytes: &[u8]) -> Result<PresetFile, String> {
    let zip = photocraft_format::zip::ZipReader::new(bytes).map_err(|e| format!("not a preset pack: {e}"))?;
    let manifest = zip.read_by_name(MANIFEST_NAME, MAX_MANIFEST_BYTES).map_err(|e| format!("preset pack: {e}"))?;
    let mut doc: Value = serde_json::from_slice(&manifest).map_err(|e| format!("not a preset file: {e}"))?;
    let mut tiles = HashMap::new();
    resolve_images(&mut doc, &zip, &mut tiles)?;
    let file: PresetFile = serde_json::from_value(doc).map_err(|e| format!("not a preset file: {e}"))?;
    check_format(&file)?;
    Ok(file)
}

fn check_format(file: &PresetFile) -> Result<(), String> {
    if file.format != PRESET_FORMAT {
        return Err(format!("not a preset file (format `{}`)", file.format));
    }
    Ok(())
}

// ------------------------------------------------------------------ encoding

#[derive(Default)]
struct TileImages {
    /// Image entries written to the archive, in first-seen order.
    files: Vec<(String, Vec<u8>)>,
    /// Entry name -> already encoded.
    seen: std::collections::HashSet<String>,
    /// Real dimensions and entry name for each placeholder index.
    placed: Vec<(u32, u32, String)>,
}

impl TileImages {
    /// Swaps a valid bitmap for a marker tile and records its PNG entry.
    fn stash(&mut self, tile: &mut GrayTile) -> Result<(), String> {
        if !tile.is_valid() {
            // Malformed tiles stay inline exactly as before, so a broken preset does not
            // silently turn into a different error here.
            return Ok(());
        }
        let index = self.placed.len();
        let height = u32::try_from(index + 1).map_err(|_| "too many brush bitmaps in one preset pack".to_string())?;
        let marker = GrayTile { width: 0, height, data: Arc::from(Vec::<u16>::new()) };
        let real = std::mem::replace(tile, marker);
        let name = format!("{IMAGES_PREFIX}{}.png", crate::preset_store::tip_hash(&real));
        if self.seen.insert(name.clone()) {
            let png = encode_tile_png(&real)?;
            self.files.push((name.clone(), png));
        }
        self.placed.push((real.width, real.height, name));
        Ok(())
    }

    /// Rewrites every marker tile `{"width":0,"height":i,"data":""}` into its image reference.
    fn replace_markers(&self, doc: &mut Value) -> Result<(), String> {
        if self.placed.is_empty() {
            return Ok(());
        }
        let mut hit = vec![false; self.placed.len()];
        replace_markers_in(doc, &self.placed, &mut hit);
        if !hit.iter().all(|seen| *seen) {
            return Err("preset manifest lost a brush bitmap placeholder".into());
        }
        Ok(())
    }
}

fn replace_markers_in(v: &mut Value, placed: &[(u32, u32, String)], hit: &mut [bool]) {
    match v {
        Value::Object(map) => {
            if let Some(index) = marker_index(map, placed.len()) {
                let (width, height, name) = &placed[index];
                let mut tile = Map::new();
                tile.insert("width".into(), json!(*width));
                tile.insert("height".into(), json!(*height));
                tile.insert("image".into(), json!(name));
                *v = Value::Object(tile);
                hit[index] = true;
                return;
            }
            for child in map.values_mut() {
                replace_markers_in(child, placed, hit);
            }
        }
        Value::Array(items) => {
            for child in items {
                replace_markers_in(child, placed, hit);
            }
        }
        _ => {}
    }
}

fn marker_index(map: &Map<String, Value>, count: usize) -> Option<usize> {
    if map.len() != 3 || map.get("width").and_then(Value::as_u64) != Some(0) || map.get("data").and_then(Value::as_str) != Some("") {
        return None;
    }
    let height = usize::try_from(map.get("height").and_then(Value::as_u64)?).ok()?;
    (1..=count).contains(&height).then(|| height - 1)
}

/// A bitmap as an 8-bit PNG when every sample is an 8-bit level, else a 16-bit grayscale PNG.
fn encode_tile_png(tile: &GrayTile) -> Result<Vec<u8>, String> {
    use photocraft_codecs::{ChannelLayout, EncodeOptions, Format, Image};
    let eight = tile.data.iter().all(|v| v % 257 == 0);
    let image = if eight {
        let samples: Vec<u8> = tile.data.iter().map(|v| (v / 257) as u8).collect();
        Image::from_u8(tile.width, tile.height, ChannelLayout::Gray, samples).map_err(|e| format!("brush bitmap: {e}"))?
    } else {
        Image::from_u16(tile.width, tile.height, ChannelLayout::Gray, &tile.data).map_err(|e| format!("brush bitmap: {e}"))?
    };
    let opts = EncodeOptions { embed_icc: false, embed_metadata: false, ..EncodeOptions::default() };
    photocraft_codecs::encode(&image, Format::Png, &opts).map_err(|e| format!("brush bitmap PNG: {e}"))
}

fn stash_settings(settings: &mut BrushSettings, images: &mut TileImages) -> Result<(), String> {
    stash_tip(&mut settings.tip, images)?;
    if let Some(second) = settings.dual_brush.full_parameters.as_deref_mut() {
        stash_settings(second, images)?;
    }
    stash_tip(&mut settings.dual_brush.tip, images)?;
    match &mut settings.texture.pattern {
        Pattern::Tile(tile) => images.stash(tile)?,
        Pattern::Stored(stored) => stash_stored(stored, images)?,
        Pattern::Procedural { .. } => {}
    }
    Ok(())
}

fn stash_tip(tip: &mut TipShape, images: &mut TileImages) -> Result<(), String> {
    match tip {
        TipShape::Sampled(tile) => images.stash(tile)?,
        TipShape::Stored(stored) => stash_stored(stored, images)?,
        TipShape::Round => {}
    }
    Ok(())
}

fn stash_stored(stored: &mut StoredTile, images: &mut TileImages) -> Result<(), String> {
    // A loaded stored tile serialises as a plain sampled/tile bitmap; an unloaded one
    // serialises its preview. Externalise whichever bitmap that serialisation writes.
    if let Some(full) = stored.full.as_mut() {
        let mut tile = (**full).clone();
        images.stash(&mut tile)?;
        *full = Arc::new(tile);
    } else {
        let mut tile = (*stored.preview).clone();
        images.stash(&mut tile)?;
        stored.preview = Arc::new(tile);
    }
    Ok(())
}

// ------------------------------------------------------------------ decoding

fn resolve_images(doc: &mut Value, zip: &photocraft_format::zip::ZipReader<'_>, cache: &mut HashMap<String, String>) -> Result<(), String> {
    match doc {
        Value::Object(map) => {
            if let Some((name, width, height)) = tile_ref(map)? {
                let data = match cache.get(&name) {
                    Some(data) => data.clone(),
                    None => {
                        let png = zip.read_by_name(&name, MAX_IMAGE_BYTES).map_err(|e| format!("preset pack: {e}"))?;
                        let tile = decode_tile_png(&png, width, height)?;
                        let data = tile_data_b64(&tile);
                        cache.insert(name, data.clone());
                        data
                    }
                };
                let mut tile = Map::new();
                tile.insert("width".into(), json!(width));
                tile.insert("height".into(), json!(height));
                tile.insert("data".into(), Value::String(data));
                *doc = Value::Object(tile);
                return Ok(());
            }
            for child in map.values_mut() {
                resolve_images(child, zip, cache)?;
            }
        }
        Value::Array(items) => {
            for child in items {
                resolve_images(child, zip, cache)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// The image reference of a tile object (`width`, `height`, `image`), if `map` is one.
fn tile_ref(map: &Map<String, Value>) -> Result<Option<(String, u32, u32)>, String> {
    if map.len() != 3 || map.contains_key("data") || !map.contains_key("image") {
        return Ok(None);
    }
    let (Some(width), Some(height), Some(name)) = (map.get("width"), map.get("height"), map.get("image").and_then(Value::as_str)) else {
        return Ok(None);
    };
    let (Some(width), Some(height)) = (
        width.as_u64().and_then(|n| u32::try_from(n).ok()),
        height.as_u64().and_then(|n| u32::try_from(n).ok()),
    ) else {
        return Err("brush bitmap reference has bad dimensions".into());
    };
    if !name.starts_with(IMAGES_PREFIX) || name.split('/').any(|part| part.is_empty() || part == "." || part == "..") || name.contains('\\') {
        return Err(format!("brush bitmap reference has a bad path `{name}`"));
    }
    Ok(Some((name.to_string(), width, height)))
}

fn decode_tile_png(png: &[u8], width: u32, height: u32) -> Result<GrayTile, String> {
    use photocraft_codecs::{ChannelLayout, DecodeOptions, Format, SampleType};
    if width == 0
        || height == 0
        || width > crate::preset_store::MAX_TIP_SIDE
        || height > crate::preset_store::MAX_TIP_SIDE
        || u64::from(width) * u64::from(height) > crate::preset_store::MAX_TIP_SAMPLES
    {
        return Err(format!("bad brush bitmap size {width}×{height}"));
    }
    let mut opts = DecodeOptions::default();
    opts.limits.max_width = crate::preset_store::MAX_TIP_SIDE;
    opts.limits.max_height = crate::preset_store::MAX_TIP_SIDE;
    opts.limits.max_pixels = crate::preset_store::MAX_TIP_SAMPLES;
    let image = photocraft_codecs::decode_as_with(Format::Png, png, &opts).map_err(|e| format!("brush bitmap PNG: {e}"))?;
    if image.layout() != ChannelLayout::Gray {
        return Err("brush bitmap is not grayscale".into());
    }
    if (image.width(), image.height()) != (width, height) {
        return Err(format!("brush bitmap is {}×{}, expected {width}×{height}", image.width(), image.height()));
    }
    let data: Vec<u16> = match image.sample_type() {
        SampleType::U8 => image.as_u8().ok_or("brush bitmap samples are missing")?.iter().map(|&v| u16::from(v) * 257).collect(),
        SampleType::U16 => image.to_u16_samples().ok_or("brush bitmap samples are missing")?,
        other => return Err(format!("unsupported brush bitmap depth {other:?}")),
    };
    Ok(GrayTile { width, height, data: data.into() })
}

/// The little-endian sample base64 string `GrayTile` deserialises from.
fn tile_data_b64(tile: &GrayTile) -> String {
    let mut bytes = Vec::with_capacity(tile.data.len() * 2);
    for sample in tile.data.iter() {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    photocraft_paint::tile::b64_encode(&bytes)
}