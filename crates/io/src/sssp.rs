//! SSSP import: C3's own project format (see `docs/custom/SSSP.md`) into a document.
//!
//! C3 keeps a document either as a SQLite container (`crates/sssp` reads it) or — older builds,
//! and the JSON files shared between devices — as one JSON document (`formatName: "sssp"`,
//! `formatVersion: 1`) with each raster layer as a base64 PNG in `imageDataBase64`. Both turn
//! into a [`Document`]:
//!
//! * raster layers come back as `RGBA32F` surfaces assembled from their tiles, or decoded from
//!   the layer's PNG in a JSON project;
//! * the JSON project's `canvasTexture` block (C3's canvas material light effect) is ignored:
//!   nothing here paints it, and the artwork reads the same without it;
//! * an adjustment layer renders the kinds C3 has switched on (`enabledKinds`, in
//!   `processingOrder`): 网点 (`halftone`), 色相/饱和度, 渐变映射, CMYK 分色, 线条强化 and
//!   曲线 (`curves`) map onto the matching adjustment, and a layer whose effects are all off
//!   stays inert the way it is in C3;
//! * every other adjustment kind keeps its JSON in [`Adjustment::Unsupported`], so a round trip
//!   does not lose the stack C3 built (PSD cannot hold those kinds at all);
//! * groups are imported as a warning-free flat list for now (C3's group nesting is recorded
//!   separately in its metadata and is not needed to view the artwork).
//!
//! A save also embeds a 1024 px PNG preview — the page C3's picker and Home's calendar draw —
//! and [`preview_png`] reads that page back without decoding a single layer.

use std::path::Path;

use photocraft_codecs::{ChannelLayout, SampleType as CSample};
use photocraft_color::{BlendMode, ColorMode, PixelFormat, SampleType};
use photocraft_doc::{Adjustment, Document, Layer, LayerContent};
use photocraft_geom::{Rect, Size};
use photocraft_raster::Surface;
use serde_json::Value;

use crate::{ExportResult, ImportResult, IoError};

type Result<T> = std::result::Result<T, IoError>;

fn invalid(message: impl Into<String>) -> IoError {
    IoError::Sssp(message.into())
}

/// `""` / `"0"`-tolerant field readers for C3's JSON.
fn number(layer: &Value, key: &str) -> Option<f64> {
    layer.get(key).and_then(|v| match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    })
}

fn boolean(layer: &Value, key: &str, fallback: bool) -> bool {
    layer.get(key).and_then(Value::as_bool).unwrap_or(fallback)
}

fn text<'a>(layer: &'a Value, key: &str) -> Option<&'a str> {
    layer.get(key).and_then(Value::as_str)
}

/// C3 writes blend names as camelCase (`softLight`); our enum's labels are `Soft Light`.
fn blend_mode(name: Option<&str>) -> BlendMode {
    let Some(name) = name else { return BlendMode::Normal };
    let key: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect();
    match key.as_str() {
        "passthrough" => BlendMode::PassThrough,
        "normal" => BlendMode::Normal,
        "dissolve" => BlendMode::Dissolve,
        "darken" => BlendMode::Darken,
        "multiply" => BlendMode::Multiply,
        "colorburn" => BlendMode::ColorBurn,
        "watercolorburn" => BlendMode::WatercolorBurn,
        "linearburn" => BlendMode::LinearBurn,
        "darkercolor" => BlendMode::DarkerColor,
        "lighten" => BlendMode::Lighten,
        "screen" => BlendMode::Screen,
        "spectral" => BlendMode::Spectral,
        "colordodge" => BlendMode::ColorDodge,
        "lineardodge" | "add" => BlendMode::LinearDodge,
        "lightercolor" => BlendMode::LighterColor,
        "overlay" => BlendMode::Overlay,
        "softlight" => BlendMode::SoftLight,
        "hardlight" => BlendMode::HardLight,
        "vividlight" => BlendMode::VividLight,
        "linearlight" => BlendMode::LinearLight,
        "pinlight" => BlendMode::PinLight,
        "hardmix" => BlendMode::HardMix,
        "difference" => BlendMode::Difference,
        "exclusion" => BlendMode::Exclusion,
        "subtract" => BlendMode::Subtract,
        "divide" => BlendMode::Divide,
        "invert" | "invertcolor" => BlendMode::InvertColor,
        "hue" => BlendMode::Hue,
        "saturation" => BlendMode::Saturation,
        "color" => BlendMode::Color,
        "luminosity" => BlendMode::Luminosity,
        _ => BlendMode::Normal,
    }
}

/// C3 stores `imageDataBase64` and tiles; either can carry a raster layer's pixels.
fn raster_pixels(project: &photocraft_sssp::Project, layer: &Value) -> Result<Vec<u8>> {
    let id = text(layer, "id").ok_or_else(|| invalid("layer without id"))?;
    let tiles = project.tiles_of(id);
    if tiles.is_empty() {
        // An empty layer: C3 writes no tiles at all for a layer with nothing on it.
        return Ok(vec![0; project.canvas_width() as usize * project.canvas_height() as usize * 8]);
    }
    photocraft_sssp::assemble_layer(project.canvas_width(), project.canvas_height(), &tiles)
        .map_err(|e| invalid(format!("layer {id} tiles: {e}")))
}

/// RGBA half floats → the `f32` samples a surface holds.
fn to_f32_samples(raw: &[u8]) -> Vec<f32> {
    let mut out = Vec::with_capacity(raw.len() / 2);
    for pair in raw.chunks_exact(2) {
        let bits = u16::from_le_bytes([pair[0], pair[1]]);
        out.push(photocraft_codecs::f16::from_bits(bits).to_f32());
    }
    out
}

/// `kind: "psHueSaturation"` (C3's own import of the PSD block) → our own adjustment.
fn hue_saturation(adjustment: &Value) -> Option<Adjustment> {
    let payload = adjustment.get("payload")?.get("psHueSaturation")?;
    Some(Adjustment::HueSaturation {
        hue: number(payload, "hue").unwrap_or(0.0) as f32,
        saturation: number(payload, "saturation").unwrap_or(0.0) as f32,
        lightness: number(payload, "lightness").unwrap_or(0.0) as f32,
        colorize: boolean(payload, "colorize", false),
        ranges: photocraft_doc::adjust::HueRange::defaults(),
    })
}

fn hex_color(text: &str) -> Option<[f32; 3]> {
    let hex = text.trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let mut out = [0.0; 3];
    for (i, channel) in out.iter_mut().enumerate() {
        let byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
        *channel = byte as f32 / 255.0;
    }
    Some(out)
}

/// `kind: "gradientMap"` with C3's payload → our gradient map (stops and reverse; C3's
/// intensity / mix mode / tonal bias have no equivalent and stay in the recorded stack).
fn gradient_map(adjustment: &Value) -> Option<Adjustment> {
    let payload = adjustment.get("payload")?.get("gradientMap")?;
    let stops = payload.get("stops")?.as_array()?;
    let mut map: Vec<(f32, [f32; 3])> = stops
        .iter()
        .filter_map(|stop| {
            let at = number(stop, "position")? as f32;
            let color = hex_color(text(stop, "color")?)?;
            Some((at, color))
        })
        .collect();
    if map.len() < 2 {
        return None;
    }
    map.sort_by(|a, b| a.0.total_cmp(&b.0));
    Some(Adjustment::GradientMap {
        stops: map,
        reverse: boolean(payload, "reverse", false),
        dither: false,
    })
}

fn line_art_blend(name: Option<&str>) -> photocraft_doc::adjust::LineArtBlend {
    use photocraft_doc::adjust::LineArtBlend;
    match name {
        Some("multiply") => LineArtBlend::Multiply,
        Some("screen") => LineArtBlend::Screen,
        Some("overlay") => LineArtBlend::Overlay,
        _ => LineArtBlend::Normal,
    }
}

/// `kind: "cmykScreenPrint"` (C3's separate CMYK layer): its settings sit flat in the payload.
fn cmyk_screen_print(adjustment: &Value) -> Option<Adjustment> {
    let payload = adjustment.get("payload")?;
    Some(Adjustment::CmykScreenPrint {
        dot_size: number(payload, "cmykDotSize").unwrap_or(82.0) as f32,
        angle: number(payload, "cmykAngle").unwrap_or(15.0) as f32,
        cyan: number(payload, "cmykCyan").unwrap_or(0.0) as f32,
        magenta: number(payload, "cmykMagenta").unwrap_or(0.0) as f32,
        yellow: number(payload, "cmykYellow").unwrap_or(0.0) as f32,
        black: number(payload, "cmykBlack").unwrap_or(0.0) as f32,
    })
}

/// `kind: "lineArt"` (线条强化): C3 keeps its own object in the payload.
fn line_art(adjustment: &Value) -> Option<Adjustment> {
    let payload = adjustment.get("payload")?.get("lineArt")?;
    Some(Adjustment::LineArt {
        intensity: number(payload, "intensity").unwrap_or(100.0) as f32,
        sharpness: number(payload, "sharpness").unwrap_or(100.0) as f32,
        thickness: number(payload, "thickness").unwrap_or(13.0) as f32,
        shadows: number(payload, "shadowsOpacity").unwrap_or(24.0) as f32,
        midtones: number(payload, "midtonesOpacity").unwrap_or(32.0) as f32,
        highlights: number(payload, "highlightsOpacity").unwrap_or(90.0) as f32,
        color: text(payload, "color").and_then(hex_color).unwrap_or([0.0, 0.0, 0.0]),
        blend: line_art_blend(text(payload, "blendMode")),
    })
}

/// `kind: "halftone"` with C3's payload → our halftone adjustment.
///
/// C3 measures the screen in lines (`frequency`, 1..96) and renders cells of `180 / frequency`
/// pixels (its shader clamps at 2 px), angles in degrees, `density` / `contrast` / `brightness` /
/// `jitter` in percent, dots per channel only when `colorMode == "color"`. `levels`, `smooth`,
/// `toneUniformity`, `randomness` and the character shapes (`shape: "custom"`) have no field here
/// and stay in the layer's recorded stack.
fn halftone(adjustment: &Value) -> Option<Adjustment> {
    let payload = adjustment.get("payload")?.get("halftone")?;
    let frequency = number(payload, "frequency").unwrap_or(32.0) as f32;
    // C3's shader: `cellSize = max(2.0, 180.0 / frequency)`.
    let size = (180.0 / frequency.max(1.0)).max(2.0);
    let shape = match text(payload, "shape").unwrap_or("circle") {
        "square" => photocraft_doc::adjust::HalftoneShape::Square,
        "line" => photocraft_doc::adjust::HalftoneShape::Line,
        "ellipse" => photocraft_doc::adjust::HalftoneShape::Ellipse,
        _ => photocraft_doc::adjust::HalftoneShape::Round,
    };
    let color = match text(payload, "colorMode") {
        Some("color") => true,
        Some(_) => false,
        None => boolean(payload, "color", false),
    };
    Some(Adjustment::Halftone {
        size,
        angle: number(payload, "angle").unwrap_or(45.0) as f32,
        density: number(payload, "density").unwrap_or(50.0) as f32,
        contrast: number(payload, "contrast").unwrap_or(0.0) as f32,
        brightness: number(payload, "brightness").unwrap_or(0.0) as f32,
        jitter: number(payload, "jitter").unwrap_or(0.0) as f32,
        shape,
        color,
        preserve_white: boolean(payload, "preserveWhite", true),
        white: number(payload, "white").unwrap_or(0.0) as f32,
        black: number(payload, "black").unwrap_or(0.0) as f32,
    })
}

/// `kind: "curves"`: C3's tone curves, four control-point lists in 0..255 (`rgb` master plus
/// `r` / `g` / `b`), each point optionally carrying bezier handles.
///
/// Every point becomes a [`CurvePoint`] in 0..1 and the master goes on the composite curve, the
/// three channels on their own — the shape C3's `curveLUTs()` builds (`rgb` first, channel LUTs
/// indexed by the master's output). C3 draws a spline through the handles and this build a
/// natural spline through the points, so a hand-tuned handle pair lands a few levels off; the
/// handles themselves stay in the layer's recorded stack.
fn curves(adjustment: &Value) -> Option<Adjustment> {
    use photocraft_doc::adjust::{CurvePoint, ToneSpace};
    let payload = adjustment.get("payload")?.get("curves")?;
    let points = payload.get("controlPoints")?;
    let channel = |key: &str| -> Vec<CurvePoint> {
        let mut out: Vec<CurvePoint> = points
            .get(key)
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|point| {
                        let input = number(point, "x")? / 255.0;
                        let output = number(point, "y")? / 255.0;
                        Some(CurvePoint {
                            input: input.clamp(0.0, 1.0) as f32,
                            output: output.clamp(0.0, 1.0) as f32,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by(|a, b| a.input.total_cmp(&b.input));
        // A curve needs a strictly increasing input; C3 never writes a doubled point, but a
        // corrupt one must not panic the spline.
        out.dedup_by(|next, kept| (next.input - kept.input).abs() < 1e-6);
        if out.len() < 2 {
            return vec![
                CurvePoint { input: 0.0, output: 0.0 },
                CurvePoint { input: 1.0, output: 1.0 },
            ];
        }
        out
    };
    let master = channel("rgb");
    let per_channel = [channel("r"), channel("g"), channel("b")];
    if photocraft_doc::adjust::is_identity_curve(&master)
        && per_channel.iter().all(|c| photocraft_doc::adjust::is_identity_curve(c))
    {
        return None;
    }
    Some(Adjustment::Curves {
        master,
        per_channel,
        space: ToneSpace::Rgb,
        black: Vec::new(),
        pencil: false,
    })
}

/// `kind: "chromaticAberration"` (C3's 色散): one object under `payload.chromaticAberration`.
fn chromatic_aberration(adjustment: &Value) -> Option<Adjustment> {
    let payload = adjustment.get("payload")?.get("chromaticAberration")?;
    Some(Adjustment::ChromaticAberration {
        strength: number(payload, "strength").unwrap_or(35.0) as f32,
        edge_sharpen: number(payload, "edgeSharpen").unwrap_or(40.0) as f32,
        angle: number(payload, "angle").unwrap_or(0.0) as f32,
        corner_boost: number(payload, "cornerBoost").unwrap_or(0.0) as f32,
        dynamic_blur: number(payload, "dynamicBlur").unwrap_or(0.0) as f32,
    })
}

/// Namespace under which a layer keeps the whole C3 adjustment stack.
/// C3 merges every kind of an adjustment layer into **one** stack (`enabledKinds`,
/// `strengths`, `processingOrder`, one payload per kind); a document here keeps one adjustment
/// per layer and one panel per adjustment, so the stack has no place of its own. The original
/// stack is recorded on the layer as XMP (PSD keeps layer XMP too), so the order and the kinds
/// this build cannot evaluate survive a save — and C3 gets them back on export.
pub const SSPP_ADJUSTMENT_XMP: &str = "sssp.adjustment";

fn record_stack(layer: &mut Layer, layer_json: &Value) {
    let Some(adjustment) = layer_json.get("adjustment") else { return };
    let packet = serde_json::json!({ SSPP_ADJUSTMENT_XMP: adjustment });
    if let Ok(text) = serde_json::to_string(&packet) {
        layer.xmp = Some(std::sync::Arc::from(text.as_str()));
    }
}

/// The recorded C3 stack, when this layer came from an `.sssp` project.
fn recorded_stack(layer: &Layer) -> Option<Value> {
    let text = layer.xmp.as_deref()?;
    let packet: Value = serde_json::from_str(text).ok()?;
    packet.get(SSPP_ADJUSTMENT_XMP).cloned()
}

fn adjustment_layer(layer: &Value, warnings: &mut Vec<String>) -> LayerContent {
    let name = text(layer, "name").unwrap_or("Adjustment");
    let Some(adjustment) = layer.get("adjustment") else {
        warnings.push(format!("{name}: an adjustment layer carries no adjustment; kept as an empty group"));
        return LayerContent::Adjustment(Adjustment::Unsupported {
            psd_key: "adj?".into(),
            raw: std::sync::Arc::from(Vec::new()),
        });
    };
    let kind = text(adjustment, "kind").unwrap_or("");
    let enabled: Vec<&str> = adjustment
        .get("enabledKinds")
        .and_then(Value::as_array)
        .map(|kinds| kinds.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let order: Vec<&str> = adjustment
        .get("processingOrder")
        .and_then(Value::as_array)
        .map(|kinds| kinds.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    // C3 renders exactly `processingKinds`: the kinds in `enabledKinds`, in `processingOrder`.
    // The panel's own `kind` is only what the panel is titled — a merged panel reads "halftone"
    // while only `lineArt` is switched on — and a layer saved without `enabledKinds` predates
    // that key, where C3 falls back to `kind`. Everything else is off in C3 and must stay off.
    let mut candidates: Vec<&str> = Vec::new();
    if adjustment.get("enabledKinds").is_some() {
        candidates.extend(order.iter().copied().filter(|k| enabled.contains(k)));
        candidates.extend(enabled.iter().copied().filter(|k| !order.contains(k)));
    } else {
        candidates.push(kind);
        candidates.extend(order.iter().copied());
    }
    candidates.retain(|k| !k.is_empty());
    for candidate in candidates {
        let mapped = match candidate {
            "halftone" => halftone(adjustment),
            "psHueSaturation" => hue_saturation(adjustment),
            "gradientMap" => gradient_map(adjustment),
            "cmykScreenPrint" => cmyk_screen_print(adjustment),
            "lineArt" => line_art(adjustment),
            "chromaticAberration" => chromatic_aberration(adjustment),
            "curves" => curves(adjustment),
            _ => None,
        };
        if let Some(adjustment) = mapped {
            if enabled.len() > 1 && !enabled.iter().all(|k| *k == candidate) {
                warnings.push(format!(
                    "{name}: C3 merged {} effects into one panel; this build shows {candidate} and keeps the rest in the layer's SSSP record",
                    enabled.len()
                ));
            }
            return LayerContent::Adjustment(adjustment);
        }
    }
    let raw = serde_json::to_vec(adjustment).unwrap_or_default();
    // Every effect the panel holds is switched off: C3 renders nothing here, and so does this.
    if enabled.is_empty() && adjustment.get("enabledKinds").is_some() {
        warnings.push(format!("{name}: its effects are switched off in the project, so the layer stays as imported and shows nothing"));
        return LayerContent::Adjustment(Adjustment::Unsupported {
            psd_key: if kind.is_empty() { "adj?".to_string() } else { kind.to_string() },
            raw: std::sync::Arc::from(raw),
        });
    }
    warnings.push(format!("{name}: the {kind} adjustment has no equivalent here and is kept as imported"));
    LayerContent::Adjustment(Adjustment::Unsupported {
        psd_key: if kind.is_empty() { "adj?".to_string() } else { kind.to_string() },
        raw: std::sync::Arc::from(raw),
    })
}

/// The bytes after an optional UTF-8 BOM and leading whitespace, when the file is a JSON project
/// rather than a SQLite container.
fn json_body(bytes: &[u8]) -> Option<&[u8]> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let start = bytes.iter().position(|byte| !byte.is_ascii_whitespace())?;
    bytes[start..].starts_with(b"{").then_some(&bytes[start..])
}

fn file_is_json(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 64];
    match std::fs::File::open(path).and_then(|mut file| file.read(&mut head)) {
        Ok(read) => json_body(&head[..read]).is_some(),
        Err(_) => false,
    }
}

/// Import an `.sssp` project from its bytes: a SQLite container or the JSON flavour.
pub fn import(name: &str, bytes: &[u8]) -> Result<ImportResult> {
    if let Some(json) = json_body(bytes) {
        return import_json(name, json);
    }
    let project = photocraft_sssp::read_bytes(bytes).map_err(|e| invalid(format!("{e}")))?;
    import_project(name, project)
}

/// Import an `.sssp` project in place. Unlike [`import`] this never copies the file through the
/// temporary container `read_bytes` needs, which is what Home's thumbnail of a large save uses.
pub fn import_path(name: &str, path: &Path) -> Result<ImportResult> {
    if file_is_json(path) {
        let bytes = std::fs::read(path).map_err(|e| invalid(format!("{e}")))?;
        let json = json_body(&bytes).ok_or_else(|| invalid("not an SSSP project"))?;
        return import_json(name, json);
    }
    let project = photocraft_sssp::read(path).map_err(|e| invalid(format!("{e}")))?;
    import_project(name, project)
}

/// The properties every imported layer shares (visibility, blending, opacity, locks) and the C3
/// adjustment stack recorded on adjustment layers.
fn finish_layer(mut layer: Layer, layer_json: &Value) -> Layer {
    layer.visible = boolean(layer_json, "visible", true);
    layer.blend = blend_mode(text(layer_json, "blendMode"));
    layer.opacity = number(layer_json, "opacity").unwrap_or(1.0) as f32;
    if boolean(layer_json, "locked", false) {
        layer.locks = photocraft_doc::Locks { all: true, ..Default::default() };
    }
    if matches!(layer.content, LayerContent::Adjustment(_)) {
        record_stack(&mut layer, layer_json);
    }
    layer
}

/// Import the JSON flavour of an `.sssp` project (`formatName: "sssp"`, `formatVersion: 1`).
///
/// Raster layers carry a base64 PNG in `imageDataBase64`; adjustment layers carry the same
/// `adjustment` stack as the SQLite container. `canvasTexture` — C3's canvas material light
/// effect (preset, texture, light angle / distance, opacity, blend mode) — is ignored on
/// purpose: it has no equivalent here, and the project's artwork reads the same without it.
fn import_json(name: &str, bytes: &[u8]) -> Result<ImportResult> {
    let root: Value = serde_json::from_slice(bytes).map_err(|e| invalid(format!("project JSON: {e}")))?;
    if text(&root, "formatName") != Some("sssp") {
        return Err(invalid("not an SSSP container"));
    }
    let version = number(&root, "formatVersion").unwrap_or(0.0);
    if version != 1.0 {
        return Err(invalid(format!("unsupported SSSP project version {version}")));
    }
    let side = |key: &str| -> Result<u32> {
        let value = number(&root, key).ok_or_else(|| invalid(format!("{key} is missing")))?;
        if !(1.0..=1_000_000.0).contains(&value) || value.fract() != 0.0 {
            return Err(invalid(format!("{key} {value} must be a whole number of pixels")));
        }
        Ok(value as u32)
    };
    let width = side("canvasWidth")?;
    let height = side("canvasHeight")?;
    let mut warnings = Vec::new();
    let mut document = Document::new(name, Size::new(width, height), ColorMode::Rgb, SampleType::F32);
    document.resolution_dpi = number(&root, "canvasDPI").filter(|v| v.is_finite() && *v > 0.0).unwrap_or(72.0) as f32;
    let stored: Vec<&Value> = root.get("layers").and_then(Value::as_array).map(|layers| layers.iter().collect()).unwrap_or_default();
    // `layerOrder` names the layers top to bottom; any layer it does not name follows in its
    // stored order. A document stores layers bottom to top.
    let mut layers: Vec<&Value> = Vec::with_capacity(stored.len());
    if let Some(order) = root.get("layerOrder").and_then(Value::as_array) {
        for id in order.iter().filter_map(Value::as_str) {
            if let Some(layer) = stored.iter().copied().find(|layer| text(layer, "id") == Some(id) && !layers.iter().any(|kept| std::ptr::eq(*kept, *layer))) {
                layers.push(layer);
            }
        }
    }
    for layer in stored {
        if !layers.iter().any(|kept| std::ptr::eq(*kept, layer)) {
            layers.push(layer);
        }
    }
    for layer in layers.into_iter().rev() {
        let layer_name = text(layer, "name").unwrap_or("Layer").to_string();
        let content = match text(layer, "type").unwrap_or("raster") {
            "adjustment" => adjustment_layer(layer, &mut warnings),
            _ => LayerContent::Raster(json_raster_surface(layer, width, height)?),
        };
        document.layers.push(finish_layer(Layer::new(layer_name, content), layer));
    }
    Ok(ImportResult { document, warnings, source_read_only: true, preview_only: false })
}

/// A JSON raster layer's pixels as an `RGBA32F` surface at the canvas size.
///
/// `imageDataBase64` holds a PNG of the layer (8-bit RGBA). An empty or missing string is an
/// empty layer, as C3 draws it. A PNG smaller or larger than the canvas is placed at the origin
/// and clipped.
fn json_raster_surface(layer: &Value, width: u32, height: u32) -> Result<Surface> {
    let name = text(layer, "name").unwrap_or("Layer");
    let Some(encoded) = text(layer, "imageDataBase64").filter(|text| !text.trim().is_empty()) else {
        return Ok(Surface::new(PixelFormat::RGBA32F));
    };
    let cleaned: String = encoded.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let png = photocraft_sssp::base64_decode(&cleaned).map_err(|e| invalid(format!("{name}: imageDataBase64: {e}")))?;
    let image = photocraft_codecs::decode(&png).map_err(|e| invalid(format!("{name}: {e}")))?;
    let (image_width, image_height) = image.dimensions();
    if image_width == 0 || image_height == 0 {
        return Ok(Surface::new(PixelFormat::RGBA32F));
    }
    if image_width == width && image_height == height {
        return crate::flat::image_surface(&image, ChannelLayout::Rgba, CSample::F32);
    }
    let converted = image.convert(ChannelLayout::Rgba, CSample::F32);
    let data = converted.data();
    let stride = image_width as usize * 16;
    let mut surface = Surface::new(PixelFormat::RGBA32F);
    let columns = image_width.min(width);
    let rows = image_height.min(height);
    for y in 0..rows {
        let start = y as usize * stride;
        let row: Vec<f32> = data[start..start + columns as usize * 16]
            .chunks_exact(4)
            .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        surface
            .try_write_region(Rect { x0: 0, y0: y as i32, x1: columns as i32, y1: y as i32 + 1 }, &row)
            .map_err(|e| invalid(format!("{name}: {e}")))?;
    }
    Ok(surface)
}

fn import_project(name: &str, project: photocraft_sssp::Project) -> Result<ImportResult> {
    let width = project.canvas_width();
    let height = project.canvas_height();
    if width == 0 || height == 0 {
        return Err(invalid("the project has an empty canvas"));
    }
    let mut warnings = Vec::new();
    let mut document = Document::new(
        name,
        Size::new(width, height),
        ColorMode::Rgb,
        SampleType::F32,
    );
    let dpi = project
        .metadata
        .get("canvasDPI")
        .and_then(Value::as_f64)
        .unwrap_or(72.0) as f32;
    document.resolution_dpi = dpi;
    if project.metadata.get("groups").and_then(Value::as_array).is_some_and(|g| !g.is_empty()) {
        warnings.push("group nesting is not imported yet: the layers are placed flat".into());
    }

    // C3 lists layers top to bottom; a document stores them bottom to top.
    for layer in project.layers().iter().rev() {
        let name = text(layer, "name").unwrap_or("Layer").to_string();
        let kind = text(layer, "type").unwrap_or("raster");
        let content = match kind {
            "adjustment" => adjustment_layer(layer, &mut warnings),
            _ => {
                let pixels = raster_pixels(&project, layer)?;
                let samples = to_f32_samples(&pixels);
                let mut surface = Surface::new(PixelFormat::RGBA32F);
                surface
                    .try_write_region(
                        Rect { x0: 0, y0: 0, x1: width as i32, y1: height as i32 },
                        &samples,
                    )
                    .map_err(|e| invalid(format!("{name}: {e}")))?;
                LayerContent::Raster(surface)
            }
        };
        document.layers.push(finish_layer(Layer::new(name, content), layer));
    }
    Ok(ImportResult { document, warnings, source_read_only: true, preview_only: false })
}

/// The PNG preview an `.sssp` container carries, read straight from its `previews` table: no
/// metadata, no tiles. C3's own picker draws this page, and a project is routinely hundreds of
/// megabytes, so nothing here touches the layers.
pub fn preview_png(path: &Path) -> Option<Vec<u8>> {
    photocraft_sssp::preview(path).ok().flatten().map(|preview| preview.bytes)
}

/// A preview-sized PNG for whatever an `.sssp` file actually is, for Home's calendar:
///
/// * C3's SQLite container answers with its own `previews` page when it has one. A save without
///   one (this build's exports before previews were written, or a head C3 stored without them) is
///   composed from its layers when the surfaces that needs stay inside [`COMPOSE_BUDGET_BYTES`];
/// * an OpenRaster archive answers with its stored `Thumbnails/thumbnail.png` or a downscaled
///   composite — the iOS build writes ORA under the same `.sssp` suffix;
/// * the JSON flavour is composed from its layers (its base64 PNGs) when they stay inside
///   [`COMPOSE_BUDGET_BYTES`].
///
/// `None` means "no thumbnail": a foreign file, a project too large to compose, or an archive
/// that holds neither a preview nor a readable layer.
pub fn thumbnail_png(path: &Path, max_dim: u32) -> Option<Vec<u8>> {
    use std::io::Read;

    if max_dim == 0 {
        return None;
    }
    let mut magic = [0u8; 1024];
    let read = std::fs::File::open(path).ok()?.read(&mut magic).ok()?;
    if magic[..read].starts_with(b"PK\x03\x04") {
        return crate::ora::thumbnail_file(path, max_dim);
    }
    if json_body(&magic[..read]).is_some() {
        return json_thumbnail_png(path, max_dim);
    }
    if let Some(png) = preview_png(path) {
        return Some(png);
    }
    container_thumbnail_png(path, max_dim)
}

/// Compose a JSON project's thumbnail when its layers stay inside the Home budget.
fn json_thumbnail_png(path: &Path, max_dim: u32) -> Option<Vec<u8>> {
    if std::fs::metadata(path).ok()?.len() > 512 << 20 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let root: Value = serde_json::from_slice(&bytes).ok()?;
    if text(&root, "formatName") != Some("sssp") {
        return None;
    }
    let width = number(&root, "canvasWidth")?;
    let height = number(&root, "canvasHeight")?;
    let layers = root.get("layers").and_then(Value::as_array)?;
    let raster_layers = layers.iter().filter(|layer| text(layer, "type").unwrap_or("raster") != "adjustment").count().max(1) as f64;
    if width < 1.0 || height < 1.0 || width * height * 24.0 * raster_layers > COMPOSE_BUDGET_BYTES as f64 {
        return None;
    }
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("project.sssp");
    let imported = import_json(name, &bytes).ok()?;
    composite_png(&imported.document, max_dim)
}

/// `RGBA32F` surfaces for every raster layer, plus the assembly buffers, for one 8-bit pixel:
/// the number Home's thumbnail budget counts against, with room for the `f32` peak.
const COMPOSE_BUDGET_BYTES: u64 = 900 * 1024 * 1024;

/// Compose a container that has no stored preview, when the layers fit the budget.
fn container_thumbnail_png(path: &Path, max_dim: u32) -> Option<Vec<u8>> {
    let summary = photocraft_sssp::summary(path).ok()?;
    let pixels = u64::from(summary.width) * u64::from(summary.height);
    let cost = pixels.saturating_mul(24).saturating_mul(summary.raster_layers.max(1) as u64);
    if pixels == 0 || cost > COMPOSE_BUDGET_BYTES {
        return None;
    }
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("project.sssp");
    let imported = import_path(name, path).ok()?;
    composite_png(&imported.document, max_dim)
}

/// C3's camelCase name for a blend mode (the inverse of [`blend_mode`]).
fn blend_text(mode: BlendMode) -> &'static str {
    match mode {
        BlendMode::PassThrough => "passThrough",
        BlendMode::Normal => "normal",
        BlendMode::Dissolve => "dissolve",
        BlendMode::Darken => "darken",
        BlendMode::Multiply => "multiply",
        BlendMode::ColorBurn => "colorBurn",
        BlendMode::WatercolorBurn => "watercolorBurn",
        BlendMode::LinearBurn => "linearBurn",
        BlendMode::DarkerColor => "darkerColor",
        BlendMode::Lighten => "lighten",
        BlendMode::Screen => "screen",
        BlendMode::Spectral => "spectral",
        BlendMode::ColorDodge => "colorDodge",
        BlendMode::LinearDodge => "linearDodge",
        BlendMode::LighterColor => "lighterColor",
        BlendMode::Overlay => "overlay",
        BlendMode::SoftLight => "softLight",
        BlendMode::HardLight => "hardLight",
        BlendMode::VividLight => "vividLight",
        BlendMode::LinearLight => "linearLight",
        BlendMode::PinLight => "pinLight",
        BlendMode::HardMix => "hardMix",
        BlendMode::Difference => "difference",
        BlendMode::Exclusion => "exclusion",
        BlendMode::Subtract => "subtract",
        BlendMode::Divide => "divide",
        BlendMode::InvertColor => "invert",
        BlendMode::Hue => "hue",
        BlendMode::Saturation => "saturation",
        BlendMode::Color => "color",
        BlendMode::Luminosity => "luminosity",
        _ => "normal",
    }
}

/// The C3 stack JSON for an adjustment this build creates itself (not one imported from an
/// `.sssp`): everything C3 needs to read the layer back as the kind it is.
fn new_stack_json(adjustment: &Adjustment) -> Option<Value> {
    halftone_json(adjustment)
        .or_else(|| cmyk_screen_json(adjustment))
        .or_else(|| line_art_json(adjustment))
        .or_else(|| chromatic_aberration_json(adjustment))
}

/// `cmykScreenPrint`: C3 keeps the plates flat in the payload and turns the panel on with
/// `cmykMode`.
fn cmyk_screen_json(adjustment: &Adjustment) -> Option<Value> {
    let Adjustment::CmykScreenPrint { dot_size, angle, cyan, magenta, yellow, black } = adjustment else {
        return None;
    };
    Some(serde_json::json!({
        "kind": "cmykScreenPrint",
        "payload": {
            "cmykMode": true, "cmykDotSize": dot_size, "cmykAngle": angle,
            "cmykCyan": cyan, "cmykMagenta": magenta, "cmykYellow": yellow, "cmykBlack": black,
        },
        "enabledKinds": ["cmykScreenPrint"],
        "strengths": {},
        "processingOrder": ["cmykScreenPrint"],
    }))
}

/// `lineArt`: C3 keeps its object under `payload.lineArt`.
fn line_art_json(adjustment: &Adjustment) -> Option<Value> {
    let Adjustment::LineArt { intensity, sharpness, thickness, shadows, midtones, highlights, color, blend } = adjustment else {
        return None;
    };
    Some(serde_json::json!({
        "kind": "lineArt",
        "payload": { "lineArt": {
            "blendMode": match blend {
                photocraft_doc::adjust::LineArtBlend::Normal => "normal",
                photocraft_doc::adjust::LineArtBlend::Multiply => "multiply",
                photocraft_doc::adjust::LineArtBlend::Screen => "screen",
                photocraft_doc::adjust::LineArtBlend::Overlay => "overlay",
            },
            "color": format!(
                "#{:02X}{:02X}{:02X}",
                (color[0] * 255.0).round().clamp(0.0, 255.0) as u8,
                (color[1] * 255.0).round().clamp(0.0, 255.0) as u8,
                (color[2] * 255.0).round().clamp(0.0, 255.0) as u8
            ),
            "intensity": intensity, "sharpness": sharpness, "thickness": thickness,
            "shadowsOpacity": shadows, "midtonesOpacity": midtones, "highlightsOpacity": highlights,
        }},
        "enabledKinds": ["lineArt"],
        "strengths": {},
        "processingOrder": ["lineArt"],
    }))
}

/// `chromaticAberration` (色散): C3 keeps its object under `payload.chromaticAberration`.
fn chromatic_aberration_json(adjustment: &Adjustment) -> Option<Value> {
    let Adjustment::ChromaticAberration { strength, edge_sharpen, angle, corner_boost, dynamic_blur } = adjustment else {
        return None;
    };
    Some(serde_json::json!({
        "kind": "chromaticAberration",
        "payload": { "chromaticAberration": {
            "strength": strength, "edgeSharpen": edge_sharpen, "angle": angle,
            "cornerBoost": corner_boost, "dynamicBlur": dynamic_blur,
        }},
        "enabledKinds": ["chromaticAberration"],
        "strengths": {},
        "processingOrder": ["chromaticAberration"],
    }))
}

fn halftone_json(adjustment: &Adjustment) -> Option<Value> {
    let Adjustment::Halftone {
        size,
        angle,
        density,
        contrast,
        brightness,
        jitter,
        shape,
        color,
        preserve_white,
        white,
        black,
    } = adjustment
    else {
        return None;
    };
    let shape = match shape {
        photocraft_doc::adjust::HalftoneShape::Square => "square",
        photocraft_doc::adjust::HalftoneShape::Line => "line",
        photocraft_doc::adjust::HalftoneShape::Ellipse => "ellipse",
        photocraft_doc::adjust::HalftoneShape::Round => "round",
        _ => "round",
    };
    Some(serde_json::json!({
        "kind": "halftone",
        "payload": { "halftone": {
            // C3 measures the screen as lines: its shader uses cells of 180 / frequency pixels.
            "frequency": (180.0 / size.max(0.5)).clamp(1.0, 96.0),
            "angle": angle, "density": density, "contrast": contrast,
            "brightness": brightness, "jitter": jitter, "shape": shape,
            "colorMode": if *color { "color" } else { "mono" },
            "preserveWhite": preserve_white, "white": white, "black": black,
        }},
        "enabledKinds": ["halftone"],
        "strengths": {},
        "processingOrder": ["halftone"],
    }))
}

/// Write our curve points back into the recorded C3 payload.
///
/// A point that did not move keeps its original object, bezier handles included, so an untouched
/// curve is written back exactly; only points the user added or dragged get a bare `{x, y}` and
/// C3 rebuilds their handles.
fn refresh_curves(
    recorded: &mut Value,
    master: &[photocraft_doc::adjust::CurvePoint],
    per_channel: &[Vec<photocraft_doc::adjust::CurvePoint>; 3],
) {
    let Some(points) = recorded
        .get_mut("payload")
        .and_then(|payload| payload.get_mut("curves"))
        .and_then(|curves| curves.get_mut("controlPoints"))
    else {
        return;
    };
    let channels: [(&str, &[photocraft_doc::adjust::CurvePoint]); 4] = [
        ("rgb", master),
        ("r", &per_channel[0]),
        ("g", &per_channel[1]),
        ("b", &per_channel[2]),
    ];
    for (key, curve) in channels {
        let original: Vec<Value> = points
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let at = |value: &Value| (number(value, "x"), number(value, "y"));
        let moved = original.len() != curve.len()
            || curve.iter().zip(original.iter()).any(|(point, before)| {
                let (x, y) = at(before);
                let (x, y) = (x.unwrap_or(-1.0), y.unwrap_or(-1.0));
                (x - point.input as f64 * 255.0).abs() > 0.5 || (y - point.output as f64 * 255.0).abs() > 0.5
            });
        if !moved {
            continue;
        }
        let list: Vec<Value> = curve
            .iter()
            .map(|point| {
                let x = (point.input as f64 * 255.0).round();
                let y = (point.output as f64 * 255.0).round();
                original
                    .iter()
                    .find(|before| {
                        let (bx, by) = at(before);
                        (bx.unwrap_or(-1.0) - x).abs() < 0.5 && (by.unwrap_or(-1.0) - y).abs() < 0.5
                    })
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({ "x": x, "y": y }))
            })
            .collect();
        points[key] = Value::Array(list);
    }
}

/// Longest side of the PNG preview an `.sssp` save embeds. C3's picker draws it, and Home's
/// calendar and long-press preview read it without assembling a single layer, so one page serves
/// every size those views ask for.
const PREVIEW_SIDE: u32 = 1024;

/// The composite an `.sssp` save stores in the container's `previews` table, or the page Home's
/// calendar shows for a project without one.
fn composite_png(doc: &Document, max_dim: u32) -> Option<Vec<u8>> {
    let rgba = photocraft_compose::thumbnail(doc, max_dim);
    if rgba.width == 0 || rgba.height == 0 || rgba.pixels.len() != rgba.width as usize * rgba.height as usize * 4 {
        return None;
    }
    let image = photocraft_codecs::Image::from_u8(rgba.width, rgba.height, photocraft_codecs::ChannelLayout::Rgba, rgba.pixels).ok()?;
    photocraft_codecs::encode(&image, photocraft_codecs::Format::Png, &photocraft_codecs::EncodeOptions::default()).ok()
}

/// Save a document as an SSSP project C3 can open again.
pub fn export(doc: &Document, ctl: &photocraft_raster::Interrupt) -> Result<ExportResult> {
    let width = doc.size.width;
    let height = doc.size.height;
    let mut warnings = Vec::new();
    let project = photocraft_sssp::Project::new_document(width, height, 256);
    let tile_size = project.tile_size();
    let rect = Rect { x0: 0, y0: 0, x1: width as i32, y1: height as i32 };
    let mut layers = Vec::new();
    let mut tiles = Vec::new();
    // A document lists layers bottom to top; C3 stores them top to bottom.
    for (index, layer) in doc.layers.iter().rev().enumerate() {
        ctl.check().map_err(|_| IoError::Cancelled)?;
        let id = format!("pc-{index}");
        let mut json = serde_json::json!({
            "id": id,
            "name": layer.name,
            "visible": layer.visible,
            "locked": layer.locks.all,
            "isSolidBackground": false,
            "opacity": layer.opacity,
            "blendMode": blend_text(layer.blend),
            "clipsToLayerBelow": layer.clipped,
            "colorHex": "#FFFFFF",
            "style": {},
        });
        match &layer.content {
            LayerContent::Raster(surface) => {
                let samples = surface
                    .try_read_region(rect)
                    .map_err(|e| invalid(format!("{}: {e}", layer.name)))?;
                let mut half = Vec::with_capacity(samples.len() * 2);
                for sample in &samples {
                    half.extend_from_slice(&photocraft_codecs::f16::from_f32(*sample).to_bits().to_le_bytes());
                }
                match photocraft_sssp::split_layer(&id, width, height, tile_size, &half, &id) {
                    Ok(mut layer_tiles) => tiles.append(&mut layer_tiles),
                    Err(e) => {
                        warnings.push(format!("{}: tiles were left empty ({e})", layer.name));
                    }
                }
                json["type"] = Value::String("raster".into());
                json["imageDataBase64"] = Value::String(String::new());
            }
            LayerContent::Adjustment(adjustment) => {
                json["type"] = Value::String("adjustment".into());
                // A layer that came from C3 carries its whole stack (kind order and the kinds
                // nothing here evaluates): write that back so the merged panel stays merged on
                // C3's side, and only refresh the part this build really shows.
                if let Some(mut recorded) = recorded_stack(layer) {
                    // Refresh the one kind this build really shows, keep the rest of the stack.
                    if let Some(halftone) = halftone_json(adjustment) {
                        recorded["kind"] = Value::String("halftone".into());
                        recorded["payload"]["halftone"] = halftone["payload"]["halftone"].clone();
                    } else if let Adjustment::CmykScreenPrint { dot_size, angle, cyan, magenta, yellow, black } = adjustment {
                        let payload = &mut recorded["payload"];
                        payload["cmykDotSize"] = Value::from(*dot_size);
                        payload["cmykAngle"] = Value::from(*angle);
                        payload["cmykCyan"] = Value::from(*cyan);
                        payload["cmykMagenta"] = Value::from(*magenta);
                        payload["cmykYellow"] = Value::from(*yellow);
                        payload["cmykBlack"] = Value::from(*black);
                        payload["cmykMode"] = Value::Bool(true);
                    } else if let Adjustment::LineArt { intensity, sharpness, thickness, shadows, midtones, highlights, color, blend } = adjustment {
                        recorded["payload"]["lineArt"] = serde_json::json!({
                            "blendMode": match blend {
                                photocraft_doc::adjust::LineArtBlend::Normal => "normal",
                                photocraft_doc::adjust::LineArtBlend::Multiply => "multiply",
                                photocraft_doc::adjust::LineArtBlend::Screen => "screen",
                                photocraft_doc::adjust::LineArtBlend::Overlay => "overlay",
                            },
                            "color": format!(
                                "#{:02X}{:02X}{:02X}",
                                (color[0] * 255.0).round().clamp(0.0, 255.0) as u8,
                                (color[1] * 255.0).round().clamp(0.0, 255.0) as u8,
                                (color[2] * 255.0).round().clamp(0.0, 255.0) as u8
                            ),
                            "intensity": intensity, "sharpness": sharpness, "thickness": thickness,
                            "shadowsOpacity": shadows, "midtonesOpacity": midtones, "highlightsOpacity": highlights,
                        });
                    } else if let Adjustment::GradientMap { stops, reverse, .. } = adjustment {
                        recorded["payload"]["gradientMap"]["reverse"] = Value::Bool(*reverse);
                        let mut stops_json: Vec<Value> = stops
                            .iter()
                            .map(|(at, color)| {
                                serde_json::json!({
                                    "position": at,
                                    "color": format!(
                                        "#{:02X}{:02X}{:02X}",
                                        (color[0] * 255.0).round() as u8,
                                        (color[1] * 255.0).round() as u8,
                                        (color[2] * 255.0).round() as u8
                                    ),
                                })
                            })
                            .collect();
                        recorded["payload"]["gradientMap"]["stops"] = Value::Array(std::mem::take(&mut stops_json));
                    } else if let Adjustment::HueSaturation { hue, saturation, lightness, colorize, .. } = adjustment {
                        recorded["payload"]["psHueSaturation"] = serde_json::json!({
                            "colorize": colorize, "hue": hue, "saturation": saturation, "lightness": lightness,
                        });
                    } else if let Adjustment::Curves { master, per_channel, .. } = adjustment {
                        refresh_curves(&mut recorded, master, per_channel);
                    } else if let Some(refreshed) = chromatic_aberration_json(adjustment) {
                        recorded["payload"]["chromaticAberration"] = refreshed["payload"]["chromaticAberration"].clone();
                    }
                    json["adjustment"] = recorded;
                    layers.push(json);
                    continue;
                }
                match new_stack_json(adjustment) {
                    Some(adjustment) => json["adjustment"] = adjustment,
                    None => match adjustment {
                        Adjustment::Unsupported { psd_key, raw } => {
                            match serde_json::from_slice::<Value>(raw) {
                                Ok(original) => json["adjustment"] = original,
                                Err(_) => {
                                    warnings.push(format!(
                                        "{}: the {psd_key} adjustment has no SSSP payload and is saved empty",
                                        layer.name
                                    ));
                                    json["adjustment"] = serde_json::json!({
                                        "kind": psd_key, "payload": {}, "enabledKinds": [psd_key],
                                        "strengths": {}, "processingOrder": [psd_key],
                                    });
                                }
                            }
                        }
                        _ => {
                            warnings.push(format!(
                                "{}: {} cannot be expressed in SSSP yet and is saved empty",
                                layer.name,
                                adjustment.label()
                            ));
                            json["adjustment"] = serde_json::json!({
                                "kind": "unknown", "payload": {}, "enabledKinds": [],
                                "strengths": {}, "processingOrder": [],
                            });
                        }
                    },
                }
            }
            other => {
                warnings.push(format!("{}: {} layers are flattened away in SSSP", layer.name, other.kind_name()));
                json["type"] = Value::String("raster".into());
            }
        }
        layers.push(json);
    }
    let ids: Vec<Value> = layers.iter().map(|l| l["id"].clone()).collect();
    let mut project = project;
    project.metadata["layers"] = Value::Array(layers);
    project.metadata["layerOrder"] = Value::Array(ids);
    project.metadata["canvasDPI"] = Value::from(doc.resolution_dpi);
    project.tiles = tiles;
    // C3 keeps a preview per save, and Home's calendar draws it instead of decoding the layers.
    // A project saved without one falls back to a generic icon until it is saved again.
    project.preview = composite_png(doc, PREVIEW_SIDE).map(|bytes| photocraft_sssp::Preview { generation: project.generation, bytes });
    let bytes = photocraft_sssp::write_bytes(&project).map_err(|e| invalid(format!("{e}")))?;
    ctl.progress(1.0);
    Ok(ExportResult { bytes, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Option<Vec<u8>> {
        let path = std::path::PathBuf::from(std::env::var("HOME").ok()?).join("Desktop/小 p 设计/s2.sssp");
        path.is_file().then(|| std::fs::read(&path).ok()).flatten()
    }

    #[test]
    fn imports_a_real_c3_project() {
        let Some(bytes) = sample() else {
            eprintln!("skipped: no .sssp sample on this machine");
            return;
        };
        let result = import("s2.sssp", &bytes).expect("import");
        assert_eq!(result.document.size.width, 5000);
        assert_eq!(result.document.size.height, 6000);
        assert_eq!(result.document.layers.len(), 8);
        // The sample's adjustment layer is a `psHueSaturation` panel C3 has switched **off**
        // (`enabledKinds: []`, saturation -100): C3 renders the artwork in colour, so importing it
        // must not desaturate anything, and the settings stay in the recorded stack.
        assert!(result.document.layers.iter().all(|layer| !matches!(
            &layer.content,
            LayerContent::Adjustment(Adjustment::HueSaturation { .. })
        )), "a switched-off panel must stay inert: {:?}", result.warnings);
        assert!(result.document.layers.iter().any(|layer| matches!(
            &layer.content,
            LayerContent::Adjustment(Adjustment::Unsupported { psd_key, .. }) if psd_key == "psHueSaturation"
        )));
        // A raster layer really carries pixels: the bottom one is the background.
        let raster = result.document.layers.iter().find_map(|layer| match &layer.content {
            LayerContent::Raster(surface) => Some(surface),
            _ => None,
        }).expect("a raster layer");
        assert!(raster.tiles().count() > 0);
        println!("warnings: {:?}", result.warnings);
    }

    fn sample_gradient_map() -> Option<Vec<u8>> {
        let path = std::path::PathBuf::from(std::env::var("HOME").ok()?).join("Desktop/小 p 目录/sp__20261102131541.sssp");
        path.is_file().then(|| std::fs::read(&path).ok()).flatten()
    }

    #[test]
    fn a_gradient_map_layer_keeps_its_stops() {
        let Some(bytes) = sample_gradient_map() else {
            eprintln!("skipped: no gradient map sample on this machine");
            return;
        };
        let result = import("sp.sssp", &bytes).expect("import");
        let map = result.document.layers.iter().find_map(|layer| match &layer.content {
            LayerContent::Adjustment(Adjustment::GradientMap { stops, reverse, .. }) => Some((stops.clone(), *reverse)),
            _ => None,
        });
        let Some((stops, reverse)) = map else {
            panic!("the gradient map layer did not import: {:?}", result.warnings);
        };
        assert_eq!(stops.len(), 4);
        assert!(stops.windows(2).all(|w| w[0].0 <= w[1].0), "stops stay in order");
        assert!(!reverse);
        // Round trip: the stack record keeps the kinds C3 wrote.
        let ctl = photocraft_raster::Interrupt::new(&|| false, &|_| {});
        let saved = export(&result.document, &ctl).expect("export");
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let stack = project.layers().iter().find_map(|layer| layer.get("adjustment")).expect("a stack");
        assert_eq!(stack.get("kind").and_then(Value::as_str), Some("gradientMap"));
        assert!(stack["payload"]["gradientMap"]["stops"].as_array().is_some_and(|s| s.len() >= 2));
    }

    /// A merged C3 panel: one layer, two effects. This build shows the first one it understands and
    /// keeps the whole stack recorded, so C3 gets both back.
    #[test]
    fn cmyk_and_line_art_kinds_map_to_their_own_layers() {
        let mut project = photocraft_sssp::Project::new_document(20, 20, 16);
        project.metadata["layers"] = serde_json::json!([
            {
                "id": "cmyk", "name": "CMYK", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
                "adjustment": {
                    "kind": "cmykScreenPrint", "enabledKinds": ["cmykScreenPrint"], "strengths": {},
                    "payload": { "cmykDotSize": 60, "cmykAngle": 22, "cmykMode": true,
                                 "cmykCyan": 12, "cmykMagenta": -8, "cmykYellow": 4, "cmykBlack": 33 }
                }
            },
            {
                "id": "line", "name": "线条强化", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
                "adjustment": {
                    "kind": "lineArt", "enabledKinds": ["lineArt"], "strengths": {},
                    "payload": { "lineArt": { "blendMode": "multiply", "color": "#112233", "highlightsOpacity": 90,
                        "intensity": 100, "midtonesOpacity": 32, "shadowsOpacity": 24, "sharpness": 100, "thickness": 13 } }
                }
            }
        ]);
        let bytes = photocraft_sssp::write_bytes(&project).expect("write");
        let result = import("kinds.sssp", &bytes).expect("import");
        let cmyk = result.document.layers.iter().find_map(|l| match &l.content {
            LayerContent::Adjustment(Adjustment::CmykScreenPrint { dot_size, angle, cyan, magenta, yellow, black }) => {
                Some((*dot_size, *angle, *cyan, *magenta, *yellow, *black))
            }
            _ => None,
        }).expect("a CMYK layer");
        assert_eq!(cmyk, (60.0, 22.0, 12.0, -8.0, 4.0, 33.0));
        let line = result.document.layers.iter().find_map(|l| match &l.content {
            LayerContent::Adjustment(Adjustment::LineArt { thickness, blend, color, .. }) => Some((*thickness, *blend, *color)),
            _ => None,
        }).expect("a line art layer");
        assert_eq!(line.0, 13.0);
        assert_eq!(line.1, photocraft_doc::adjust::LineArtBlend::Multiply);
        assert!((line.2[0] - 0x11 as f32 / 255.0).abs() < 0.01);

        // And both go back to C3 under their own kinds.
        let ctl = photocraft_raster::Interrupt::new(&|| false, &|_| {});
        let saved = export(&result.document, &ctl).expect("export");
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let kinds: Vec<String> = project.layers().iter().filter_map(|l| l.get("adjustment")).map(|a| a["kind"].as_str().unwrap_or("").to_string()).collect();
        assert_eq!(kinds, ["cmykScreenPrint", "lineArt"]);
        let cmyk_back = &project.layers()[0]["adjustment"]["payload"];
        assert_eq!(cmyk_back["cmykDotSize"], serde_json::json!(60.0));
        assert_eq!(cmyk_back["cmykBlack"], serde_json::json!(33.0));
        let line_back = &project.layers()[1]["adjustment"]["payload"]["lineArt"];
        assert_eq!(line_back["blendMode"].as_str(), Some("multiply"));
        assert_eq!(line_back["thickness"], serde_json::json!(13.0));
    }

    /// A merged C3 panel renders only what it switched on: the panel reads "halftone" but the
    /// halftone is off and only the line art is on, so nothing may be screened.
    #[test]
    fn a_merged_panel_renders_only_the_kinds_it_switched_on() {
        let mut project = photocraft_sssp::Project::new_document(20, 20, 16);
        project.metadata["layers"] = serde_json::json!([{
            "id": "panel", "name": "调色 1", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
            "adjustment": {
                "kind": "halftone", "enabledKinds": ["lineArt"], "strengths": {},
                "payload": {
                    "halftone": { "frequency": 20, "angle": 45, "density": 88, "colorMode": "mono" },
                    "lineArt": { "blendMode": "multiply", "color": "#112233", "intensity": 60,
                        "sharpness": 40, "thickness": 8, "shadowsOpacity": 20, "midtonesOpacity": 30, "highlightsOpacity": 40 }
                }
            }
        }]);
        let bytes = photocraft_sssp::write_bytes(&project).expect("write");
        let result = import("panel.sssp", &bytes).expect("import");
        match &result.document.layers[0].content {
            LayerContent::Adjustment(Adjustment::LineArt { intensity, .. }) => assert_eq!(*intensity, 60.0),
            other => panic!("expected the line art the panel switched on, got {other:?}: {:?}", result.warnings),
        }
    }

    /// A panel with every effect switched off does nothing in C3, so it must do nothing here —
    /// not the `kind` the panel happens to be titled after.
    #[test]
    fn a_layer_whose_effects_are_switched_off_stays_inert() {
        let mut project = photocraft_sssp::Project::new_document(20, 20, 16);
        project.metadata["layers"] = serde_json::json!([{
            "id": "off", "name": "色相/饱和度 1", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
            "adjustment": {
                "kind": "psHueSaturation", "enabledKinds": [], "processingOrder": ["psHueSaturation"], "strengths": {},
                "payload": { "psHueSaturation": { "colorize": false, "hue": 0, "lightness": 0, "saturation": -100, "range": "master", "tolerance": 0 } }
            }
        }]);
        let bytes = photocraft_sssp::write_bytes(&project).expect("write");
        let result = import("off.sssp", &bytes).expect("import");
        match &result.document.layers[0].content {
            LayerContent::Adjustment(Adjustment::Unsupported { psd_key, .. }) => assert_eq!(psd_key, "psHueSaturation"),
            other => panic!("a switched-off panel must not desaturate the artwork, got {other:?}"),
        }
        assert!(result.warnings.iter().any(|w| w.contains("switched off")), "{:?}", result.warnings);
    }

    #[test]
    fn curve_points_become_a_curves_adjustment() {
        let mut project = photocraft_sssp::Project::new_document(20, 20, 16);
        project.metadata["layers"] = serde_json::json!([{
            "id": "tone", "name": "调整图层", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
            "adjustment": {
                "kind": "curves", "enabledKinds": ["curves"], "strengths": {},
                "payload": { "curves": { "controlPoints": {
                    "rgb": [{ "x": 0, "y": 0 }, { "x": 135.5, "y": 87 }, { "x": 255, "y": 255 }],
                    "r": [{ "x": 0, "y": 0 }, { "x": 57, "y": 76 }, { "x": 137, "y": 173 }, { "x": 255, "y": 255 }],
                    "g": [{ "x": 0, "y": 0 }, { "x": 255, "y": 255 }],
                    "b": [{ "x": 0, "y": 0 }, { "x": 255, "y": 255 }]
                } } }
            }
        }]);
        let bytes = photocraft_sssp::write_bytes(&project).expect("write");
        let result = import("tone.sssp", &bytes).expect("import");
        let (master, per_channel) = match &result.document.layers[0].content {
            LayerContent::Adjustment(Adjustment::Curves { master, per_channel, .. }) => (master.clone(), per_channel.clone()),
            other => panic!("expected a curves adjustment, got {other:?}: {:?}", result.warnings),
        };
        assert_eq!(master.len(), 3);
        assert!((master[1].input - 135.5 / 255.0).abs() < 1e-4);
        assert!((master[1].output - 87.0 / 255.0).abs() < 1e-4);
        assert_eq!(per_channel[0].len(), 4);
        assert!(photocraft_doc::adjust::is_identity_curve(&per_channel[1]));

        // The points go back to C3 in 0..255, and the handles they already had stay with them.
        let ctl = photocraft_raster::Interrupt::new(&|| false, &|_| {});
        let saved = export(&result.document, &ctl).expect("export");
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let points = &project.layers()[0]["adjustment"]["payload"]["curves"]["controlPoints"];
        // 135.5 went out as 135.5: the round trip does not round a point it did not move.
        assert_eq!(points["rgb"][1]["x"], serde_json::json!(135.5));
        assert_eq!(points["rgb"][1]["y"].as_f64(), Some(87.0));
        assert_eq!(points["r"].as_array().map(Vec::len), Some(4));
    }

    #[test]
    fn halftone_frequency_becomes_the_screen_period() {
        let mut project = photocraft_sssp::Project::new_document(20, 20, 16);
        project.metadata["layers"] = serde_json::json!([{
            "id": "dots", "name": "网点", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
            "adjustment": {
                "kind": "halftone", "enabledKinds": ["halftone"], "strengths": {},
                "payload": { "halftone": { "frequency": 20, "angle": 45, "density": 88, "contrast": 4,
                    "brightness": -22, "jitter": 8, "shape": "circle", "colorMode": "mono", "preserveWhite": true } }
            }
        }]);
        let bytes = photocraft_sssp::write_bytes(&project).expect("write");
        let result = import("dots.sssp", &bytes).expect("import");
        let halftone = result.document.layers.iter().find_map(|l| match &l.content {
            LayerContent::Adjustment(Adjustment::Halftone { size, angle, density, color, .. }) => Some((*size, *angle, *density, *color)),
            _ => None,
        }).expect("a halftone layer");
        // C3's shader: cell = 180 / frequency, clamped at 2 px.
        assert!((halftone.0 - 9.0).abs() < 0.01, "{halftone:?}");
        assert_eq!(halftone.1, 45.0);
        assert_eq!(halftone.2, 88.0);
        assert!(!halftone.3, "mono stays mono");
    }

    /// Renders a real project through the flat exporter, as a picture to look at. Run with
    /// `cargo test -p photocraft-io --lib sssp::tests::renders_a_real_project -- --ignored`.
    #[test]
    #[ignore]
    fn renders_a_real_project() {
        let Some(bytes) = sample() else { return };
        let result = import("s2.sssp", &bytes).expect("import");
        let ctl = photocraft_raster::Interrupt::new(&|| false, &|_| {});
        let exported = crate::export_with(&result.document, "sssp-render.png", &crate::ExportOptions::default(), &ctl)
            .expect("render");
        std::fs::write("/tmp/sssp-render.png", &exported.bytes).expect("write");
        eprintln!("rendered {} bytes, warnings {:?}", exported.bytes.len(), exported.warnings);
    }

    #[test]
    fn a_merged_stack_keeps_every_kind_and_its_order() {
        let mut project = photocraft_sssp::Project::new_document(40, 30, 16);
        project.metadata["layers"] = serde_json::json!([{
            "id": "merged",
            "name": "合并调整",
            "type": "adjustment",
            "visible": true,
            "opacity": 1.0,
            "blendMode": "normal",
            "adjustment": {
                "kind": "screenPrint",
                "enabledKinds": ["halftone", "gradientMap"],
                "processingOrder": ["gradientMap", "halftone"],
                "strengths": { "gradientMap": 1.0, "halftone": 0.5 },
                "payload": {
                    "halftone": { "size": 9, "angle": 30, "density": 55, "shape": "round" },
                    "gradientMap": {
                        "reverse": false,
                        "stops": [
                            { "position": 0, "color": "#13293d" },
                            { "position": 1, "color": "#f6b26b" }
                        ]
                    }
                }
            }
        }]);
        let bytes = photocraft_sssp::write_bytes(&project).expect("write");
        let result = import("merged.sssp", &bytes).expect("import");
        assert_eq!(result.document.layers.len(), 1);
        // `kind` (screenPrint) has no panel here, so the first kind of the order takes over.
        match &result.document.layers[0].content {
            LayerContent::Adjustment(Adjustment::GradientMap { stops, .. }) => assert_eq!(stops.len(), 2),
            other => panic!("expected the gradient map, got {other:?}: {:?}", result.warnings),
        }
        assert!(result.warnings.iter().any(|w| w.contains("merged 2 effects")), "{:?}", result.warnings);

        let ctl = photocraft_raster::Interrupt::new(&|| false, &|_| {});
        let saved = export(&result.document, &ctl).expect("export");
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let stack = &project.layers()[0]["adjustment"];
        assert_eq!(stack["kind"].as_str(), Some("screenPrint"), "the layer keeps C3's own kind");
        assert_eq!(stack["enabledKinds"], serde_json::json!(["halftone", "gradientMap"]));
        assert_eq!(stack["processingOrder"], serde_json::json!(["gradientMap", "halftone"]));
        assert_eq!(stack["strengths"]["halftone"], serde_json::json!(0.5));
        assert!(stack["payload"]["halftone"]["size"].as_f64().is_some(), "the other kind's payload stays");
    }

    /// The three C3 kinds this build renders natively read all of their settings, and a layer
    /// this build creates writes a stack C3 opens as the same kind.
    #[test]
    fn cmyk_line_art_and_chromatic_aberration_round_trip() {
        let mut project = photocraft_sssp::Project::new_document(20, 20, 16);
        project.metadata["layers"] = serde_json::json!([
            {
                "id": "cmyk", "name": "CMYK", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
                "adjustment": {
                    "kind": "cmykScreenPrint", "enabledKinds": ["cmykScreenPrint"], "strengths": {},
                    "payload": { "cmykMode": true, "cmykDotSize": 60, "cmykAngle": 22,
                                 "cmykCyan": 12, "cmykMagenta": -8, "cmykYellow": 4, "cmykBlack": 33 }
                }
            },
            {
                "id": "split", "name": "色散", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
                "adjustment": {
                    "kind": "chromaticAberration", "enabledKinds": ["chromaticAberration"], "strengths": {},
                    "payload": { "chromaticAberration": { "strength": 62, "edgeSharpen": 18, "angle": -12, "cornerBoost": 250, "dynamicBlur": 40 } }
                }
            },
            {
                "id": "line", "name": "线条强化", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
                "adjustment": {
                    "kind": "lineArt", "enabledKinds": ["lineArt"], "strengths": {},
                    "payload": { "lineArt": { "blendMode": "screen", "color": "#336699", "intensity": 120,
                        "sharpness": 55, "thickness": 9, "shadowsOpacity": 10, "midtonesOpacity": 20, "highlightsOpacity": 30 } }
                }
            }
        ]);
        let bytes = photocraft_sssp::write_bytes(&project).expect("write");
        let result = import("three.sssp", &bytes).expect("import");

        let cmyk = result.document.layers.iter().find_map(|l| match &l.content {
            LayerContent::Adjustment(Adjustment::CmykScreenPrint { dot_size, angle, cyan, magenta, yellow, black }) => {
                Some((*dot_size, *angle, *cyan, *magenta, *yellow, *black))
            }
            _ => None,
        })
        .expect("a CMYK layer");
        assert_eq!(cmyk, (60.0, 22.0, 12.0, -8.0, 4.0, 33.0));

        let split = result.document.layers.iter().find_map(|l| match &l.content {
            LayerContent::Adjustment(Adjustment::ChromaticAberration { strength, edge_sharpen, angle, corner_boost, dynamic_blur }) => {
                Some((*strength, *edge_sharpen, *angle, *corner_boost, *dynamic_blur))
            }
            _ => None,
        })
        .expect("a 色散 layer");
        assert_eq!(split, (62.0, 18.0, -12.0, 250.0, 40.0));

        let line = result.document.layers.iter().find_map(|l| match &l.content {
            LayerContent::Adjustment(Adjustment::LineArt { intensity, sharpness, thickness, highlights, blend, color, .. }) => {
                Some((*intensity, *sharpness, *thickness, *highlights, *blend, *color))
            }
            _ => None,
        })
        .expect("a line art layer");
        assert_eq!((line.0, line.1, line.2, line.3), (120.0, 55.0, 9.0, 30.0));
        assert_eq!(line.4, photocraft_doc::adjust::LineArtBlend::Screen);
        assert!((line.5[2] - 0x99 as f32 / 255.0).abs() < 0.01);

        // Both directions: C3 opens the exported layers as the same kinds, with the same settings.
        let ctl = photocraft_raster::Interrupt::new(&|| false, &|_| {});
        let saved = export(&result.document, &ctl).expect("export");
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let stacks: Vec<&Value> = project.layers().iter().filter_map(|l| l.get("adjustment")).collect();
        assert_eq!(stacks.len(), 3);
        assert_eq!(stacks[0]["kind"].as_str(), Some("cmykScreenPrint"));
        assert_eq!(stacks[0]["payload"]["cmykDotSize"], serde_json::json!(60.0));
        assert_eq!(stacks[0]["payload"]["cmykMode"], serde_json::json!(true));
        assert_eq!(stacks[1]["kind"].as_str(), Some("chromaticAberration"));
        assert_eq!(stacks[1]["payload"]["chromaticAberration"]["strength"], serde_json::json!(62.0));
        assert_eq!(stacks[1]["payload"]["chromaticAberration"]["cornerBoost"], serde_json::json!(250.0));
        assert_eq!(stacks[2]["kind"].as_str(), Some("lineArt"));
        assert_eq!(stacks[2]["payload"]["lineArt"]["blendMode"].as_str(), Some("screen"));
        assert_eq!(stacks[2]["payload"]["lineArt"]["thickness"], serde_json::json!(9.0));
    }

    #[test]
    fn a_real_project_round_trips_through_the_document() {
        let Some(bytes) = sample() else {
            eprintln!("skipped: no .sssp sample on this machine");
            return;
        };
        let result = import("s2.sssp", &bytes).expect("import");
        let ctl = photocraft_raster::Interrupt::new(&|| false, &|_| {});
        let saved = export(&result.document, &ctl).expect("export");
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        assert_eq!(project.canvas_width(), 5000);
        assert_eq!(project.canvas_height(), 6000);
        assert_eq!(project.layers().len(), 8);
        // C3 opens it again with its own reader: the same heads and a manual generation.
        assert_eq!(project.head, photocraft_sssp::Head::Manual);
        // And our own reader gets the same picture back.
        let again = import("again.sssp", &saved.bytes).expect("re-import");
        assert_eq!(again.document.layers.len(), 8);
        // The merged C3 stack (order and the kinds nothing here evaluates) is written back verbatim.
        let original = photocraft_sssp::read_bytes(&bytes).expect("original");
        for (before, after) in original.layers().iter().zip(project.layers().iter()) {
            if let Some(stack) = before.get("adjustment") {
                assert_eq!(
                    after.get("adjustment").and_then(|a| a.get("processingOrder")),
                    stack.get("processingOrder"),
                    "{} keeps its stack order",
                    before["name"]
                );
                assert_eq!(
                    after.get("adjustment").and_then(|a| a.get("enabledKinds")),
                    stack.get("enabledKinds"),
                    "{} keeps its enabled kinds",
                    before["name"]
                );
            }
        }
        println!("warnings: {:?}", saved.warnings);
    }

    /// Home's calendar (and C3's picker) draw the container's preview instead of assembling the
    /// layers, so every save has to leave one behind — a project saved without it showed a
    /// generic icon.
    #[test]
    fn a_save_carries_the_preview_the_calendar_draws() {
        let mut doc = Document::new("art", Size::new(48, 32), ColorMode::Rgb, SampleType::F32);
        let mut surface = Surface::new(PixelFormat::RGBA32F);
        let samples: Vec<f32> = (0..48 * 32).flat_map(|_| [1.0, 0.0, 0.0, 1.0]).collect();
        surface
            .try_write_region(Rect { x0: 0, y0: 0, x1: 48, y1: 32 }, &samples)
            .expect("write pixels");
        doc.layers.push(Layer::new("paint", LayerContent::Raster(surface)));

        let ctl = photocraft_raster::Interrupt::NONE;
        let saved = export(&doc, &ctl).expect("export");
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let preview = project.preview.expect("a saved project carries a preview");
        assert_eq!(preview.generation, project.generation, "the preview belongs to the written head");
        assert!(preview.bytes.starts_with(b"\x89PNG"), "the preview is a PNG");
        let image = photocraft_codecs::decode(&preview.bytes).expect("decode preview");
        assert_eq!(image.dimensions(), (48, 32), "a small canvas keeps the preview at its own size");
    }

    /// A 4×3 RGBA PNG of one colour, base64-ready, as a JSON project's raster layer stores it.
    fn png_base64(width: u32, height: u32, pixel: [u8; 4]) -> String {
        let rgba: Vec<u8> = (0..width * height).flat_map(|_| pixel).collect();
        let image = photocraft_codecs::Image::from_u8(width, height, ChannelLayout::Rgba, rgba).expect("image");
        let png = photocraft_codecs::encode(&image, photocraft_codecs::Format::Png, &photocraft_codecs::EncodeOptions::default()).expect("png");
        photocraft_sssp::base64_encode(&png)
    }

    /// The JSON flavour C3's older builds wrote: `formatName: "sssp"`, raster layers as base64
    /// PNGs, and a `canvasTexture` block that must be ignored rather than warn or fail.
    #[test]
    fn a_json_project_reads_its_png_layers_and_ignores_canvas_texture() {
        let json = serde_json::json!({
            "formatName": "sssp",
            "formatVersion": 1,
            "canvasWidth": 4,
            "canvasHeight": 3,
            "activeLayerID": "layer-1",
            "canvasTexture": {
                "blendMode": "colorBurn", "lightAngleDegrees": -56.70972, "lightDistance": 0.8500297,
                "opacity": 0.8328043, "presetID": "canvas_preset_1772192595263_66b734",
                "textureID": "canvas_1771134688843_473663"
            },
            "layerOrder": ["layer-1"],
            "layers": [{
                "id": "layer-1", "name": "背景", "type": "raster", "visible": true, "opacity": 1,
                "blendMode": "normal", "locked": false, "colorHex": "#331E02FF",
                "imageDataBase64": png_base64(4, 3, [200, 100, 50, 255]),
                "style": { "stroke": { "blendMode": "normal", "color": "#788000", "enabled": false, "opacity": 1, "position": "outside", "size": 25 } }
            }],
            "savedAt": "2026-06-11T09:13:54Z"
        });
        let bytes = serde_json::to_vec(&json).unwrap();
        let result = import("sp__20260611165711.sssp", &bytes).expect("import the JSON project");
        assert!(result.warnings.is_empty(), "canvasTexture is ignored without a warning: {:?}", result.warnings);
        assert_eq!((result.document.size.width, result.document.size.height), (4, 3));
        assert_eq!(result.document.layers.len(), 1);
        let LayerContent::Raster(surface) = &result.document.layers[0].content else {
            panic!("expected a raster layer");
        };
        let samples = surface.try_read_region(Rect { x0: 0, y0: 0, x1: 4, y1: 3 }).expect("read pixels");
        assert_eq!(samples.len(), 4 * 3 * 4);
        for px in samples.chunks_exact(4) {
            assert!((px[0] - 200.0 / 255.0).abs() < 1e-3, "{px:?}");
            assert!((px[1] - 100.0 / 255.0).abs() < 1e-3, "{px:?}");
            assert!((px[2] - 50.0 / 255.0).abs() < 1e-3, "{px:?}");
            assert!((px[3] - 1.0).abs() < 1e-3, "{px:?}");
        }
    }

    #[test]
    fn a_json_project_follows_layer_order_and_maps_adjustments() {
        let json = serde_json::json!({
            "formatName": "sssp",
            "formatVersion": 1,
            "canvasWidth": 2,
            "canvasHeight": 2,
            // Stored bottom-to-top here, but `layerOrder` puts the adjustment on top.
            "layers": [
                { "id": "bg", "name": "背景", "type": "raster", "visible": true, "opacity": 0.5, "blendMode": "screen", "imageDataBase64": "" },
                {
                    "id": "tone", "name": "色散 1", "type": "adjustment", "visible": true, "opacity": 1, "blendMode": "normal",
                    "adjustment": {
                        "kind": "chromaticAberration", "enabledKinds": ["chromaticAberration"], "strengths": {},
                        "processingOrder": ["chromaticAberration"],
                        "payload": { "chromaticAberration": { "strength": 62, "edgeSharpen": 18, "angle": 0, "cornerBoost": 0, "dynamicBlur": 0 } }
                    }
                }
            ],
            "layerOrder": ["tone", "bg"]
        });
        let bytes = serde_json::to_vec(&json).unwrap();
        let result = import("order.sssp", &bytes).expect("import");
        let names: Vec<&str> = result.document.layers.iter().map(|layer| layer.name.as_str()).collect();
        assert_eq!(names, ["背景", "色散 1"], "bottom to top: the background first, the adjustment on top");
        let LayerContent::Adjustment(Adjustment::ChromaticAberration { strength, edge_sharpen, .. }) = &result.document.layers[1].content else {
            panic!("expected the chromatic aberration layer: {:?}", result.warnings);
        };
        assert_eq!((*strength, *edge_sharpen), (62.0, 18.0));
        assert_eq!(result.document.layers[0].blend, BlendMode::Screen);
        assert_eq!(result.document.layers[0].opacity, 0.5);
    }

    #[test]
    fn a_json_project_gets_a_thumbnail_like_the_other_flavours() {
        let json = serde_json::json!({
            "formatName": "sssp",
            "formatVersion": 1,
            "canvasWidth": 4,
            "canvasHeight": 3,
            "canvasTexture": { "blendMode": "overlaySp", "opacity": 49.7 },
            "layers": [{ "id": "l", "name": "背景", "type": "raster", "visible": true, "opacity": 1, "blendMode": "normal", "imageDataBase64": png_base64(4, 3, [10, 20, 30, 255]) }]
        });
        let path = std::env::temp_dir().join(format!("photocraft-sssp-json-thumb-{}.sssp", std::process::id()));
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        let png = thumbnail_png(&path, 256).expect("a JSON project has a thumbnail");
        let _ = std::fs::remove_file(&path);
        let image = photocraft_codecs::decode(&png).expect("decode thumbnail");
        assert_eq!(image.dimensions(), (4, 3));
    }
}
