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
//!   `processingOrder`): 网点 (`halftone`), 色相/饱和度, 渐变映射, RGB 曲线, RGB 色阶,
//!   色彩平衡, 照片滤镜, 色调分离, 颜色查找, CMYK 分色, 线条强化 and 色散 map onto the
//!   matching adjustment, and a layer whose effects are all off stays inert the way it is in C3;
//! * every other adjustment kind keeps its JSON in [`Adjustment::Unsupported`], so a round trip
//!   does not lose the stack C3 built (PSD cannot hold those kinds at all);
//! * groups are rebuilt as nested [`LayerContent::Group`] layers from C3's `groups` metadata;
//! * layer fields C3 lacks (masks, extra lock bits, fill opacity, extra effects, blend-if,
//!   advanced blending…) travel in the layer's `pc` envelope, and Fill / Shape / Text / Smart
//!   layers are written as C3 raster pixels while their editable description stays in `pc`.
//!
//! A save also embeds a 1024 px PNG preview — the page C3's picker and Home's calendar draw —
//! and [`preview_png`] reads that page back without decoding a single layer.

use std::collections::HashMap;
use std::path::Path;

use photocraft_codecs::{ChannelLayout, SampleType as CSample};
use photocraft_color::{BlendMode, Color, ColorMode, PixelFormat, SampleType};
use photocraft_doc::effects::{Contour, Effect, FxCommon, FxPaint, Shadow, StrokeFx, StrokePosition};
use photocraft_doc::{Adjustment, Document, Effects, LabelColor, Layer, LayerContent, Locks};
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

fn levels(adjustment: &Value) -> Option<Adjustment> {
    use photocraft_doc::adjust::{LevelsChannel, ToneSpace};
    let payload = adjustment.get("payload")?.get("levels")?;
    // C3 stores one channel per payload (`rgb`, `r`, `g`, `b`); only the RGB master has a
    // one-to-one record here.
    if text(payload, "channel").unwrap_or("rgb") != "rgb" {
        return None;
    }
    let scaled = |key: &str, default: f32| number(payload, key).unwrap_or(default as f64) as f32 / 255.0;
    Some(Adjustment::Levels {
        master: LevelsChannel {
            in_black: scaled("inputBlack", 0.0),
            in_white: scaled("inputWhite", 255.0),
            gamma: number(payload, "inputGamma").unwrap_or(1.0) as f32,
            out_black: scaled("outputBlack", 0.0),
            out_white: scaled("outputWhite", 255.0),
        },
        per_channel: Default::default(),
        space: ToneSpace::Rgb,
        black: LevelsChannel::default(),
    })
}

fn color_balance(adjustment: &Value) -> Option<Adjustment> {
    let payload = adjustment.get("payload")?.get("psColorBalance")?;
    let zone = |key: &str| {
        let zone = payload.get(key);
        [
            zone.and_then(|z| number(z, "cyanRed")).unwrap_or(0.0) as f32,
            zone.and_then(|z| number(z, "magentaGreen")).unwrap_or(0.0) as f32,
            zone.and_then(|z| number(z, "yellowBlue")).unwrap_or(0.0) as f32,
        ]
    };
    Some(Adjustment::ColorBalance {
        shadows: zone("shadows"),
        midtones: zone("midtones"),
        highlights: zone("highlights"),
        preserve_luminosity: boolean(payload, "preserveLuminosity", true),
    })
}

fn photo_filter(adjustment: &Value) -> Option<Adjustment> {
    let payload = adjustment.get("payload")?.get("photoFilter")?;
    Some(Adjustment::PhotoFilter {
        color: text(payload, "color").and_then(hex_color).unwrap_or([0.925, 0.541, 0.0]),
        // PhotoCraft keeps density in 0..=1, C3 stores a percentage.
        density: number(payload, "density").unwrap_or(25.0) as f32 / 100.0,
        preserve_luminosity: boolean(payload, "preserveLuminosity", true),
    })
}

fn posterize(adjustment: &Value) -> Option<Adjustment> {
    let payload = adjustment.get("payload")?.get("posterize")?;
    Some(Adjustment::Posterize {
        levels: number(payload, "levels").unwrap_or(4.0).round().clamp(1.0, 255.0) as u32,
    })
}

fn color_lookup(adjustment: &Value) -> Option<Adjustment> {
    let payload = adjustment.get("payload")?.get("lut")?;
    let dimension = number(payload, "dimension")?;
    if !(2.0..=256.0).contains(&dimension) || dimension.fract() != 0.0 {
        return None;
    }
    let size = dimension as u32;
    let values: Vec<f32> = payload
        .get("values")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(Value::as_f64)
        .map(|value| value as f32)
        .collect();
    if photocraft_doc::adjust::lut3d_len(size)? != values.len() {
        return None;
    }
    Some(Adjustment::ColorLookup {
        name: text(payload, "fileName").unwrap_or("").to_string(),
        lut: Some(std::sync::Arc::new(values)),
        size,
        tetrahedral: false,
        dither: false,
        source: None,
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

/// `kind: "details"` (C3's 细节): percentages under `payload.details` (`emboss` is PhotoCraft's
/// extra 浮雕 parameter; missing in C3 files and their preserved payloads → 0).
///
/// C3's decode fills a missing `payload` key with `defaultPayload(for: .details)` (clarity 15,
/// structure 10); when the payload exists but `details` or one of its fields is missing, those
/// values decode as 0.
fn details(adjustment: &Value) -> Option<Adjustment> {
    let Some(payload) = adjustment.get("payload").filter(|v| v.is_object()) else {
        return Some(Adjustment::Details { sharpness: 0.0, clarity: 15.0, dehaze: 0.0, structure: 10.0, center: 0.0, emboss: 0.0 });
    };
    let Some(d) = payload.get("details").filter(|v| v.is_object()) else {
        return Some(Adjustment::Details { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: 0.0 });
    };
    let f = |key: &str| number(d, key).unwrap_or(0.0).clamp(-100.0, 100.0) as f32;
    Some(Adjustment::Details {
        sharpness: f("sharpness"),
        clarity: f("clarity"),
        dehaze: f("dehaze"),
        structure: f("structure"),
        center: f("center"),
        emboss: f("emboss"),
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

/// Every kind C3's `DrawingAdjustmentKind` can decode. A stack whose `kind` (or one of the
/// kinds in `enabledKinds` / `processingOrder`) falls outside this list makes C3's
/// `try? decode` fail and drop the whole adjustment, so such stacks must never be written back.
const C3_ADJUSTMENT_KINDS: [&str; 23] = [
    "levels", "toneAdjust", "colorAdjust", "curves", "psColorBalance", "psHueSaturation",
    "photoFilter", "posterize", "lut", "gradientMap", "replaceColor", "details", "halftone",
    "illustration", "pixel8bit", "cmykScreenPrint", "highlightSeparation",
    "chromaticAberration", "lineArt", "glitch", "grid", "twirl", "ripple",
];

fn c3_adjustment_kind_legal(kind: &str) -> bool {
    C3_ADJUSTMENT_KINDS.contains(&kind)
}

/// Make a recorded stack safe to write back: `kind` must be legal (returns false otherwise) and
/// kind lists may only name legal kinds. Old PhotoCraft saves wrote `kind: "unknown"` /
/// PSD 4-byte keys like `curv`; those stacks cannot be handed to C3 and take the inert-stack path.
fn sanitize_c3_stack(stack: &mut Value) -> bool {
    let Some(kind) = stack.get("kind").and_then(Value::as_str) else { return false };
    if !c3_adjustment_kind_legal(kind) {
        return false;
    }
    for key in ["enabledKinds", "processingOrder"] {
        let Some(value) = stack.get_mut(key) else { continue };
        if let Some(list) = value.as_array() {
            let filtered: Vec<Value> = list
                .iter()
                .filter(|item| item.as_str().is_some_and(c3_adjustment_kind_legal))
                .cloned()
                .collect();
            *value = Value::Array(filtered);
        } else if !value.is_null() {
            // C3's decodeIfPresent treats null like a missing key (falling back to `kind`).
            *value = Value::Null;
        }
    }
    true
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
            "levels" => levels(adjustment),
            "psColorBalance" => color_balance(adjustment),
            "photoFilter" => photo_filter(adjustment),
            "posterize" => posterize(adjustment),
            "lut" => color_lookup(adjustment),
            "cmykScreenPrint" => cmyk_screen_print(adjustment),
            "lineArt" => line_art(adjustment),
            "chromaticAberration" => chromatic_aberration(adjustment),
            "details" => details(adjustment),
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

/// Whether a C3 blend mode name is one our enum talks to without loss.
fn blend_name_known(name: &str) -> bool {
    let key: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect();
    matches!(
        key.as_str(),
        "passthrough"
            | "normal"
            | "dissolve"
            | "darken"
            | "multiply"
            | "colorburn"
            | "watercolorburn"
            | "linearburn"
            | "darkercolor"
            | "lighten"
            | "screen"
            | "spectral"
            | "colordodge"
            | "lineardodge"
            | "add"
            | "lightercolor"
            | "overlay"
            | "softlight"
            | "hardlight"
            | "vividlight"
            | "linearlight"
            | "pinlight"
            | "hardmix"
            | "difference"
            | "exclusion"
            | "subtract"
            | "divide"
            | "invert"
            | "invertcolor"
            | "hue"
            | "saturation"
            | "color"
            | "luminosity"
    )
}

/// The fixed colour table shared with C3 labels. `None` is C3's neutral white.
const LABEL_COLORS: [(LabelColor, &str); 11] = [
    (LabelColor::Red, "#E24A4A"),
    (LabelColor::Orange, "#E8893A"),
    (LabelColor::Yellow, "#E5C43F"),
    (LabelColor::Green, "#69B34C"),
    (LabelColor::Seafoam, "#4DB6AC"),
    (LabelColor::Blue, "#4A90E2"),
    (LabelColor::Indigo, "#5C6BC0"),
    (LabelColor::Violet, "#8E6CCF"),
    (LabelColor::Magenta, "#C95BB8"),
    (LabelColor::Fuchsia, "#E05BA8"),
    (LabelColor::Gray, "#9E9E9E"),
];

fn label_hex(label: LabelColor) -> &'static str {
    LABEL_COLORS
        .iter()
        .find(|(candidate, _)| *candidate == label)
        .map(|(_, hex)| *hex)
        .unwrap_or("#FFFFFF")
}

fn label_from_hex(hex: &str) -> Option<LabelColor> {
    let trimmed = hex.trim().trim_start_matches('#').to_ascii_uppercase();
    if trimmed.len() < 6 {
        return None;
    }
    let rgb = &trimmed[..6];
    if rgb == "FFFFFF" {
        return Some(LabelColor::None);
    }
    LABEL_COLORS.iter().find(|(_, candidate)| *candidate == format!("#{rgb}")).map(|(label, _)| *label)
}

fn color_hex(color: &Color) -> String {
    hex_text(color.to_rgb())
}

fn parse_color_hex(text: &str) -> Option<Color> {
    hex_color(text).map(|[r, g, b]| Color::rgb(r, g, b))
}

fn pc_object(json: &mut Value) -> &mut serde_json::Map<String, Value> {
    if !json.get("pc").is_some_and(Value::is_object) {
        json["pc"] = serde_json::json!({ "version": 1 });
    }
    json["pc"].as_object_mut().expect("pc extension object")
}

fn locks_json(locks: Locks) -> Value {
    serde_json::json!({
        "pixels": locks.pixels,
        "transparency": locks.transparency,
        "position": locks.position,
        "artboard": locks.artboard,
        "all": locks.all,
    })
}

fn locks_from_json(value: &Value) -> Locks {
    Locks {
        pixels: boolean(value, "pixels", false),
        transparency: boolean(value, "transparency", false),
        position: boolean(value, "position", false),
        artboard: boolean(value, "artboard", false),
        all: boolean(value, "all", false),
    }
}

fn label_name(label: LabelColor) -> &'static str {
    match label {
        LabelColor::None => "None",
        LabelColor::Red => "Red",
        LabelColor::Orange => "Orange",
        LabelColor::Yellow => "Yellow",
        LabelColor::Green => "Green",
        LabelColor::Blue => "Blue",
        LabelColor::Violet => "Violet",
        LabelColor::Gray => "Gray",
        LabelColor::Seafoam => "Seafoam",
        LabelColor::Indigo => "Indigo",
        LabelColor::Magenta => "Magenta",
        LabelColor::Fuchsia => "Fuchsia",
    }
}

fn label_from_name(name: &str) -> Option<LabelColor> {
    LabelColor::ALL.into_iter().find(|label| label_name(*label) == name)
}

fn canonical_feed(value: &Value, hasher: &mut blake3::Hasher) {
    match value {
        Value::Null => { hasher.update(b"n;"); }
        Value::Bool(v) => { hasher.update(if *v { b"t;" } else { b"f;" }); }
        Value::Number(n) => {
            hasher.update(b"d:");
            // Feed the numeric value, not its JSON spelling: C3 rewriting `1` as `1.0` must not
            // invalidate the fingerprint of an untouched stack.
            match n.as_f64() {
                Some(v) => {
                    hasher.update(&v.to_bits().to_le_bytes());
                }
                None => {
                    hasher.update(n.to_string().as_bytes());
                }
            }
            hasher.update(b";");
        }
        Value::String(s) => {
            hasher.update(b"s:");
            hasher.update(&(s.len() as u64).to_le_bytes());
            hasher.update(s.as_bytes());
            hasher.update(b";");
        }
        Value::Array(items) => {
            hasher.update(b"[");
            for item in items {
                canonical_feed(item, hasher);
            }
            hasher.update(b"]");
        }
        Value::Object(map) => {
            hasher.update(b"{");
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for key in keys {
                hasher.update(&(key.len() as u64).to_le_bytes());
                hasher.update(key.as_bytes());
                canonical_feed(&map[key], hasher);
            }
            hasher.update(b"}");
        }
    }
}

fn adjustment_fingerprint(adjustment: &Value) -> String {
    let mut hasher = blake3::Hasher::new();
    canonical_feed(adjustment, &mut hasher);
    format!("blake3:{}", hasher.finalize().to_hex())
}

fn mask_to_json(mask: &photocraft_doc::LayerMask, width: u32, height: u32) -> Value {
    let rect = Rect { x0: 0, y0: 0, x1: width as i32, y1: height as i32 };
    let samples = mask.surface.read_region(rect);
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for value in &samples {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    serde_json::json!({
        "enabled": mask.enabled,
        "linked": mask.linked,
        "density": mask.density,
        "feather": mask.feather,
        "width": width,
        "height": height,
        "channels": mask.surface.channels(),
        "values": photocraft_sssp::base64_encode(&bytes),
    })
}

fn mask_from_json(value: &Value, width: u32, height: u32) -> Option<photocraft_doc::LayerMask> {
    let encoded = text(value, "values")?;
    let bytes = photocraft_sssp::base64_decode(encoded).ok()?;
    if bytes.len() % 4 != 0 {
        return None;
    }
    let samples: Vec<f32> = bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect();
    let channels = number(value, "channels").unwrap_or(1.0).max(1.0) as usize;
    if samples.len() != width as usize * height as usize * channels {
        return None;
    }
    let mut surface = Surface::new(PixelFormat::GRAY8);
    let rect = Rect { x0: 0, y0: 0, x1: width as i32, y1: height as i32 };
    let gray: Vec<f32> = if channels == 1 {
        samples
    } else {
        samples.chunks_exact(channels).map(|px| px[0]).collect()
    };
    surface.try_write_region(rect, &gray).ok()?;
    Some(photocraft_doc::LayerMask {
        surface,
        enabled: boolean(value, "enabled", true),
        linked: boolean(value, "linked", true),
        density: number(value, "density").unwrap_or(1.0) as f32,
        feather: number(value, "feather").unwrap_or(0.0) as f32,
    })
}

fn effects_to_json(effects: &Effects) -> Value {
    serde_json::json!({
        "enabled": effects.enabled,
        "items": serde_json::to_value(&effects.items).unwrap_or(Value::Null),
    })
}

fn effects_from_json(value: &Value) -> Option<Effects> {
    let items: Vec<Effect> = serde_json::from_value(value.get("items")?.clone()).ok()?;
    let mut effects = Effects::default();
    effects.enabled = value.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    effects.items = items;
    Some(effects)
}

/// Map PhotoCraft's stroke / drop shadow onto C3's layer style subset. Everything C3 cannot
/// express is preserved in `pc.effects`; one warning states that the style is only complete in
/// PhotoCraft when a visible property was lost.
fn style_for_layer(layer: &Layer, warnings: &mut Vec<String>) -> (Value, Option<Value>) {
    if layer.effects.items.is_empty() {
        return (serde_json::json!({}), None);
    }
    let mut style = serde_json::json!({});
    let mut mapped = 0usize;
    let mut lossy = false;
    let mut stroke_seen = false;
    let mut shadow_seen = false;
    if layer.effects.enabled {
        for effect in &layer.effects.items {
            match effect {
                Effect::Stroke(stroke) if stroke.common.enabled => {
                    if stroke_seen {
                        lossy = true;
                        continue;
                    }
                    stroke_seen = true;
                    if let FxPaint::Color(color) = &stroke.paint {
                        let blend = blend_text(stroke.common.blend);
                        if stroke.common.blend != BlendMode::Normal && blend == "normal" {
                            warnings.push(format!(
                                "{}: 描边混合模式 {:?} 在 C3 中没有对应，导出为 Normal",
                                layer.name, stroke.common.blend
                            ));
                            lossy = true;
                        }
                        if stroke.overprint {
                            lossy = true;
                        }
                        let position = match stroke.position {
                            StrokePosition::Outside => "outside",
                            StrokePosition::Inside => "inside",
                            StrokePosition::Center => "center",
                        };
                        style["stroke"] = serde_json::json!({
                            "enabled": true,
                            "color": color_hex(color),
                            "size": stroke.size,
                            "position": position,
                            "blendMode": blend,
                            "opacity": stroke.common.opacity,
                        });
                        mapped += 1;
                    } else {
                        lossy = true;
                    }
                }
                Effect::DropShadow(shadow) if shadow.common.enabled => {
                    if shadow_seen {
                        lossy = true;
                        continue;
                    }
                    shadow_seen = true;
                    let blend = blend_text(shadow.common.blend);
                    if shadow.common.blend != BlendMode::Multiply && shadow.common.blend != BlendMode::Normal && blend == "normal" {
                        warnings.push(format!(
                            "{}: 投影混合模式 {:?} 在 C3 中没有对应，导出为 Normal",
                            layer.name, shadow.common.blend
                        ));
                        lossy = true;
                    }
                    if shadow.use_global_light
                        || shadow.noise > 0.0
                        || shadow.knocks_out
                        || !shadow.anti_alias
                        || !matches!(shadow.contour, Contour::Linear)
                    {
                        lossy = true;
                    }
                    style["shadow"] = serde_json::json!({
                        "enabled": true,
                        "color": color_hex(&shadow.color),
                        "opacity": shadow.common.opacity,
                        "angle": shadow.angle,
                        "distance": shadow.distance,
                        "hardness": shadow.spread.clamp(0.0, 1.0),
                        "size": shadow.size,
                        "blendMode": blend,
                    });
                    mapped += 1;
                }
                effect if effect.enabled() => lossy = true,
                _ => {}
            }
        }
    }
    let need_pc = lossy || mapped < layer.effects.items.len() || !layer.effects.enabled;
    if lossy {
        warnings.push(format!(
            "{}: 图层样式包含 SSSP 无法完整表达的属性，完整样式保存在 PhotoCraft 扩展中（C3 只显示可映射的描边/投影子集）",
            layer.name
        ));
    }
    let pc = need_pc.then(|| effects_to_json(&layer.effects));
    (style, pc)
}

/// Read C3's style subset. `pc.effects` is the base when present (it keeps InnerShadow, glows,
/// overlays etc.), then enabled C3 stroke / shadow replace their mapped counterparts.
fn effects_from_layer_json(layer_name: &str, layer_json: &Value, warnings: &mut Vec<String>) -> Effects {
    let mut effects = layer_json
        .get("pc")
        .and_then(|pc| pc.get("effects"))
        .and_then(effects_from_json)
        .unwrap_or_default();
    effects.enabled = layer_json
        .get("pc")
        .and_then(|pc| pc.get("effects"))
        .map(|_| effects.enabled)
        .unwrap_or(true);
    let Some(style) = layer_json.get("style").filter(|value| value.is_object()) else {
        return effects;
    };
    if let Some(stroke) = style.get("stroke").filter(|value| value.is_object()) {
        if boolean(stroke, "enabled", false) {
            let color_text = text(stroke, "color").unwrap_or("#788000");
            let color = parse_color_hex(color_text).unwrap_or_else(|| {
                warnings.push(format!("{layer_name}: 描边颜色 {color_text} 无法解析，使用黑色"));
                Color::BLACK
            });
            let blend_name = text(stroke, "blendMode").unwrap_or("normal");
            if !blend_name_known(blend_name) {
                warnings.push(format!(
                    "{layer_name}: 描边混合模式 {blend_name} 在 PhotoCraft 中没有对应，按 Normal 导入"
                ));
            }
            let position = match text(stroke, "position").unwrap_or("outside") {
                "inside" => StrokePosition::Inside,
                "center" => StrokePosition::Center,
                "outside" => StrokePosition::Outside,
                other => {
                    warnings.push(format!("{layer_name}: 描边位置 {other} 无法识别，按 Outside 导入"));
                    StrokePosition::Outside
                }
            };
            let opacity = number(stroke, "opacity").unwrap_or(1.0) as f32;
            let size = number(stroke, "size").unwrap_or(25.0) as f32;
            // `pc.effects` may carry a richer stroke (gradient/pattern paint, overprint, duplicate
            // strokes). Only a colour stroke becomes a C3 style, so update that one in place and
            // leave every property C3 cannot carry intact; otherwise add the C3 stroke.
            let existing = effects.items.iter().position(|effect| match effect {
                Effect::Stroke(stroke) => stroke.common.enabled && matches!(stroke.paint, FxPaint::Color(_)),
                _ => false,
            }).or_else(|| effects.items.iter().position(|effect| match effect {
                Effect::Stroke(stroke) => matches!(stroke.paint, FxPaint::Color(_)),
                _ => false,
            }));
            if let Some(index) = existing {
                let Effect::Stroke(stroke) = &mut effects.items[index] else { unreachable!() };
                stroke.common.enabled = true;
                stroke.common.blend = blend_mode(Some(blend_name));
                stroke.common.opacity = opacity;
                stroke.size = size;
                stroke.position = position;
                stroke.paint = FxPaint::Color(color);
            } else {
                effects.items.push(Effect::Stroke(StrokeFx {
                    common: FxCommon {
                        enabled: true,
                        blend: blend_mode(Some(blend_name)),
                        opacity,
                    },
                    size,
                    position,
                    paint: FxPaint::Color(color),
                    overprint: false,
                }));
            }
        }
    }
    if let Some(shadow) = style.get("shadow").filter(|value| value.is_object()) {
        if boolean(shadow, "enabled", false) {
            let color_text = text(shadow, "color").unwrap_or("#000000");
            let color = parse_color_hex(color_text).unwrap_or_else(|| {
                warnings.push(format!("{layer_name}: 投影颜色 {color_text} 无法解析，使用黑色"));
                Color::BLACK
            });
            let blend_name = text(shadow, "blendMode").unwrap_or("multiply");
            if !blend_name_known(blend_name) {
                warnings.push(format!(
                    "{layer_name}: 投影混合模式 {blend_name} 在 PhotoCraft 中没有对应，按 Multiply 导入"
                ));
            }
            let opacity = number(shadow, "opacity").unwrap_or(0.35) as f32;
            let angle = number(shadow, "angle").unwrap_or(120.0) as f32;
            let distance = number(shadow, "distance").unwrap_or(16.0) as f32;
            let spread = number(shadow, "hardness").unwrap_or(0.0) as f32;
            let size = number(shadow, "size").unwrap_or(24.0) as f32;
            // Like the stroke: update the shadow `pc.effects` kept (noise, knockout, custom
            // contour, global light…) rather than replacing it with C3's subset.
            let existing = effects.items.iter().position(|effect| matches!(effect, Effect::DropShadow(shadow) if shadow.common.enabled))
                .or_else(|| effects.items.iter().position(|effect| matches!(effect, Effect::DropShadow(_))));
            if let Some(index) = existing {
                let Effect::DropShadow(shadow) = &mut effects.items[index] else { unreachable!() };
                shadow.common.enabled = true;
                shadow.common.blend = blend_mode(Some(blend_name));
                shadow.common.opacity = opacity;
                shadow.color = color;
                shadow.angle = angle;
                shadow.distance = distance;
                shadow.spread = spread;
                shadow.size = size;
            } else {
                effects.items.push(Effect::DropShadow(Shadow {
                    common: FxCommon {
                        enabled: true,
                        blend: blend_mode(Some(blend_name)),
                        opacity,
                    },
                    color,
                    angle,
                    use_global_light: false,
                    distance,
                    spread,
                    size,
                    contour: Contour::Linear,
                    anti_alias: true,
                    noise: 0.0,
                    knocks_out: false,
                }));
            }
        }
    }
    if style.get("blur").filter(|value| value.is_object()).is_some_and(|blur| boolean(blur, "enabled", false)) {
        warnings.push(format!("{layer_name}: C3 图层模糊在 PhotoCraft 中没有对应，导入后不生效"));
    }
    effects
}

/// The properties every imported layer shares (visibility, blending, opacity, locks) and the C3
/// adjustment stack recorded on adjustment layers.
fn finish_layer(mut layer: Layer, layer_json: &Value, warnings: &mut Vec<String>) -> Layer {
    layer.visible = boolean(layer_json, "visible", true);
    let blend_name = text(layer_json, "blendMode");
    if let Some(name) = blend_name {
        if !blend_name_known(name) {
            warnings.push(format!(
                "{}: 混合模式 {name} 在 PhotoCraft 中没有对应，按 Normal 导入",
                layer.name
            ));
        }
    }
    layer.blend = blend_mode(blend_name);
    layer.opacity = number(layer_json, "opacity").unwrap_or(1.0) as f32;
    layer.clipped = boolean(layer_json, "clipsToLayerBelow", false);
    if let Some(hex) = text(layer_json, "colorHex") {
        if let Some(label) = label_from_hex(hex) {
            layer.label = label;
        }
    }
    if let Some(locks) = layer_json.get("pc").and_then(|pc| pc.get("locks")).filter(|value| value.is_object()) {
        layer.locks = locks_from_json(locks);
    } else if boolean(layer_json, "locked", false) {
        layer.locks = Locks { all: true, ..Default::default() };
    }
    if boolean(layer_json, "isSolidBackground", false) {
        layer.locks.transparency = true;
        layer.locks.position = true;
    }
    layer.effects = effects_from_layer_json(&layer.name, layer_json, warnings);
    if matches!(layer.content, LayerContent::Adjustment(_)) {
        record_stack(&mut layer, layer_json);
    }
    layer
}

#[derive(Clone)]
struct C3Group {
    id: String,
    name: String,
    members: Vec<String>,
    color_hex: Option<String>,
    opacity: f32,
    visible: bool,
    blend: Option<String>,
    parent: Option<String>,
    insertion: Option<usize>,
    pc_group: Option<Value>,
}

fn read_c3_groups(root: &Value) -> Vec<C3Group> {
    let Some(items) = root.get("groups").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|group| {
            let id = text(group, "id")?.to_string();
            let members = group
                .get("memberLayerIDs")
                .and_then(Value::as_array)
                .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            Some(C3Group {
                id,
                name: text(group, "name").unwrap_or("Group").to_string(),
                members,
                color_hex: text(group, "colorHex").map(str::to_string),
                opacity: number(group, "opacity").unwrap_or(1.0) as f32,
                visible: boolean(group, "visible", true),
                blend: text(group, "blendMode").map(str::to_string),
                parent: text(group, "parentID").map(str::to_string),
                insertion: number(group, "insertionIndex").map(|value| value.max(0.0) as usize),
                pc_group: group.get("pc").and_then(|pc| pc.get("group")).cloned(),
            })
        })
        .collect()
}

/// Rebuild nested PhotoCraft groups from C3's flat layer list and `groups` metadata.
/// `flat` is bottom-to-top; `layerOrder` already put it in that order.
fn assemble_groups(
    flat: Vec<(String, Layer)>,
    root: &Value,
    warnings: &mut Vec<String>,
) -> Vec<Layer> {
    let groups = read_c3_groups(root);
    if groups.is_empty() {
        return flat.into_iter().map(|(_, layer)| layer).collect();
    }
    let index: HashMap<String, usize> = groups.iter().enumerate().map(|(i, group)| (group.id.clone(), i)).collect();
    let parent_of: Vec<Option<usize>> = groups
        .iter()
        .map(|group| group.parent.as_ref().and_then(|parent| index.get(parent).copied()))
        .collect();
    let depth = |mut i: usize| -> usize {
        let mut depth = 0;
        while let Some(parent) = parent_of[i] {
            if parent == i || depth > groups.len() {
                break;
            }
            i = parent;
            depth += 1;
        }
        depth
    };
    let mut owner: HashMap<String, usize> = HashMap::new();
    for (layer_index_pos, (layer_id, _)) in flat.iter().enumerate() {
        let _ = layer_index_pos;
        let mut best: Option<(usize, usize)> = None;
        for (group_index, group) in groups.iter().enumerate() {
            if group.members.iter().any(|member| member == layer_id) {
                let candidate_depth = depth(group_index);
                if best.is_none_or(|(_, best_depth)| candidate_depth > best_depth) {
                    best = Some((group_index, candidate_depth));
                }
            }
        }
        if let Some((group_index, _)) = best {
            owner.insert(layer_id.clone(), group_index);
        }
    }
    let mut children_groups: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    for (group_index, parent) in parent_of.iter().enumerate() {
        let parent = parent.filter(|parent| *parent != group_index);
        children_groups.entry(parent).or_default().push(group_index);
    }
    let positions: HashMap<String, usize> = flat.iter().enumerate().map(|(position, (id, _))| (id.clone(), position)).collect();
    let flat_len = flat.len();
    let mut pool: HashMap<String, Layer> = flat.into_iter().collect();
    let mut visiting: Vec<usize> = Vec::new();

    fn build_group(
        group_index: usize,
        groups: &[C3Group],
        parent_of: &[Option<usize>],
        children_groups: &HashMap<Option<usize>, Vec<usize>>,
        owner: &HashMap<String, usize>,
        pool: &mut HashMap<String, Layer>,
        positions: &HashMap<String, usize>,
        flat_len: usize,
        visiting: &mut Vec<usize>,
        warnings: &mut Vec<String>,
    ) -> Option<(i64, Layer)> {
        if visiting.contains(&group_index) {
            warnings.push(format!("{}: 组嵌套出现循环，已忽略这一层组", groups[group_index].name));
            return None;
        }
        visiting.push(group_index);
        let meta = &groups[group_index];
        let mut items: Vec<(i64, Layer)> = Vec::new();
        for member in &meta.members {
            if owner.get(member) != Some(&group_index) {
                continue;
            }
            if let (Some(layer), Some(position)) = (pool.remove(member), positions.get(member)) {
                items.push((*position as i64, layer));
            }
        }
        if let Some(child_groups) = children_groups.get(&Some(group_index)) {
            for child_index in child_groups {
                if parent_of[*child_index] != Some(group_index) {
                    continue;
                }
                if let Some((key, child)) = build_group(
                    *child_index,
                    groups,
                    parent_of,
                    children_groups,
                    owner,
                    pool,
                    positions,
                    flat_len,
                    visiting,
                    warnings,
                ) {
                    items.push((key, child));
                }
            }
        }
        visiting.pop();
        items.sort_by_key(|(key, _)| *key);
        let key = items
            .first()
            .map(|(key, _)| *key)
            .unwrap_or_else(|| flat_len as i64 - meta.insertion.unwrap_or(flat_len) as i64);
        let children: Vec<Layer> = items.into_iter().map(|(_, layer)| layer).collect();
        let mut layer = Layer::group(meta.name.clone(), children);
        layer.visible = meta.visible;
        layer.opacity = meta.opacity;
        layer.blend = blend_mode(meta.blend.as_deref());
        if let Some(hex) = &meta.color_hex {
            if let Some(label) = label_from_hex(hex) {
                layer.label = label;
            }
        }
        if let Some(extra) = &meta.pc_group {
            layer.clipped = boolean(extra, "clipped", false);
            if let Some(locks) = extra.get("locks") {
                layer.locks = locks_from_json(locks);
            }
            if let Some(effects) = extra.get("effects").and_then(effects_from_json) {
                layer.effects = effects;
            }
        }
        Some((key, layer))
    }

    let mut top: Vec<(i64, Layer)> = Vec::new();
    for (layer_id, position) in &positions {
        if !owner.contains_key(layer_id) {
            if let Some(layer) = pool.remove(layer_id) {
                top.push((*position as i64, layer));
            }
        }
    }
    if let Some(root_groups) = children_groups.get(&None) {
        for group_index in root_groups {
            if parent_of[*group_index].is_some() {
                continue;
            }
            if let Some(item) = build_group(
                *group_index,
                &groups,
                &parent_of,
                &children_groups,
                &owner,
                &mut pool,
                &positions,
                flat_len,
                &mut visiting,
                warnings,
            ) {
                top.push(item);
            }
        }
    }
    top.sort_by_key(|(key, _)| *key);
    top.into_iter().map(|(_, layer)| layer).collect()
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
    let mut flat: Vec<(String, Layer)> = Vec::new();
    for layer in layers.into_iter().rev() {
        let layer_name = text(layer, "name").unwrap_or("Layer").to_string();
        let layer_id = text(layer, "id").unwrap_or("").to_string();
        let content = match text(layer, "type").unwrap_or("raster") {
            "adjustment" => adjustment_layer(layer, &mut warnings),
            _ => LayerContent::Raster(json_raster_surface(layer, width, height)?),
        };
        let mut finished = finish_layer(Layer::new(layer_name, content), layer, &mut warnings);
        restore_pc_fields(&mut finished, layer, width, height, &mut warnings);
        restore_pc_content(&mut finished, layer, width, height);
        flat.push((layer_id, finished));
    }
    document.layers = assemble_groups(flat, &root, &mut warnings);
    document.icc_profile = sssp_color_profile(&root);
    Ok(ImportResult { document, warnings, source_read_only: true, preview_only: false })
}

/// The RGB ICC profile stored in the `pcColorProfile` metadata key (base64 ICC) by PhotoCraft's
/// own saves; `None` when the key is absent, undecodable or not an RGB profile.
fn sssp_color_profile(metadata: &Value) -> Option<std::sync::Arc<Vec<u8>>> {
    let encoded = metadata.get("pcColorProfile")?.as_str()?;
    let bytes = photocraft_sssp::base64_decode(encoded).ok()?;
    let profile = photocraft_cms::Profile::parse(&bytes).ok()?;
    (profile.color_space == photocraft_cms::ColorSpace::Rgb).then(|| std::sync::Arc::new(bytes))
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

    let inline = project.inline_resources().unwrap_or_else(|_| project.metadata.clone());
    let stored_layers = inline["layers"].as_array().cloned().unwrap_or_default();
    let mut flat: Vec<(String, Layer)> = Vec::new();
    // C3 lists layers top to bottom; a document stores them bottom to top.
    for layer in stored_layers.iter().rev() {
        let name = text(layer, "name").unwrap_or("Layer").to_string();
        let layer_id = text(layer, "id").unwrap_or("").to_string();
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
        let mut finished = finish_layer(Layer::new(name, content), layer, &mut warnings);
        restore_pc_fields(&mut finished, layer, width, height, &mut warnings);
        restore_pc_content(&mut finished, layer, width, height);
        flat.push((layer_id, finished));
    }
    document.layers = assemble_groups(flat, &inline, &mut warnings);
    document.icc_profile = sssp_color_profile(&inline);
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
        BlendMode::PassThrough => "normal",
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
        .or_else(|| gradient_map_json(adjustment))
        .or_else(|| hue_saturation_json(adjustment))
        .or_else(|| levels_json(adjustment))
        .or_else(|| color_balance_json(adjustment))
        .or_else(|| photo_filter_json(adjustment))
        .or_else(|| posterize_json(adjustment))
        .or_else(|| color_lookup_json(adjustment))
        .or_else(|| cmyk_screen_json(adjustment))
        .or_else(|| line_art_json(adjustment))
        .or_else(|| chromatic_aberration_json(adjustment))
        .or_else(|| details_json(adjustment))
        .or_else(|| curves_json(adjustment))
}

fn hex_text(color: [f32; 3]) -> String {
    format!(
        "#{:02X}{:02X}{:02X}",
        (color[0] * 255.0).round().clamp(0.0, 255.0) as u8,
        (color[1] * 255.0).round().clamp(0.0, 255.0) as u8,
        (color[2] * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

/// Gradient-map stops as C3 stores them. Existing stops keep their `id`, `midpoint` and
/// `opacity` when a recorded C3 stack is refreshed (matched by position, then by index), so a
/// C3-authored stop never loses its handles to an export.
fn gradient_stops_json(stops: &[(f32, [f32; 3])], original: Option<&[Value]>) -> Vec<Value> {
    let original = original.unwrap_or_default();
    let mut used = vec![false; original.len()];
    stops
        .iter()
        .enumerate()
        .map(|(index, (position, color))| {
            let by_position = original.iter().enumerate().find_map(|(i, stop)| {
                let at = number(stop, "position")?;
                ((at - *position as f64).abs() < 1e-4 && !used[i]).then_some(i)
            });
            let matched = by_position.or_else(|| (index < original.len() && !used[index]).then_some(index));
            if let Some(i) = matched {
                used[i] = true;
                let mut stop = original[i].as_object().cloned().unwrap_or_default();
                stop.insert("position".into(), Value::from(*position));
                stop.insert("color".into(), Value::String(hex_text(*color)));
                Value::Object(stop)
            } else {
                serde_json::json!({
                    "id": format!("pc-stop-{index}"),
                    "position": position,
                    "midpoint": 0.5,
                    "opacity": 1.0,
                    "color": hex_text(*color),
                })
            }
        })
        .collect()
}

fn gradient_map_json(adjustment: &Adjustment) -> Option<Value> {
    let Adjustment::GradientMap { stops, reverse, .. } = adjustment else { return None };
    if stops.len() < 2 {
        return None;
    }
    Some(serde_json::json!({
        "kind": "gradientMap",
        "payload": {
            "mode": "gradientMap",
            "gradientMap": {
                // C3 defaults are intensity 65 / preserveLuminosity 55; write the neutral values
                // explicitly so the look matches the 100% gradient PhotoCraft shows.
                "intensity": 100.0, "tonalBias": 0.0, "preserveLuminosity": 0.0,
                "reverse": reverse, "blendMode": "normal", "mixMode": "standard",
                "stops": gradient_stops_json(stops, None),
            },
        },
        "enabledKinds": ["gradientMap"],
        "strengths": {},
        "processingOrder": ["gradientMap"],
    }))
}

fn hue_saturation_json(adjustment: &Adjustment) -> Option<Value> {
    let Adjustment::HueSaturation { hue, saturation, lightness, colorize, .. } = adjustment else {
        return None;
    };
    Some(serde_json::json!({
        "kind": "psHueSaturation",
        "payload": {
            "mode": "psHueSaturation",
            "psHueSaturation": {
                "range": "master", "hue": hue, "saturation": saturation,
                "lightness": lightness, "tolerance": 0.0, "colorize": colorize,
            },
        },
        "enabledKinds": ["psHueSaturation"],
        "strengths": {},
        "processingOrder": ["psHueSaturation"],
    }))
}

/// Whether Levels has more than the RGB master channel (which is all C3's one-channel record
/// can carry).
fn levels_is_master_only(adjustment: &Adjustment) -> bool {
    use photocraft_doc::adjust::{LevelsChannel, ToneSpace};
    let Adjustment::Levels { per_channel, space, black, .. } = adjustment else { return false };
    *space == ToneSpace::Rgb
        && *black == LevelsChannel::default()
        && per_channel.iter().all(|channel| *channel == LevelsChannel::default())
}

fn levels_json(adjustment: &Adjustment) -> Option<Value> {
    if !levels_is_master_only(adjustment) {
        return None;
    }
    let Adjustment::Levels { master, .. } = adjustment else { return None };
    Some(serde_json::json!({
        "kind": "levels",
        "payload": {
            "mode": "levels",
            "levels": {
                "channel": "rgb",
                "inputBlack": master.in_black * 255.0,
                "inputWhite": master.in_white * 255.0,
                "inputGamma": master.gamma,
                "outputBlack": master.out_black * 255.0,
                "outputWhite": master.out_white * 255.0,
            },
        },
        "enabledKinds": ["levels"],
        "strengths": {},
        "processingOrder": ["levels"],
    }))
}

fn color_balance_zone_json(zone: [f32; 3]) -> Value {
    serde_json::json!({ "cyanRed": zone[0], "magentaGreen": zone[1], "yellowBlue": zone[2] })
}

fn color_balance_json(adjustment: &Adjustment) -> Option<Value> {
    let Adjustment::ColorBalance { shadows, midtones, highlights, preserve_luminosity } = adjustment else {
        return None;
    };
    Some(serde_json::json!({
        "kind": "psColorBalance",
        "payload": {
            "mode": "psColorBalance",
            "psColorBalance": {
                "tone": "midtones", "preserveLuminosity": preserve_luminosity, "tolerance": 0.0,
                "shadows": color_balance_zone_json(*shadows),
                "midtones": color_balance_zone_json(*midtones),
                "highlights": color_balance_zone_json(*highlights),
            },
        },
        "enabledKinds": ["psColorBalance"],
        "strengths": {},
        "processingOrder": ["psColorBalance"],
    }))
}

fn photo_filter_json(adjustment: &Adjustment) -> Option<Value> {
    let Adjustment::PhotoFilter { color, density, preserve_luminosity } = adjustment else { return None };
    Some(serde_json::json!({
        "kind": "photoFilter",
        "payload": {
            "mode": "photoFilter",
            "photoFilter": {
                "color": hex_text(*color),
                // PhotoCraft keeps 0..=1, C3's field is a 0..=100 percentage.
                "density": density * 100.0,
                "preserveLuminosity": preserve_luminosity,
            },
        },
        "enabledKinds": ["photoFilter"],
        "strengths": {},
        "processingOrder": ["photoFilter"],
    }))
}

fn posterize_json(adjustment: &Adjustment) -> Option<Value> {
    let Adjustment::Posterize { levels } = adjustment else { return None };
    Some(serde_json::json!({
        "kind": "posterize",
        "payload": { "mode": "posterize", "posterize": { "levels": levels } },
        "enabledKinds": ["posterize"],
        "strengths": {},
        "processingOrder": ["posterize"],
    }))
}

fn color_lookup_json(adjustment: &Adjustment) -> Option<Value> {
    let Adjustment::ColorLookup { name, lut, size, .. } = adjustment else { return None };
    let lut = lut.as_deref()?;
    if photocraft_doc::adjust::lut3d_len(*size) != Some(lut.len()) {
        return None;
    }
    let values: Vec<Value> = lut.iter().map(|value| Value::from(*value)).collect();
    Some(serde_json::json!({
        "kind": "lut",
        "payload": {
            "mode": "lut",
            "lut": { "fileName": name, "dimension": size, "values": values },
        },
        "enabledKinds": ["lut"],
        "strengths": {},
        "processingOrder": ["lut"],
    }))
}

/// The `pc` envelope keeping data C3's layer schema cannot hold. Other layer properties join
/// it in later stages of the SSSP fidelity plan; merging here keeps existing keys intact.
fn attach_pc_adjustment(json: &mut Value, adjustment: &Adjustment) {
    if !json.get("pc").is_some_and(Value::is_object) {
        json["pc"] = serde_json::json!({ "version": 1 });
    }
    json["pc"]["adjustment"] = serde_json::to_value(adjustment).unwrap_or(Value::Null);
}

/// A legal C3 kind that is switched off, used when a C3 payload cannot represent the
/// adjustment at all. `enabledKinds` stays empty so C3 decodes the layer and renders nothing.
fn inert_stack_json(adjustment: &Adjustment) -> Value {
    let kind = match adjustment {
        Adjustment::Curves { .. } | Adjustment::BlackWhite { .. } | Adjustment::ChannelMixer { .. } | Adjustment::Invert => "curves",
        Adjustment::GradientMap { .. } => "gradientMap",
        Adjustment::Levels { .. } => "levels",
        Adjustment::HueSaturation { .. } | Adjustment::SelectiveColor { .. } => "psHueSaturation",
        Adjustment::ColorBalance { .. } => "psColorBalance",
        Adjustment::PhotoFilter { .. } => "photoFilter",
        Adjustment::Posterize { .. } | Adjustment::Threshold { .. } => "posterize",
        Adjustment::ColorLookup { .. } => "lut",
        Adjustment::Halftone { .. } => "halftone",
        _ => "colorAdjust",
    };
    serde_json::json!({
        "kind": kind, "payload": {}, "enabledKinds": [],
        "strengths": {}, "processingOrder": [],
    })
}

/// Copy the fields this build manages from a freshly built payload into a recorded C3 object,
/// leaving every other field C3 kept there untouched.
fn merge_fields(target: &mut Value, source: &Value, fields: &[&str]) {
    if !target.is_object() {
        *target = serde_json::json!({});
    }
    for field in fields {
        if let Some(value) = source.get(*field) {
            target[*field] = value.clone();
        }
    }
}

/// A curve as C3 stores it: sorted integer `{x, y}` pairs in 0..255, one point per x, at most
/// eight points (C3's `DrawingCurveCore.normalized` keeps only the first eight and clamps the
/// ends). Longer curves are sampled evenly across the curve so both endpoints survive; the bool
/// reports that sampling happened.
fn c3_curve_points(points: &[photocraft_doc::adjust::CurvePoint]) -> (Vec<Value>, bool) {
    let mut merged: Vec<(i64, i64)> = points
        .iter()
        .filter(|point| point.input.is_finite() && point.output.is_finite())
        .map(|point| {
            (
                (point.input.clamp(0.0, 1.0) as f64 * 255.0).round() as i64,
                (point.output.clamp(0.0, 1.0) as f64 * 255.0).round() as i64,
            )
        })
        .collect();
    merged.sort_by_key(|point| point.0);
    let mut unique: Vec<(i64, i64)> = Vec::with_capacity(merged.len());
    for point in merged {
        match unique.last_mut() {
            Some(last) if last.0 == point.0 => *last = point,
            _ => unique.push(point),
        }
    }
    if unique.is_empty() {
        return (
            vec![serde_json::json!({ "x": 0, "y": 0 }), serde_json::json!({ "x": 255, "y": 255 })],
            false,
        );
    }
    if unique.len() == 1 {
        let (x, y) = unique[0];
        let mut padded = Vec::with_capacity(3);
        if x > 0 {
            padded.push((0, y));
        }
        padded.push((x, y));
        if x < 255 {
            padded.push((255, y));
        }
        unique = padded;
    }
    let mut sampled = false;
    if unique.len() > 8 {
        let last = unique.len() - 1;
        unique = (0..8).map(|index| unique[index * last / 7]).collect();
        sampled = true;
    }
    (
        unique
            .into_iter()
            .map(|(x, y)| serde_json::json!({ "x": x, "y": y }))
            .collect(),
        sampled,
    )
}

fn curves_downsampled(adjustment: &Adjustment) -> bool {
    let Adjustment::Curves { master, per_channel, .. } = adjustment else { return false };
    std::iter::once(master).chain(per_channel.iter()).any(|points| c3_curve_points(points).1)
}

/// `curves`: C3's tone curves, four control-point lists in 0..255 (`rgb` master plus `r` / `g` /
/// `b`). Only RGB, non-pencil curves map natively; CMYK / Lab or pencil maps have no C3
/// equivalent and go through the PhotoCraft extension instead.
fn curves_json(adjustment: &Adjustment) -> Option<Value> {
    use photocraft_doc::adjust::{is_identity_curve, ToneSpace};
    let Adjustment::Curves { master, per_channel, space, black, pencil } = adjustment else { return None };
    if *space != ToneSpace::Rgb || *pencil || !(black.is_empty() || is_identity_curve(black)) {
        return None;
    }
    let (rgb, _) = c3_curve_points(master);
    let channels: Vec<Value> = per_channel
        .iter()
        .map(|curve| Value::Array(c3_curve_points(curve).0))
        .collect();
    Some(serde_json::json!({
        "kind": "curves",
        "payload": { "curves": {
            "rgb": 0, "r": 0, "g": 0, "b": 0,
            "controlPoints": {
                "rgb": rgb, "r": channels[0], "g": channels[1], "b": channels[2],
            },
        }},
        "enabledKinds": ["curves"],
        "strengths": {},
        "processingOrder": ["curves"],
    }))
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

/// `details` (细节): C3 keeps its five values under `payload.details`, plus PhotoCraft's `emboss`.
fn details_json(adjustment: &Adjustment) -> Option<Value> {
    let Adjustment::Details { sharpness, clarity, dehaze, structure, center, emboss } = adjustment else {
        return None;
    };
    Some(serde_json::json!({
        "kind": "details",
        "payload": {
            "mode": "details",
            "details": {
                "sharpness": sharpness, "clarity": clarity, "dehaze": dehaze,
                "structure": structure, "center": center, "emboss": emboss,
            },
        },
        "enabledKinds": ["details"],
        "strengths": {},
        "processingOrder": ["details"],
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
        // C3 only reads the first eight control points; sample longer curves evenly so both
        // endpoints survive instead of letting C3 drop the tail on its own.
        let mut curve = curve.to_vec();
        if curve.len() > 8 {
            let last = curve.len() - 1;
            curve = (0..8).map(|index| curve[index * last / 7].clone()).collect();
        }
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

/// Copy what this build edits into a recorded C3 stack while keeping C3's own extra fields
/// (`range`, `tolerance`, stop handles, merged kinds) intact.
fn refresh_recorded_stack(recorded: &mut Value, adjustment: &Adjustment) {
    if !recorded.get("payload").is_some_and(Value::is_object) {
        recorded["payload"] = serde_json::json!({});
    }
    if let Some(halftone) = halftone_json(adjustment) {
        // A merged panel's `kind` is only its title; keep it unless it is missing or was the old
        // invalid placeholder.
        let legal_kind = recorded
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(c3_adjustment_kind_legal);
        if !legal_kind {
            recorded["kind"] = Value::String("halftone".into());
        }
        if !recorded["payload"].get("halftone").is_some_and(Value::is_object) {
            recorded["payload"]["halftone"] = serde_json::json!({});
        }
        merge_fields(
            &mut recorded["payload"]["halftone"],
            &halftone["payload"]["halftone"],
            &["frequency", "angle", "density", "contrast", "brightness", "jitter", "shape", "colorMode", "preserveWhite", "white", "black"],
        );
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
            "color": hex_text(*color),
            "intensity": intensity, "sharpness": sharpness, "thickness": thickness,
            "shadowsOpacity": shadows, "midtonesOpacity": midtones, "highlightsOpacity": highlights,
        });
    } else if let Adjustment::GradientMap { stops, reverse, .. } = adjustment {
        if stops.len() < 2 {
            return;
        }
        if !recorded["payload"].get("gradientMap").is_some_and(Value::is_object) {
            recorded["payload"]["gradientMap"] = serde_json::json!({});
        }
        let original = recorded["payload"]["gradientMap"]
            .get("stops")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        recorded["payload"]["gradientMap"]["reverse"] = Value::Bool(*reverse);
        recorded["payload"]["gradientMap"]["stops"] =
            Value::Array(gradient_stops_json(stops, Some(&original)));
    } else if let Adjustment::HueSaturation { .. } = adjustment {
        let refreshed = hue_saturation_json(adjustment).expect("hue/saturation serializer");
        if !recorded["payload"].get("psHueSaturation").is_some_and(Value::is_object) {
            recorded["payload"]["psHueSaturation"] = serde_json::json!({});
        }
        merge_fields(
            &mut recorded["payload"]["psHueSaturation"],
            &refreshed["payload"]["psHueSaturation"],
            &["hue", "saturation", "lightness", "colorize"],
        );
    } else if let Adjustment::Levels { .. } = adjustment {
        if let Some(refreshed) = levels_json(adjustment) {
            if !recorded["payload"].get("levels").is_some_and(Value::is_object) {
                recorded["payload"]["levels"] = serde_json::json!({});
            }
            merge_fields(
                &mut recorded["payload"]["levels"],
                &refreshed["payload"]["levels"],
                &["channel", "inputBlack", "inputWhite", "inputGamma", "outputBlack", "outputWhite"],
            );
        }
    } else if let Adjustment::ColorBalance { .. } = adjustment {
        let refreshed = color_balance_json(adjustment).expect("color balance serializer");
        if !recorded["payload"].get("psColorBalance").is_some_and(Value::is_object) {
            recorded["payload"]["psColorBalance"] = serde_json::json!({});
        }
        merge_fields(
            &mut recorded["payload"]["psColorBalance"],
            &refreshed["payload"]["psColorBalance"],
            &["preserveLuminosity", "shadows", "midtones", "highlights"],
        );
    } else if let Adjustment::PhotoFilter { .. } = adjustment {
        let refreshed = photo_filter_json(adjustment).expect("photo filter serializer");
        if !recorded["payload"].get("photoFilter").is_some_and(Value::is_object) {
            recorded["payload"]["photoFilter"] = serde_json::json!({});
        }
        merge_fields(
            &mut recorded["payload"]["photoFilter"],
            &refreshed["payload"]["photoFilter"],
            &["color", "density", "preserveLuminosity"],
        );
    } else if let Adjustment::Posterize { .. } = adjustment {
        let refreshed = posterize_json(adjustment).expect("posterize serializer");
        if !recorded["payload"].get("posterize").is_some_and(Value::is_object) {
            recorded["payload"]["posterize"] = serde_json::json!({});
        }
        merge_fields(
            &mut recorded["payload"]["posterize"],
            &refreshed["payload"]["posterize"],
            &["levels"],
        );
    } else if let Adjustment::ColorLookup { .. } = adjustment {
        if let Some(refreshed) = color_lookup_json(adjustment) {
            if !recorded["payload"].get("lut").is_some_and(Value::is_object) {
                recorded["payload"]["lut"] = serde_json::json!({});
            }
            merge_fields(
                &mut recorded["payload"]["lut"],
                &refreshed["payload"]["lut"],
                &["fileName", "dimension", "values"],
            );
        }
    } else if let Adjustment::Curves { master, per_channel, .. } = adjustment {
        // Only RGB non-pencil curves share C3's control-point model; other spaces / pencil maps
        // must not overwrite the recorded C3 curve with points that mean something else.
        if curves_json(adjustment).is_some() {
            refresh_curves(recorded, master, per_channel);
        }
    } else if let Some(refreshed) = chromatic_aberration_json(adjustment) {
        recorded["payload"]["chromaticAberration"] = refreshed["payload"]["chromaticAberration"].clone();
    } else if let Adjustment::Details { .. } = adjustment {
        if let Some(refreshed) = details_json(adjustment) {
            if !recorded["payload"].get("details").is_some_and(Value::is_object) {
                recorded["payload"]["details"] = serde_json::json!({});
            }
            merge_fields(
                &mut recorded["payload"]["details"],
                &refreshed["payload"]["details"],
                &["sharpness", "clarity", "dehaze", "structure", "center", "emboss"],
            );
        }
    }
}

/// Warn about (and preserve in `pc`) the parts of an adjustment that C3 cannot evaluate even
/// after its native subset was written.
fn note_adjustment_losses(layer_name: &str, adjustment: &Adjustment, json: &mut Value, warnings: &mut Vec<String>) {
    match adjustment {
        Adjustment::Curves { .. } => {
            if curves_json(adjustment).is_some() {
                if curves_downsampled(adjustment) {
                    warnings.push(format!(
                        "{layer_name}: 曲线超过 8 个控制点，已均匀降采样为 8 点写入 C3；完整曲线保存在 PhotoCraft 扩展中"
                    ));
                    attach_pc_adjustment(json, adjustment);
                }
            } else {
                warnings.push(format!(
                    "{layer_name}: Curves 仅支持 RGB 非铅笔曲线写入 C3；当前层在 C3 中不生效，完整参数保存在 PhotoCraft 扩展中"
                ));
                attach_pc_adjustment(json, adjustment);
            }
        }
        Adjustment::GradientMap { dither: true, .. } => {
            warnings.push(format!(
                "{layer_name}: GradientMap 的抖动选项在 C3 中没有对应，仅保存在 PhotoCraft 扩展中"
            ));
            attach_pc_adjustment(json, adjustment);
        }
        Adjustment::HueSaturation { ranges, .. } if ranges.iter().any(|range| !range.is_neutral()) => {
            warnings.push(format!(
                "{layer_name}: Hue/Saturation 的分色范围在 SSSP 中没有对应，仅保存在 PhotoCraft 扩展中（C3 中只生效主通道）"
            ));
            attach_pc_adjustment(json, adjustment);
        }
        Adjustment::ColorLookup { tetrahedral, dither, source, .. } if *tetrahedral || *dither || source.is_some() => {
            warnings.push(format!(
                "{layer_name}: ColorLookup 的四面体插值/抖动/源文件信息在 C3 中没有对应，仅保存在 PhotoCraft 扩展中"
            ));
            attach_pc_adjustment(json, adjustment);
        }
        Adjustment::Halftone { shape: photocraft_doc::adjust::HalftoneShape::Diamond | photocraft_doc::adjust::HalftoneShape::Cross, .. } => {
            warnings.push(format!(
                "{layer_name}: 网点形状 Diamond/Cross 在 C3 中没有对应，C3 中按圆点显示，完整参数保存在 PhotoCraft 扩展中"
            ));
            attach_pc_adjustment(json, adjustment);
        }
        _ => {}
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

/// Convert one RGBA32F surface to C3 half-float tiles and append them to `tiles`.
fn append_raster_tiles(
    id: &str,
    layer_name: &str,
    surface: &Surface,
    width: u32,
    height: u32,
    tile_size: u32,
    rect: Rect,
    tiles: &mut Vec<photocraft_sssp::Tile>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let samples = surface
        .try_read_region(rect)
        .map_err(|e| invalid(format!("{layer_name}: {e}")))?;
    let mut half = Vec::with_capacity(samples.len() * 2);
    for sample in &samples {
        half.extend_from_slice(&photocraft_codecs::f16::from_f32(*sample).to_bits().to_le_bytes());
    }
    match photocraft_sssp::split_layer(id, width, height, tile_size, &half, id) {
        Ok(mut layer_tiles) => tiles.append(&mut layer_tiles),
        Err(e) => warnings.push(format!("{layer_name}: tiles were left empty ({e})")),
    }
    Ok(())
}

/// Render non-raster content (Fill / Text / Shape / Smart) to a canvas-sized RGBA32F surface.
/// Layer opacity/fill opacity/blend/clip stay on the C3 layer fields, while masks and effects are
/// baked into these pixels (so such layers must not also carry a C3 `style`).
fn render_layer_surface(doc: &Document, layer: &Layer, rect: Rect) -> Option<Surface> {
    let mut render_layer = layer.clone();
    render_layer.visible = true;
    render_layer.opacity = 1.0;
    render_layer.fill_opacity = 1.0;
    render_layer.blend = BlendMode::Normal;
    render_layer.clipped = false;
    let buffer = photocraft_compose::render_layer_in(doc, &render_layer, rect);
    if buffer.rect != rect || buffer.px.len() != rect.width() as usize * rect.height() as usize {
        return None;
    }
    let mut surface = Surface::new(PixelFormat::RGBA32F);
    let width = rect.width() as usize;
    for y in rect.y0..rect.y1 {
        let start = (y - rect.y0) as usize * width;
        let end = start + width;
        let mut samples = Vec::with_capacity(width * 4);
        for px in &buffer.px[start..end] {
            samples.extend_from_slice(px);
        }
        surface
            .try_write_region(Rect { x0: rect.x0, y0: y, x1: rect.x1, y1: y + 1 }, &samples)
            .ok()?;
    }
    Some(surface)
}

/// A JSON descriptor for editable non-raster content kept in `pc.content`.
fn content_descriptor(layer: &Layer) -> Option<Value> {
    match &layer.content {
        LayerContent::Fill(fill) => Some(serde_json::json!({
            "kind": "fill",
            "fill": serde_json::to_value(fill).ok()?,
        })),
        LayerContent::Shape(shape) => Some(serde_json::json!({
            "kind": "shape",
            "path": serde_json::to_value(&shape.path).ok()?,
            "fill": shape.fill.as_ref().and_then(|fill| serde_json::to_value(fill).ok()),
            "stroke": shape.stroke.as_ref().and_then(|stroke| serde_json::to_value(stroke).ok()),
            "componentStyles": serde_json::to_value(&shape.component_styles).ok()?,
            "live": shape.live.as_ref().and_then(|live| serde_json::to_value(live).ok()),
            "componentLive": serde_json::to_value(&shape.component_live).ok()?,
            "density": shape.density,
            "feather": shape.feather,
        })),
        LayerContent::Text(text) => Some(serde_json::json!({
            "kind": "text",
            "text": text.text,
            "fontFamily": text.font_family,
            "sizePt": text.size_pt,
            "color": serde_json::to_value(&text.color).ok()?,
            "transform": format!("{:?}", text.transform),
        })),
        LayerContent::Smart(smart) => Some(serde_json::json!({
            "kind": "smart",
            "filtersEnabled": smart.filters_enabled,
            "filterCount": smart.smart_filters.len(),
        })),
        _ => None,
    }
}

/// Restore fields C3 cannot carry from the `pc` extension envelope. Adjustment data is only
/// trusted while its fingerprint matches the C3 stack (so edits made in C3 win).
fn restore_pc_fields(
    layer: &mut Layer,
    layer_json: &Value,
    width: u32,
    height: u32,
    warnings: &mut Vec<String>,
) {
    let Some(pc) = layer_json.get("pc").filter(|value| value.is_object()) else {
        return;
    };
    // Text / Smart layers are exported with their mask, vector mask, frame stroke and effects
    // baked into the raster tiles and are restored as that raster: restoring those fields too
    // would apply them a second time. Fill / Shape are restored as editable content and re-render
    // from the metadata, so their mask / effects are restored normally.
    let baked_content = matches!(
        pc.get("content").and_then(|content| content.get("kind")).and_then(Value::as_str),
        Some("text" | "smart")
    );
    if let Some(value) = pc.get("fillOpacity").and_then(Value::as_f64) {
        layer.fill_opacity = value as f32;
    }
    if let Some(label) = pc.get("label").and_then(Value::as_str).and_then(label_from_name) {
        layer.label = label;
    }
    if !baked_content {
        if let Some(mask_value) = pc.get("mask") {
            if let Some(mask) = mask_from_json(mask_value, width, height) {
                layer.mask = Some(mask);
            }
        }
        if let Some(value) = pc.get("vectorMask") {
            if let Ok(mask) = serde_json::from_value(value.clone()) {
                layer.vector_mask = Some(mask);
            }
        }
        if let Some(value) = pc.get("frame") {
            if let Ok(frame) = serde_json::from_value::<photocraft_doc::frame::Frame>(value.clone()) {
                layer.frame = Some(Box::new(frame));
            }
        }
    }
    if let Some(value) = pc.get("linkGroup").and_then(Value::as_u64) {
        layer.link_group = Some(value);
    }
    if let Some(value) = pc.get("excludedChannels").and_then(Value::as_u64) {
        layer.excluded_channels = value as u32;
    }
    if let Some(value) = pc.get("blendIf") {
        if let Ok(blend_if) = serde_json::from_value(value.clone()) {
            layer.blend_if = blend_if;
        }
    }
    if let Some(value) = pc.get("advanced") {
        if let Ok(advanced) = serde_json::from_value(value.clone()) {
            layer.advanced = advanced;
        }
    }
    if let Some(value) = pc.get("xmp").and_then(Value::as_str) {
        if !matches!(layer.content, LayerContent::Adjustment(_)) {
            layer.xmp = Some(value.into());
        }
    }
    if let Some(extension) = pc.get("adjustment") {
        let matches = layer_json
            .get("adjustment")
            .map(|stack| adjustment_fingerprint(stack) == pc.get("adjustmentFingerprint").and_then(Value::as_str).unwrap_or(""))
            .unwrap_or(false);
        if matches {
            if let Ok(adjustment) = serde_json::from_value::<Adjustment>(extension.clone()) {
                layer.content = LayerContent::Adjustment(adjustment);
            }
        } else {
            warnings.push(format!(
                "{}: C3 调整参数已被修改，忽略旧的 PhotoCraft 扩展参数",
                layer.name
            ));
        }
    }
}

/// Restore editable Fill / Shape content from `pc.content`; layers whose editable form is not
/// carried there stay comfortable raster pixels (what C3 showed).
fn restore_pc_content(layer: &mut Layer, layer_json: &Value, width: u32, height: u32) {
    let Some(content) = layer_json.get("pc").and_then(|pc| pc.get("content")) else {
        return;
    };
    match text(content, "kind") {
        Some("fill") => {
            if let Some(fill) = content.get("fill").and_then(|value| serde_json::from_value::<photocraft_doc::Fill>(value.clone()).ok()) {
                layer.content = LayerContent::Fill(fill);
            }
        }
        Some("shape") => {
            let path = content
                .get("path")
                .and_then(|value| serde_json::from_value::<photocraft_doc::vector::Path>(value.clone()).ok());
            let Some(path) = path else { return };
            let mut shape = photocraft_doc::vector::ShapeLayer { path, cache: None, ..Default::default() };
            shape.fill = content.get("fill").and_then(|value| serde_json::from_value(value.clone()).ok());
            shape.stroke = content.get("stroke").and_then(|value| serde_json::from_value(value.clone()).ok());
            shape.component_styles = content
                .get("componentStyles")
                .and_then(|value| serde_json::from_value(value.clone()).ok())
                .unwrap_or_default();
            shape.reconcile_component_styles();
            shape.live = content.get("live").and_then(|value| serde_json::from_value(value.clone()).ok());
            shape.component_live = content
                .get("componentLive")
                .and_then(|value| serde_json::from_value(value.clone()).ok())
                .unwrap_or_default();
            shape.density = number(content, "density").unwrap_or(1.0) as f32;
            shape.feather = number(content, "feather").unwrap_or(0.0) as f32;
            // Re-render the vector definition (fill/stroke only). The raster tiles C3 showed
            // already have the layer mask and effects baked in, so reusing those as the cache
            // would make the compositor apply them a second time.
            let bounds = Rect { x0: 0, y0: 0, x1: width as i32, y1: height as i32 };
            shape.cache = Some(photocraft_vector::render_shape(&shape, PixelFormat::RGBA32F, bounds));
            layer.content = LayerContent::Shape(shape);
        }
        _ => {}
    }
}

struct ExportState<'a, 'ctl> {
    doc: &'a Document,
    width: u32,
    height: u32,
    tile_size: u32,
    rect: Rect,
    ctl: &'a photocraft_raster::Interrupt<'ctl>,
    tiles: Vec<photocraft_sssp::Tile>,
    layers: Vec<Value>,
    order: Vec<String>,
    groups: Vec<Value>,
    warnings: Vec<String>,
    next_id: usize,
    next_group_id: usize,
}

impl<'a, 'ctl> ExportState<'a, 'ctl> {
    fn write_leaf(&mut self, layer: &Layer) -> Result<String> {
        self.ctl.check().map_err(|_| IoError::Cancelled)?;
        let index = self.next_id;
        self.next_id += 1;
        let id = format!("pc-{index}");
        let exported_blend = blend_text(layer.blend);
        if layer.blend != BlendMode::Normal && exported_blend == "normal" {
            self.warnings.push(format!(
                "{}: 混合模式 {:?} 在 C3 中没有对应，导出为 Normal",
                layer.name, layer.blend
            ));
        }
        let pixelized = matches!(
            layer.content,
            LayerContent::Fill(_) | LayerContent::Text(_) | LayerContent::Shape(_) | LayerContent::Smart(_)
        );
        // Fill / Shape come back as editable layers, so their effects must also come back from
        // `pc.effects` (their C3 pixels have the effects baked, hence no C3 `style`). Text / Smart
        // stay raster pixels with everything baked; restoring effects on top of those would double them.
        let editable_pixelized = matches!(layer.content, LayerContent::Fill(_) | LayerContent::Shape(_));
        let (style, pc_effects) = if pixelized {
            let effects = (editable_pixelized && (!layer.effects.items.is_empty() || !layer.effects.enabled))
                .then(|| effects_to_json(&layer.effects));
            (serde_json::json!({}), effects)
        } else {
            style_for_layer(layer, &mut self.warnings)
        };
        let mut json = serde_json::json!({
            "id": id,
            "name": layer.name,
            "visible": layer.visible,
            "locked": layer.locks.any(),
            "isSolidBackground": layer.has_background_traits(),
            "opacity": layer.opacity,
            "blendMode": exported_blend,
            "clipsToLayerBelow": layer.clipped,
            "colorHex": label_hex(layer.label),
            "style": style,
        });
        if let Some(effects) = pc_effects {
            pc_object(&mut json).insert("effects".into(), effects);
        }
        if pixelized {
            if let Some(content) = content_descriptor(layer) {
                pc_object(&mut json).insert("content".into(), content);
            }
        }
        if layer.locks != Locks::default() {
            pc_object(&mut json).insert("locks".into(), locks_json(layer.locks));
        }
        if (layer.fill_opacity - 1.0).abs() > f32::EPSILON {
            pc_object(&mut json).insert("fillOpacity".into(), Value::from(layer.fill_opacity));
            self.warnings.push(format!(
                "{}: 填充不透明度在 C3 中没有对应，仅保存在 PhotoCraft 扩展中（C3 中整体外观会略偏浓）",
                layer.name
            ));
        }
        if layer.label != LabelColor::None {
            pc_object(&mut json).insert("label".into(), Value::String(label_name(layer.label).into()));
        }
        if let Some(mask) = &layer.mask {
            pc_object(&mut json).insert("mask".into(), mask_to_json(mask, self.width, self.height));
        }
        if let Some(vector_mask) = &layer.vector_mask {
            if let Ok(value) = serde_json::to_value(vector_mask) {
                pc_object(&mut json).insert("vectorMask".into(), value);
            }
        }
        if let Some(frame) = &layer.frame {
            if let Ok(value) = serde_json::to_value(frame.as_ref()) {
                pc_object(&mut json).insert("frame".into(), value);
            }
            self.warnings.push(format!(
                "{}: Frame 容器属性在 C3 中没有对应，仅保存在 PhotoCraft 扩展中",
                layer.name
            ));
        }
        if layer.link_group.is_some() {
            pc_object(&mut json).insert("linkGroup".into(), Value::from(layer.link_group.unwrap()));
        }
        if layer.excluded_channels != 0 {
            pc_object(&mut json).insert("excludedChannels".into(), Value::from(layer.excluded_channels));
        }
        if layer.blend_if != Default::default() {
            if let Ok(value) = serde_json::to_value(&layer.blend_if) {
                pc_object(&mut json).insert("blendIf".into(), value);
            }
        }
        if layer.advanced != Default::default() {
            if let Ok(value) = serde_json::to_value(&layer.advanced) {
                pc_object(&mut json).insert("advanced".into(), value);
            }
        }
        if !matches!(layer.content, LayerContent::Adjustment(_)) {
            if let Some(xmp) = &layer.xmp {
                pc_object(&mut json).insert("xmp".into(), Value::String(xmp.to_string()));
            }
        }
        if layer.video.is_some() {
            self.warnings.push(format!(
                "{}: 视频图层元数据在 SSSP 中没有对应，不会保存",
                layer.name
            ));
        }
        match &layer.content {
            LayerContent::Raster(surface) => {
                append_raster_tiles(
                    &id,
                    &layer.name,
                    surface,
                    self.width,
                    self.height,
                    self.tile_size,
                    self.rect,
                    &mut self.tiles,
                    &mut self.warnings,
                )?;
                json["type"] = Value::String("raster".into());
                json["imageDataBase64"] = Value::String(String::new());
            }
            LayerContent::Adjustment(adjustment) => {
                json["type"] = Value::String("adjustment".into());
                // A layer that came from C3 carries its whole stack (kind order and the kinds
                // nothing here evaluates): write that back so the merged panel stays merged on
                // C3's side, and only refresh the part this build really shows.
                let mut recorded = recorded_stack(layer);
                if let Some(stack) = recorded.as_mut() {
                    if !sanitize_c3_stack(stack) {
                        recorded = None;
                    }
                }
                if let Some(mut recorded) = recorded {
                    refresh_recorded_stack(&mut recorded, adjustment);
                    json["adjustment"] = recorded;
                    note_adjustment_losses(&layer.name, adjustment, &mut json, &mut self.warnings);
                } else {
                    match new_stack_json(adjustment) {
                        Some(stack) => {
                            json["adjustment"] = stack;
                            note_adjustment_losses(&layer.name, adjustment, &mut json, &mut self.warnings);
                        }
                        None => match adjustment {
                            Adjustment::Unsupported { psd_key, raw } => match serde_json::from_slice::<Value>(raw) {
                                Ok(mut original) => {
                                    if sanitize_c3_stack(&mut original) {
                                        json["adjustment"] = original;
                                    } else {
                                        if psd_key == "unknown" || psd_key.is_empty() || psd_key == "adj?" {
                                            self.warnings.push(format!(
                                                "{}: 这个调整层没有可写入 C3 的参数（旧版本保存时已丢失），在 C3 中不生效，原始记录保存在 PhotoCraft 扩展中",
                                                layer.name
                                            ));
                                        } else {
                                            self.warnings.push(format!(
                                                "{}: 调整 {psd_key} 没有 SSSP 数据，参数仅保存在 PhotoCraft 扩展中（C3 打开时不生效）",
                                                layer.name
                                            ));
                                        }
                                        json["adjustment"] = inert_stack_json(adjustment);
                                        attach_pc_adjustment(&mut json, adjustment);
                                    }
                                }
                                Err(_) => {
                                    if psd_key == "unknown" || psd_key.is_empty() || psd_key == "adj?" {
                                        self.warnings.push(format!(
                                            "{}: 这个调整层没有可写入 C3 的参数（旧版本保存时已丢失），在 C3 中不生效，原始记录保存在 PhotoCraft 扩展中",
                                            layer.name
                                        ));
                                    } else {
                                        self.warnings.push(format!(
                                            "{0}: 调整 {psd_key} 没有 SSSP 数据，参数仅保存在 PhotoCraft 扩展中（C3 打开时不生效）",
                                            layer.name
                                        ));
                                    }
                                    json["adjustment"] = inert_stack_json(adjustment);
                                    attach_pc_adjustment(&mut json, adjustment);
                                }
                            },
                            Adjustment::Curves { .. } => {
                                self.warnings.push(format!(
                                    "{}: Curves 仅支持 RGB 非铅笔曲线写入 C3；当前层在 C3 中不生效，完整参数保存在 PhotoCraft 扩展中",
                                    layer.name
                                ));
                                json["adjustment"] = inert_stack_json(adjustment);
                                attach_pc_adjustment(&mut json, adjustment);
                            }
                            Adjustment::Levels { .. } => {
                                self.warnings.push(format!(
                                    "{}: Levels 仅支持 RGB 主通道写入 C3；当前层含分通道/非 RGB 色阶，在 C3 中不生效，完整参数保存在 PhotoCraft 扩展中",
                                    layer.name
                                ));
                                json["adjustment"] = inert_stack_json(adjustment);
                                attach_pc_adjustment(&mut json, adjustment);
                            }
                            Adjustment::ColorLookup { .. } => {
                                self.warnings.push(format!(
                                    "{}: ColorLookup 没有可写入 C3 的 LUT 表，当前层在 C3 中不生效，完整参数保存在 PhotoCraft 扩展中",
                                    layer.name
                                ));
                                json["adjustment"] = inert_stack_json(adjustment);
                                attach_pc_adjustment(&mut json, adjustment);
                            }
                            _ => {
                                self.warnings.push(format!(
                                    "{}: {} 在 C3 中没有对应效果，参数仅保存在 PhotoCraft 扩展中（C3 打开时不生效）",
                                    layer.name,
                                    adjustment.label()
                                ));
                                json["adjustment"] = inert_stack_json(adjustment);
                                attach_pc_adjustment(&mut json, adjustment);
                            }
                        },
                    }
                }
                if json.pointer("/pc/adjustment").is_some() {
                    let fingerprint = adjustment_fingerprint(&json["adjustment"]);
                    pc_object(&mut json).insert("adjustmentFingerprint".into(), Value::String(fingerprint));
                }
            }
            other => {
                match render_layer_surface(self.doc, layer, self.rect) {
                    Some(surface) => {
                        append_raster_tiles(
                            &id,
                            &layer.name,
                            &surface,
                            self.width,
                            self.height,
                            self.tile_size,
                            self.rect,
                            &mut self.tiles,
                            &mut self.warnings,
                        )?;
                        json["type"] = Value::String(if matches!(other, LayerContent::Shape(_)) { "shape" } else { "raster" }.into());
                        json["imageDataBase64"] = Value::String(String::new());
                        // Shape layers are a first-class SSSP extension (`type: "shape"` with the
                        // vector definition in `pc.content` and baked tiles for C3's raster
                        // fallback); no lossy-conversion warning is needed.
                        if !matches!(other, LayerContent::Shape(_)) {
                            let detail = match other {
                                LayerContent::Text(_) => "不能再编辑文字",
                                LayerContent::Fill(_) => "可编辑填充数据保存在 PhotoCraft 扩展中",
                                LayerContent::Smart(_) => "嵌入对象数据不随 SSSP 保存，不能再编辑",
                                _ => "不能再编辑",
                            };
                            self.warnings.push(format!(
                                "{}: {} 层在 SSSP 中以像素保存（C3 可显示，{}）",
                                layer.name,
                                other.kind_name(),
                                detail
                            ));
                        }
                    }
                    None => {
                        json["type"] = Value::String("raster".into());
                        json["imageDataBase64"] = Value::String(String::new());
                        self.warnings.push(format!(
                            "{}: {} 层无法在 SSSP 中像素化（画布过大或渲染失败），导出为空像素层",
                            layer.name,
                            other.kind_name()
                        ));
                    }
                }
            }
        }
        self.order.push(id.clone());
        self.layers.push(json);
        Ok(id)
    }

    fn write_group(&mut self, layer: &Layer, group: &photocraft_doc::Group, parent: Option<&str>) -> Result<()> {
        self.ctl.check().map_err(|_| IoError::Cancelled)?;
        let group_index = self.next_group_id;
        self.next_group_id += 1;
        let group_id = format!("pcg-{group_index}");
        let insertion_index = self.order.len();
        let mut direct_members = Vec::new();
        for child in group.children.iter().rev() {
            match &child.content {
                LayerContent::Group(child_group) => {
                    self.write_group(child, child_group, Some(&group_id))?;
                }
                _ => {
                    let child_id = self.write_leaf(child)?;
                    direct_members.push(Value::String(child_id));
                }
            }
        }
        let exported_blend = blend_text(layer.blend);
        if !matches!(layer.blend, BlendMode::PassThrough | BlendMode::Normal) && exported_blend == "normal" {
            self.warnings.push(format!(
                "{}: 组混合模式 {:?} 在 C3 中没有对应，导出为 Normal",
                layer.name, layer.blend
            ));
        }
        let mut record = serde_json::json!({
            "id": group_id,
            "name": layer.name,
            "memberLayerIDs": direct_members,
            "colorHex": label_hex(layer.label),
            "opacity": layer.opacity,
            "visible": layer.visible,
            "blendMode": exported_blend,
            "parentID": parent,
            "insertionIndex": insertion_index,
        });
        let mut extras = serde_json::Map::new();
        if layer.clipped {
            extras.insert("clipped".into(), Value::Bool(true));
        }
        if layer.locks != Locks::default() {
            extras.insert("locks".into(), locks_json(layer.locks));
        }
        if !layer.effects.items.is_empty() || !layer.effects.enabled {
            extras.insert("effects".into(), effects_to_json(&layer.effects));
        }
        if layer.mask.is_some() {
            extras.insert("hasMask".into(), Value::Bool(true));
        }
        if !extras.is_empty() {
            record["pc"] = serde_json::json!({ "version": 1, "group": extras });
        }
        self.groups.push(record);
        Ok(())
    }
}

/// Save a document as an SSSP project C3 can open again.
pub fn export(doc: &Document, ctl: &photocraft_raster::Interrupt) -> Result<ExportResult> {
    let width = doc.size.width;
    let height = doc.size.height;
    let project = photocraft_sssp::Project::new_document(width, height, 256);
    let tile_size = project.tile_size();
    let rect = Rect { x0: 0, y0: 0, x1: width as i32, y1: height as i32 };
    let mut state = ExportState {
        doc,
        width,
        height,
        tile_size,
        rect,
        ctl,
        tiles: Vec::new(),
        layers: Vec::new(),
        order: Vec::new(),
        groups: Vec::new(),
        warnings: Vec::new(),
        next_id: 0,
        next_group_id: 0,
    };
    // A document lists layers bottom to top; C3 stores them top to bottom.
    for layer in doc.layers.iter().rev() {
        match &layer.content {
            LayerContent::Group(group) => state.write_group(layer, group, None)?,
            _ => {
                state.write_leaf(layer)?;
            }
        }
    }
    let ids: Vec<Value> = state.order.iter().cloned().map(Value::String).collect();
    let mut project = project;
    project.metadata["layers"] = Value::Array(state.layers);
    project.metadata["layerOrder"] = Value::Array(ids);
    if !state.groups.is_empty() {
        project.metadata["groups"] = Value::Array(state.groups);
    }
    if let Some(active) = state.order.first() {
        project.metadata["activeLayerID"] = Value::String(active.clone());
    }
    project.metadata["canvasDPI"] = Value::from(doc.resolution_dpi);
    // PhotoCraft extension: the document's colour profile, so a wide-gamut project (Display P3,
    // Adobe RGB, a custom ICC) reopens in the profile it was saved in instead of sRGB.
    if let Some(icc) = &doc.icc_profile {
        project.metadata["pcColorProfile"] = Value::String(photocraft_sssp::base64_encode(icc.as_slice()));
    }
    project.tiles = state.tiles;
    let warnings = state.warnings;
    // Big extension payloads (full-canvas masks, editable content blobs) live in the resource
    // table; C3 expands the placeholders and PhotoCraft inlines them on import.
    if let Ok((stripped, resources)) = photocraft_sssp::extract(&project.metadata, 256 * 1024) {
        project.metadata = stripped;
        project.resources = resources;
    }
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

    /// PhotoCraft's own saves keep the document's ICC profile in `pcColorProfile`, so a Display P3
    /// (or other wide-gamut) project reopens with its colours instead of sRGB.
    #[test]
    fn export_stores_and_import_restores_the_colour_profile() {
        let p3 = photocraft_cms::Builtin::DisplayP3.profile();
        let make_doc = |icc: Option<std::sync::Arc<Vec<u8>>>| {
            let mut doc = Document::new("wide", Size::new(8, 6), ColorMode::Rgb, SampleType::F32);
            let surf = Surface::with_default(PixelFormat::RGBA32F, &[0.2, 0.4, 0.6, 1.0]);
            doc.layers.push(Layer::new("Background", LayerContent::Raster(surf)));
            doc.icc_profile = icc;
            doc
        };
        let saved = export(&make_doc(Some(p3.to_bytes())), &photocraft_raster::Interrupt::NONE).expect("export");
        let back = import("wide.sssp", &saved.bytes).expect("import");
        assert_eq!(back.document.icc_profile.as_deref(), Some(&*p3.to_bytes()));
        // A document without a profile stays untagged.
        let saved = export(&make_doc(None), &photocraft_raster::Interrupt::NONE).expect("export");
        let back = import("plain.sssp", &saved.bytes).expect("import");
        assert!(back.document.icc_profile.is_none());
        // The JSON flavour (older C3 builds / shared files) carries the same key.
        let json = serde_json::json!({
            "formatName": "sssp", "formatVersion": 1, "canvasWidth": 2, "canvasHeight": 2,
            "layers": [], "pcColorProfile": photocraft_sssp::base64_encode(p3.to_bytes().as_slice()),
        });
        let back = import("shared.sssp", json.to_string().as_bytes()).expect("json import");
        assert_eq!(back.document.icc_profile.as_deref(), Some(&*p3.to_bytes()));
        // A bogus profile is ignored rather than failing the import.
        let bad = serde_json::json!({
            "formatName": "sssp", "formatVersion": 1, "canvasWidth": 2, "canvasHeight": 2,
            "layers": [], "pcColorProfile": photocraft_sssp::base64_encode(b"not an icc profile"),
        });
        let back = import("bad.sssp", bad.to_string().as_bytes()).expect("json import");
        assert!(back.document.icc_profile.is_none());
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

    fn curves_document(curves: Adjustment) -> Document {
        let mut doc = Document::new("curves", Size::new(8, 8), ColorMode::Rgb, SampleType::F32);
        let mut surface = Surface::new(PixelFormat::RGBA32F);
        let samples: Vec<f32> = (0..8 * 8).flat_map(|_| [0.2, 0.4, 0.6, 1.0]).collect();
        surface
            .try_write_region(Rect { x0: 0, y0: 0, x1: 8, y1: 8 }, &samples)
            .expect("write pixels");
        doc.layers.push(Layer::new("Background", LayerContent::Raster(surface)));
        doc.layers.push(Layer::new("Curves 1", LayerContent::Adjustment(curves)));
        doc
    }

    #[test]
    fn curves_layer_from_photocraft_writes_a_c3_curves_stack() {
        use photocraft_doc::adjust::{CurvePoint, ToneSpace};
        let line = || vec![CurvePoint { input: 0.0, output: 0.0 }, CurvePoint { input: 1.0, output: 1.0 }];
        let curves = Adjustment::Curves {
            master: vec![
                CurvePoint { input: 0.0, output: 0.0 },
                CurvePoint { input: 0.5, output: 0.4 },
                CurvePoint { input: 1.0, output: 1.0 },
            ],
            per_channel: [
                vec![
                    CurvePoint { input: 0.0, output: 0.0 },
                    CurvePoint { input: 0.25, output: 0.75 },
                    CurvePoint { input: 1.0, output: 1.0 },
                ],
                line(),
                line(),
            ],
            space: ToneSpace::Rgb,
            black: Vec::new(),
            pencil: false,
        };
        let doc = curves_document(curves);
        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        assert!(saved.warnings.is_empty(), "{:?}", saved.warnings);
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let layer = project.layers().iter().find(|l| l["name"] == "Curves 1").expect("curves layer");
        let stack = &layer["adjustment"];
        assert_eq!(stack["kind"].as_str(), Some("curves"));
        assert_eq!(stack["enabledKinds"], serde_json::json!(["curves"]));
        assert_eq!(stack["processingOrder"], serde_json::json!(["curves"]));
        let curves = &stack["payload"]["curves"];
        assert_eq!(curves["rgb"], serde_json::json!(0));
        assert_eq!(curves["r"], serde_json::json!(0));
        assert_eq!(curves["g"], serde_json::json!(0));
        assert_eq!(curves["b"], serde_json::json!(0));
        let points = &curves["controlPoints"];
        assert_eq!(points["rgb"], serde_json::json!([
            { "x": 0, "y": 0 }, { "x": 128, "y": 102 }, { "x": 255, "y": 255 }
        ]));
        assert_eq!(points["r"], serde_json::json!([
            { "x": 0, "y": 0 }, { "x": 64, "y": 191 }, { "x": 255, "y": 255 }
        ]));
        assert_eq!(points["g"], serde_json::json!([{ "x": 0, "y": 0 }, { "x": 255, "y": 255 }]));
        assert_eq!(points["b"], serde_json::json!([{ "x": 0, "y": 0 }, { "x": 255, "y": 255 }]));
        assert!(layer.get("pc").is_none(), "an exact mapping needs no extension");
    }

    #[test]
    fn curves_round_trips_through_import_export() {
        use photocraft_doc::adjust::{CurvePoint, ToneSpace};
        let curve = |points: &[(f32, f32)]| -> Vec<CurvePoint> {
            points.iter().map(|&(input, output)| CurvePoint { input, output }).collect()
        };
        let master = curve(&[(0.0, 0.0), (0.31, 0.52), (0.68, 0.44), (1.0, 1.0)]);
        let red = curve(&[(0.0, 0.1), (0.5, 0.7), (1.0, 0.9)]);
        let green = curve(&[(0.0, 0.0), (1.0, 1.0)]);
        let blue = curve(&[(0.0, 0.2), (0.4, 0.3), (1.0, 1.0)]);
        let doc = curves_document(Adjustment::Curves {
            master: master.clone(),
            per_channel: [red.clone(), green.clone(), blue.clone()],
            space: ToneSpace::Rgb,
            black: Vec::new(),
            pencil: false,
        });
        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        assert!(saved.warnings.is_empty(), "{:?}", saved.warnings);
        let imported = import("curves.sssp", &saved.bytes).expect("import");
        let (back_master, back_channels) = imported
            .document
            .layers
            .iter()
            .find_map(|layer| match &layer.content {
                LayerContent::Adjustment(Adjustment::Curves { master, per_channel, .. }) => {
                    Some((master.clone(), per_channel.clone()))
                }
                _ => None,
            })
            .expect("a curves adjustment");
        let close = |a: &[CurvePoint], b: &[CurvePoint]| {
            assert_eq!(a.len(), b.len(), "{a:?} vs {b:?}");
            for (before, after) in a.iter().zip(b.iter()) {
                assert!((before.input - after.input).abs() <= 1.0 / 255.0 + 1e-4);
                assert!((before.output - after.output).abs() <= 1.0 / 255.0 + 1e-4);
            }
        };
        close(&master, &back_master);
        close(&red, &back_channels[0]);
        close(&green, &back_channels[1]);
        close(&blue, &back_channels[2]);
    }

    #[test]
    fn curves_with_more_than_eight_points_are_downsampled_with_a_warning() {
        use photocraft_doc::adjust::{CurvePoint, ToneSpace};
        let line = || vec![CurvePoint { input: 0.0, output: 0.0 }, CurvePoint { input: 1.0, output: 1.0 }];
        let long: Vec<CurvePoint> = (0..10)
            .map(|index| {
                let x = index as f32 / 9.0;
                CurvePoint { input: x, output: x * x }
            })
            .collect();
        let doc = curves_document(Adjustment::Curves {
            master: long.clone(),
            per_channel: [line(), line(), line()],
            space: ToneSpace::Rgb,
            black: Vec::new(),
            pencil: false,
        });
        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        assert!(saved.warnings.iter().any(|w| w.contains("超过 8 个控制点")), "{:?}", saved.warnings);
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let layer = project.layers().iter().find(|l| l["name"] == "Curves 1").expect("curves layer");
        let points = layer["adjustment"]["payload"]["curves"]["controlPoints"]["rgb"]
            .as_array()
            .expect("control points");
        assert_eq!(points.len(), 8);
        assert_eq!(points[0]["x"], serde_json::json!(0));
        assert_eq!(points[7]["x"], serde_json::json!(255));
        assert!(points.windows(2).all(|w| w[0]["x"].as_i64() < w[1]["x"].as_i64()));
        let stored = &layer["pc"]["adjustment"]["Curves"]["master"];
        assert_eq!(stored.as_array().map(Vec::len), Some(10), "the original curve stays in pc");
    }

    #[test]
    fn curves_that_c3_cannot_evaluate_use_a_legal_inert_stack_and_a_dedicated_warning() {
        use photocraft_doc::adjust::{CurvePoint, ToneSpace};
        let line = || vec![CurvePoint { input: 0.0, output: 0.0 }, CurvePoint { input: 1.0, output: 1.0 }];
        let bent = vec![CurvePoint { input: 0.0, output: 0.2 }, CurvePoint { input: 1.0, output: 1.0 }];
        let mut doc = curves_document(Adjustment::Curves {
            master: bent.clone(),
            per_channel: [line(), line(), line()],
            space: ToneSpace::Cmyk,
            black: Vec::new(),
            pencil: false,
        });
        doc.layers.push(Layer::new(
            "Pencil 1",
            LayerContent::Adjustment(Adjustment::Curves {
                master: bent,
                per_channel: [line(), line(), line()],
                space: ToneSpace::Rgb,
                black: Vec::new(),
                pencil: true,
            }),
        ));
        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        assert!(!saved.warnings.iter().any(|w| w.contains("unknown")), "{:?}", saved.warnings);
        assert_eq!(
            saved.warnings.iter().filter(|w| w.contains("仅支持 RGB 非铅笔曲线")).count(),
            2,
            "{:?}",
            saved.warnings
        );
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        for name in ["Curves 1", "Pencil 1"] {
            let layer = project.layers().iter().find(|l| l["name"] == name).expect("adjustment layer");
            let stack = &layer["adjustment"];
            assert_eq!(stack["kind"].as_str(), Some("curves"), "a legal C3 kind, never unknown");
            assert_eq!(stack["enabledKinds"], serde_json::json!([]));
            assert!(layer["pc"]["adjustment"].is_object(), "the whole adjustment stays in pc");
        }
    }

    fn adjustment_document(name: &str, adjustment: Adjustment) -> Document {
        let mut doc = Document::new("adjustments", Size::new(8, 8), ColorMode::Rgb, SampleType::F32);
        let mut surface = Surface::new(PixelFormat::RGBA32F);
        let samples: Vec<f32> = (0..8 * 8).flat_map(|_| [0.2, 0.4, 0.6, 1.0]).collect();
        surface
            .try_write_region(Rect { x0: 0, y0: 0, x1: 8, y1: 8 }, &samples)
            .expect("write pixels");
        doc.layers.push(Layer::new("Background", LayerContent::Raster(surface)));
        doc.layers.push(Layer::new(name, LayerContent::Adjustment(adjustment)));
        doc
    }

    #[test]
    fn tier_one_adjustments_export_and_round_trip() {
        use photocraft_doc::adjust::{LevelsChannel, ToneSpace};
        let gradient = Adjustment::GradientMap {
            stops: vec![
                (0.0, [0.1, 0.2, 0.3]),
                (0.5, [0.8, 0.7, 0.6]),
                (1.0, [1.0, 0.9, 0.8]),
            ],
            reverse: true,
            dither: false,
        };
        let hue_saturation = Adjustment::HueSaturation {
            hue: 15.0,
            saturation: -20.0,
            lightness: 5.0,
            colorize: false,
            ranges: photocraft_doc::adjust::HueRange::defaults(),
        };
        let levels = Adjustment::Levels {
            master: LevelsChannel { in_black: 0.1, in_white: 0.9, gamma: 1.2, out_black: 0.05, out_white: 0.95 },
            per_channel: Default::default(),
            space: ToneSpace::Rgb,
            black: LevelsChannel::default(),
        };
        let color_balance = Adjustment::ColorBalance {
            shadows: [1.0, -2.0, 3.0],
            midtones: [4.0, -5.0, 6.0],
            highlights: [7.0, -8.0, 9.0],
            preserve_luminosity: false,
        };
        let photo_filter = Adjustment::PhotoFilter {
            color: [0.5, 0.25, 0.1],
            density: 0.42,
            preserve_luminosity: false,
        };
        let posterize = Adjustment::Posterize { levels: 7 };
        let lut: Vec<f32> = (0..24).map(|i| i as f32 / 23.0).collect();
        let color_lookup = Adjustment::ColorLookup {
            name: "test.cube".into(),
            lut: Some(std::sync::Arc::new(lut.clone())),
            size: 2,
            tetrahedral: false,
            dither: false,
            source: None,
        };

        let mut doc = Document::new("tier1", Size::new(8, 8), ColorMode::Rgb, SampleType::F32);
        let mut surface = Surface::new(PixelFormat::RGBA32F);
        let samples: Vec<f32> = (0..8 * 8).flat_map(|_| [0.2, 0.4, 0.6, 1.0]).collect();
        surface
            .try_write_region(Rect { x0: 0, y0: 0, x1: 8, y1: 8 }, &samples)
            .expect("write pixels");
        doc.layers.push(Layer::new("Background", LayerContent::Raster(surface)));
        for (name, adjustment) in [
            ("Gradient", gradient.clone()),
            ("HueSat", hue_saturation.clone()),
            ("Levels", levels.clone()),
            ("Balance", color_balance.clone()),
            ("Filter", photo_filter.clone()),
            ("Posterize", posterize.clone()),
            ("LUT", color_lookup.clone()),
        ] {
            doc.layers.push(Layer::new(name, LayerContent::Adjustment(adjustment)));
        }

        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        assert!(saved.warnings.is_empty(), "{:?}", saved.warnings);
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let stack = |name: &str| -> Value {
            let layer = project.layers().iter().find(|l| l["name"] == name).expect("layer");
            assert!(layer.get("pc").is_none(), "a tier-1 mapping needs no extension: {name}");
            layer["adjustment"].clone()
        };

        let gradient_stack = stack("Gradient");
        assert_eq!(gradient_stack["kind"].as_str(), Some("gradientMap"));
        let payload = &gradient_stack["payload"]["gradientMap"];
        assert_eq!(payload["intensity"], serde_json::json!(100.0));
        assert_eq!(payload["tonalBias"], serde_json::json!(0.0));
        assert_eq!(payload["preserveLuminosity"], serde_json::json!(0.0));
        assert_eq!(payload["blendMode"].as_str(), Some("normal"));
        assert_eq!(payload["mixMode"].as_str(), Some("standard"));
        assert_eq!(payload["reverse"].as_bool(), Some(true));
        assert_eq!(payload["stops"].as_array().map(Vec::len), Some(3));
        assert_eq!(payload["stops"][0]["color"].as_str(), Some("#1A334D"));
        assert!(payload["stops"][0]["id"].as_str().is_some());
        assert_eq!(payload["stops"][0]["midpoint"], serde_json::json!(0.5));
        assert_eq!(payload["stops"][0]["opacity"], serde_json::json!(1.0));

        let hue_stack = stack("HueSat");
        assert_eq!(hue_stack["kind"].as_str(), Some("psHueSaturation"));
        assert_eq!(hue_stack["payload"]["psHueSaturation"]["range"].as_str(), Some("master"));
        assert_eq!(hue_stack["payload"]["psHueSaturation"]["tolerance"], serde_json::json!(0.0));
        assert_eq!(hue_stack["payload"]["psHueSaturation"]["hue"], serde_json::json!(15.0));

        let levels_stack = stack("Levels");
        assert_eq!(levels_stack["kind"].as_str(), Some("levels"));
        assert_eq!(levels_stack["payload"]["levels"]["channel"].as_str(), Some("rgb"));
        assert_eq!(levels_stack["payload"]["levels"]["inputBlack"], serde_json::json!(25.5));
        assert_eq!(levels_stack["payload"]["levels"]["inputWhite"], serde_json::json!(229.5));
        assert_eq!(levels_stack["payload"]["levels"]["outputWhite"], serde_json::json!(242.25));

        let balance_stack = stack("Balance");
        assert_eq!(balance_stack["kind"].as_str(), Some("psColorBalance"));
        assert_eq!(balance_stack["payload"]["psColorBalance"]["preserveLuminosity"], serde_json::json!(false));
        assert_eq!(balance_stack["payload"]["psColorBalance"]["shadows"]["cyanRed"], serde_json::json!(1.0));
        assert_eq!(balance_stack["payload"]["psColorBalance"]["highlights"]["yellowBlue"], serde_json::json!(9.0));

        let filter_stack = stack("Filter");
        assert_eq!(filter_stack["kind"].as_str(), Some("photoFilter"));
        assert_eq!(filter_stack["payload"]["photoFilter"]["density"], serde_json::json!(42.0));
        assert_eq!(filter_stack["payload"]["photoFilter"]["preserveLuminosity"], serde_json::json!(false));

        let posterize_stack = stack("Posterize");
        assert_eq!(posterize_stack["kind"].as_str(), Some("posterize"));
        assert_eq!(posterize_stack["payload"]["posterize"]["levels"], serde_json::json!(7));

        let lut_stack = stack("LUT");
        assert_eq!(lut_stack["kind"].as_str(), Some("lut"));
        assert_eq!(lut_stack["payload"]["lut"]["dimension"], serde_json::json!(2));
        assert_eq!(lut_stack["payload"]["lut"]["values"].as_array().map(Vec::len), Some(24));

        let imported = import("tier1.sssp", &saved.bytes).expect("import");
        let find = |name: &str| -> Adjustment {
            imported
                .document
                .layers
                .iter()
                .find_map(|layer| match &layer.content {
                    LayerContent::Adjustment(adjustment) if layer.name == name => Some(adjustment.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("imported {name}: {:?}", imported.warnings))
        };
        match find("Gradient") {
            Adjustment::GradientMap { stops, reverse, .. } => {
                assert!(reverse);
                assert_eq!(stops.len(), 3);
                for (got, want) in stops.iter().zip([(0.0, [0.1, 0.2, 0.3]), (0.5, [0.8, 0.7, 0.6]), (1.0, [1.0, 0.9, 0.8])]) {
                    assert!((got.0 - want.0).abs() < 1e-4);
                    for channel in 0..3 {
                        assert!((got.1[channel] - want.1[channel]).abs() <= 1.0 / 255.0 + 1e-4);
                    }
                }
            }
            other => panic!("expected gradient map, got {other:?}"),
        }
        match find("HueSat") {
            Adjustment::HueSaturation { hue, saturation, lightness, colorize, .. } => {
                assert_eq!((hue, saturation, lightness, colorize), (15.0, -20.0, 5.0, false));
            }
            other => panic!("expected hue/saturation, got {other:?}"),
        }
        match find("Levels") {
            Adjustment::Levels { master, space, .. } => {
                assert_eq!(space, ToneSpace::Rgb);
                assert!((master.in_black - 0.1).abs() < 1e-4);
                assert!((master.gamma - 1.2).abs() < 1e-4);
                assert!((master.out_white - 0.95).abs() < 1e-4);
            }
            other => panic!("expected levels, got {other:?}"),
        }
        match find("Balance") {
            Adjustment::ColorBalance { shadows, midtones, highlights, preserve_luminosity } => {
                assert_eq!(shadows, [1.0, -2.0, 3.0]);
                assert_eq!(midtones, [4.0, -5.0, 6.0]);
                assert_eq!(highlights, [7.0, -8.0, 9.0]);
                assert!(!preserve_luminosity);
            }
            other => panic!("expected color balance, got {other:?}"),
        }
        match find("Filter") {
            Adjustment::PhotoFilter { color, density, preserve_luminosity } => {
                for (got, want) in color.iter().zip([0.5, 0.25, 0.1]) {
                    assert!((got - want).abs() <= 1.0 / 255.0 + 1e-4);
                }
                assert!((density - 0.42).abs() < 1e-4);
                assert!(!preserve_luminosity);
            }
            other => panic!("expected photo filter, got {other:?}"),
        }
        match find("Posterize") {
            Adjustment::Posterize { levels } => assert_eq!(levels, 7),
            other => panic!("expected posterize, got {other:?}"),
        }
        match find("LUT") {
            Adjustment::ColorLookup { name, lut: imported_lut, size, .. } => {
                assert_eq!(name, "test.cube");
                assert_eq!(size, 2);
                assert_eq!(imported_lut.as_deref(), Some(&lut));
            }
            other => panic!("expected color lookup, got {other:?}"),
        }
    }

    #[test]
    fn tier_two_adjustment_details_are_warned_and_kept_in_pc() {
        use photocraft_doc::adjust::{HalftoneShape, HueRange, LevelsChannel};
        let mut ranges = HueRange::defaults();
        ranges[0].hue = 12.0;
        let mut doc = adjustment_document(
            "HueSat",
            Adjustment::HueSaturation { hue: 0.0, saturation: 5.0, lightness: 0.0, colorize: false, ranges },
        );
        doc.layers.push(Layer::new(
            "Gradient",
            LayerContent::Adjustment(Adjustment::GradientMap {
                stops: vec![(0.0, [0.0, 0.0, 0.0]), (1.0, [1.0, 1.0, 1.0])],
                reverse: false,
                dither: true,
            }),
        ));
        let mut per_channel: [LevelsChannel; 3] = Default::default();
        per_channel[0].in_black = 0.2;
        doc.layers.push(Layer::new(
            "Levels",
            LayerContent::Adjustment(Adjustment::Levels {
                master: LevelsChannel::default(),
                per_channel,
                space: photocraft_doc::adjust::ToneSpace::Rgb,
                black: LevelsChannel::default(),
            }),
        ));
        doc.layers.push(Layer::new(
            "Dots",
            LayerContent::Adjustment(Adjustment::Halftone {
                size: 8.0, angle: 45.0, density: 50.0, contrast: 0.0, brightness: 0.0, jitter: 0.0,
                shape: HalftoneShape::Diamond, color: false, preserve_white: true, white: 0.0, black: 0.0,
            }),
        ));
        let lut: Vec<f32> = (0..24).map(|i| i as f32 / 23.0).collect();
        doc.layers.push(Layer::new(
            "LUT",
            LayerContent::Adjustment(Adjustment::ColorLookup {
                name: "look.cube".into(),
                lut: Some(std::sync::Arc::new(lut)),
                size: 2,
                tetrahedral: true,
                dither: false,
                source: None,
            }),
        ));
        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        assert!(saved.warnings.iter().any(|w| w.contains("分色范围")), "{:?}", saved.warnings);
        assert!(saved.warnings.iter().any(|w| w.contains("抖动")), "{:?}", saved.warnings);
        assert!(saved.warnings.iter().any(|w| w.contains("Levels 仅支持 RGB 主通道")), "{:?}", saved.warnings);
        assert!(saved.warnings.iter().any(|w| w.contains("Diamond/Cross")), "{:?}", saved.warnings);
        assert!(saved.warnings.iter().any(|w| w.contains("ColorLookup")), "{:?}", saved.warnings);
        assert!(!saved.warnings.iter().any(|w| w.contains("unknown")), "{:?}", saved.warnings);
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let layer = |name: &str| project.layers().iter().find(|l| l["name"] == name).expect("layer");
        assert_eq!(layer("HueSat")["adjustment"]["payload"]["psHueSaturation"]["saturation"], serde_json::json!(5.0));
        assert!(layer("HueSat")["pc"]["adjustment"]["HueSaturation"].is_object());
        assert_eq!(layer("Gradient")["adjustment"]["payload"]["gradientMap"]["intensity"], serde_json::json!(100.0));
        assert!(layer("Gradient")["pc"]["adjustment"]["GradientMap"]["dither"].as_bool().unwrap());
        assert_eq!(layer("Levels")["adjustment"]["kind"].as_str(), Some("levels"));
        assert_eq!(layer("Levels")["adjustment"]["enabledKinds"], serde_json::json!([]));
        assert!(layer("Levels")["pc"]["adjustment"]["Levels"].is_object());
        assert_eq!(layer("Dots")["adjustment"]["payload"]["halftone"]["shape"].as_str(), Some("round"));
        assert_eq!(layer("Dots")["pc"]["adjustment"]["Halftone"]["shape"].as_str(), Some("diamond"));
        assert!(layer("LUT")["pc"]["adjustment"]["ColorLookup"]["tetrahedral"].as_bool().unwrap());
    }

    #[test]
    fn refreshing_a_recorded_c3_stack_keeps_c3_only_fields() {
        let mut project = photocraft_sssp::Project::new_document(20, 20, 16);
        project.metadata["layers"] = serde_json::json!([
            {
                "id": "hue", "name": "HueSat", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
                "adjustment": {
                    "kind": "psHueSaturation", "enabledKinds": ["psHueSaturation"], "strengths": {},
                    "processingOrder": ["psHueSaturation"],
                    "payload": { "psHueSaturation": { "range": "reds", "tolerance": 18, "hue": 0, "saturation": 0,
                        "lightness": 0, "colorize": false } }
                }
            },
            {
                "id": "grad", "name": "Gradient", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
                "adjustment": {
                    "kind": "gradientMap", "enabledKinds": ["gradientMap"], "strengths": {},
                    "processingOrder": ["gradientMap"],
                    "payload": { "gradientMap": { "intensity": 70, "reverse": false,
                        "stops": [
                            { "id": "stop-a", "position": 0, "midpoint": 0.4, "opacity": 0.8, "color": "#000000" },
                            { "id": "stop-b", "position": 1, "midpoint": 0.6, "opacity": 0.9, "color": "#FFFFFF" }
                        ] } }
                }
            }
        ]);
        let bytes = photocraft_sssp::write_bytes(&project).expect("write");
        let mut result = import("recorded.sssp", &bytes).expect("import");
        for layer in &mut result.document.layers {
            match &mut layer.content {
                LayerContent::Adjustment(Adjustment::HueSaturation { hue, saturation, .. }) if layer.name == "HueSat" => {
                    *hue = 30.0;
                    *saturation = 10.0;
                }
                LayerContent::Adjustment(Adjustment::GradientMap { reverse, .. }) if layer.name == "Gradient" => {
                    *reverse = true;
                }
                _ => {}
            }
        }
        let saved = export(&result.document, &photocraft_raster::Interrupt::NONE).expect("export");
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let layers = project.layers();
        let hue = layers.iter().find(|l| l["name"] == "HueSat").expect("hue").clone();
        let payload = &hue["adjustment"]["payload"]["psHueSaturation"];
        assert_eq!(payload["range"].as_str(), Some("reds"), "range survives a refresh");
        assert_eq!(payload["tolerance"].as_f64(), Some(18.0));
        assert_eq!(payload["hue"], serde_json::json!(30.0));
        assert_eq!(payload["saturation"], serde_json::json!(10.0));

        let grad = layers.iter().find(|l| l["name"] == "Gradient").expect("gradient").clone();
        let payload = &grad["adjustment"]["payload"]["gradientMap"];
        assert_eq!(payload["intensity"].as_f64(), Some(70.0), "unmanaged fields stay as C3 wrote them");
        assert_eq!(payload["reverse"], serde_json::json!(true));
        assert_eq!(payload["stops"][0]["id"].as_str(), Some("stop-a"));
        assert_eq!(payload["stops"][0]["midpoint"].as_f64(), Some(0.4));
        assert_eq!(payload["stops"][0]["opacity"].as_f64(), Some(0.8));
        assert_eq!(payload["stops"][1]["id"].as_str(), Some("stop-b"));
        assert_eq!(payload["stops"][1]["midpoint"].as_f64(), Some(0.6));
    }

    #[test]
    fn every_adjustment_writes_a_legal_c3_kind_and_never_unknown() {
        use photocraft_doc::adjust::{CurvePoint, HalftoneShape, LevelsChannel, LutFormat, LutSource, ToneSpace};
        let line = || vec![CurvePoint { input: 0.0, output: 0.0 }, CurvePoint { input: 1.0, output: 1.0 }];
        let lut: Vec<f32> = (0..24).map(|i| i as f32 / 23.0).collect();
        let adjustments: Vec<(&str, Adjustment)> = vec![
            ("Brightness", Adjustment::BrightnessContrast { brightness: 5.0, contrast: 10.0, legacy: false }),
            ("Levels", Adjustment::Levels { master: LevelsChannel { in_black: 0.1, in_white: 0.9, gamma: 1.0, out_black: 0.0, out_white: 1.0 }, per_channel: Default::default(), space: ToneSpace::Rgb, black: LevelsChannel::default() }),
            ("Curves", Adjustment::Curves { master: vec![CurvePoint { input: 0.0, output: 0.0 }, CurvePoint { input: 0.5, output: 0.7 }, CurvePoint { input: 1.0, output: 1.0 }], per_channel: [line(), line(), line()], space: ToneSpace::Rgb, black: Vec::new(), pencil: false }),
            ("Exposure", Adjustment::Exposure { exposure: 0.5, offset: 0.1, gamma: 1.0 }),
            ("Vibrance", Adjustment::Vibrance { vibrance: 10.0, saturation: 5.0 }),
            ("HueSat", Adjustment::HueSaturation { hue: 5.0, saturation: 0.0, lightness: 0.0, colorize: false, ranges: photocraft_doc::adjust::HueRange::defaults() }),
            ("Balance", Adjustment::ColorBalance { shadows: [0.0; 3], midtones: [1.0, 0.0, 0.0], highlights: [0.0; 3], preserve_luminosity: true }),
            ("BlackWhite", Adjustment::BlackWhite { weights: [0.4, 0.3, 0.2, 0.1, 0.0, 0.0], tint: None }),
            ("Filter", Adjustment::PhotoFilter { color: [1.0, 0.5, 0.0], density: 0.25, preserve_luminosity: true }),
            ("Mixer", Adjustment::ChannelMixer { matrix: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]], monochrome: false }),
            ("Lookup", Adjustment::ColorLookup { name: "icc".into(), lut: None, size: 0, tetrahedral: false, dither: false, source: None }),
            ("Lookup2", Adjustment::ColorLookup { name: "look.cube".into(), lut: Some(std::sync::Arc::new(lut.clone())), size: 2, tetrahedral: false, dither: false, source: Some(LutSource { format: LutFormat::Cube, bytes: std::sync::Arc::new(Vec::new()) }) }),
            ("Invert", Adjustment::Invert),
            ("Posterize", Adjustment::Posterize { levels: 5 }),
            ("Threshold", Adjustment::Threshold { level: 0.5 }),
            ("Gradient", Adjustment::GradientMap { stops: vec![(0.0, [0.0, 0.0, 0.0]), (1.0, [1.0, 1.0, 1.0])], reverse: false, dither: false }),
            ("Selective", Adjustment::SelectiveColor { relative: true, adjustments: [[0.0; 4]; 9] }),
            ("Dots", Adjustment::Halftone { size: 8.0, angle: 45.0, density: 50.0, contrast: 0.0, brightness: 0.0, jitter: 0.0, shape: HalftoneShape::Round, color: false, preserve_white: true, white: 0.0, black: 0.0 }),
            ("CMYK", Adjustment::CmykScreenPrint { dot_size: 60.0, angle: 15.0, cyan: 0.0, magenta: 0.0, yellow: 0.0, black: 0.0 }),
            ("Line", Adjustment::LineArt { intensity: 100.0, sharpness: 100.0, thickness: 13.0, shadows: 24.0, midtones: 32.0, highlights: 90.0, color: [0.0; 3], blend: photocraft_doc::adjust::LineArtBlend::Normal }),
            ("Split", Adjustment::ChromaticAberration { strength: 35.0, edge_sharpen: 40.0, angle: 0.0, corner_boost: 0.0, dynamic_blur: 0.0 }),
            ("Details", Adjustment::Details { sharpness: -20.0, clarity: 15.0, dehaze: 8.0, structure: 10.0, center: 30.0, emboss: 0.0 }),
            ("PsUnsupported", Adjustment::Unsupported { psd_key: "curv".into(), raw: std::sync::Arc::from(b"not json".as_slice()) }),
        ];
        let mut doc = adjustment_document("BackgroundDummy", adjustments[0].1.clone());
        doc.layers.truncate(1);
        for (name, adjustment) in adjustments {
            doc.layers.push(Layer::new(name, LayerContent::Adjustment(adjustment)));
        }
        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        assert!(!saved.warnings.iter().any(|w| w.contains("unknown") || w.contains("saved empty")), "{:?}", saved.warnings);
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let legal = [
            "levels", "toneAdjust", "colorAdjust", "curves", "psColorBalance", "psHueSaturation", "photoFilter",
            "posterize", "lut", "gradientMap", "replaceColor", "details", "halftone", "illustration", "pixel8bit",
            "cmykScreenPrint", "highlightSeparation", "chromaticAberration", "lineArt", "glitch", "grid", "twirl", "ripple",
        ];
        for layer in project.layers() {
            let Some(stack) = layer.get("adjustment") else { continue };
            let kind = stack["kind"].as_str().unwrap_or("");
            assert!(legal.contains(&kind), "{} wrote illegal kind {kind:?}", layer["name"]);
        }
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
                "kind": "halftone",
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
        // `kind` is only the panel title; the first kind of the order takes over.
        match &result.document.layers[0].content {
            LayerContent::Adjustment(Adjustment::GradientMap { stops, .. }) => assert_eq!(stops.len(), 2),
            other => panic!("expected the gradient map, got {other:?}: {:?}", result.warnings),
        }
        assert!(result.warnings.iter().any(|w| w.contains("merged 2 effects")), "{:?}", result.warnings);

        let ctl = photocraft_raster::Interrupt::new(&|| false, &|_| {});
        let saved = export(&result.document, &ctl).expect("export");
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let stack = &project.layers()[0]["adjustment"];
        assert_eq!(stack["kind"].as_str(), Some("halftone"), "the layer keeps C3's own kind");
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

    /// 细节 (`details`): all five values round-trip, missing fields decode as C3 does (zeros),
    /// a missing payload key falls back to C3's new-layer defaults, and refreshing an edited layer
    /// keeps the rest of a merged stack intact.
    #[test]
    fn details_reads_writes_and_refreshes_like_c3() {
        let mut project = photocraft_sssp::Project::new_document(20, 20, 16);
        project.metadata["layers"] = serde_json::json!([
            {
                "id": "d1", "name": "细节 1", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
                "adjustment": {
                    "kind": "details", "enabledKinds": ["details"], "strengths": {}, "processingOrder": ["details"],
                    "payload": { "mode": "details", "details": {
                        "sharpness": -20, "clarity": 15, "dehaze": 8, "structure": 10, "center": 30, "emboss": -15
                    } }
                }
            },
            {
                "id": "d2", "name": "细节 2", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
                "adjustment": {
                    "kind": "details", "enabledKinds": ["details"], "strengths": {}, "processingOrder": ["details"],
                    "payload": { "mode": "details" }
                }
            },
            {
                "id": "d3", "name": "细节 3", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
                "adjustment": { "kind": "details", "enabledKinds": ["details"], "strengths": {}, "processingOrder": ["details"] }
            },
            {
                "id": "merged", "name": "细节 合并", "type": "adjustment", "visible": true, "opacity": 1.0, "blendMode": "normal",
                "adjustment": {
                    "kind": "chromaticAberration",
                    "enabledKinds": ["details", "chromaticAberration"],
                    "strengths": {},
                    "processingOrder": ["details", "chromaticAberration"],
                    "payload": {
                        "details": { "sharpness": 5, "clarity": 12, "dehaze": 0, "structure": 9, "center": 0, "extra": 7 },
                        "chromaticAberration": { "strength": 62, "edgeSharpen": 18, "angle": -12, "cornerBoost": 250, "dynamicBlur": 40 }
                    }
                }
            }
        ]);
        let bytes = photocraft_sssp::write_bytes(&project).expect("write");
        let mut result = import("details.sssp", &bytes).expect("import");

        let params = |doc: &Document, name: &str| -> (f32, f32, f32, f32, f32, f32) {
            doc.layers.iter().find_map(|l| match &l.content {
                LayerContent::Adjustment(Adjustment::Details { sharpness, clarity, dehaze, structure, center, emboss }) if l.name == name => {
                    Some((*sharpness, *clarity, *dehaze, *structure, *center, *emboss))
                }
                _ => None,
            }).unwrap_or_else(|| panic!("no details layer {name}: {:?}", result.warnings))
        };
        assert_eq!(params(&result.document, "细节 1"), (-20.0, 15.0, 8.0, 10.0, 30.0, -15.0));
        assert_eq!(params(&result.document, "细节 2"), (0.0, 0.0, 0.0, 0.0, 0.0, 0.0));
        assert_eq!(params(&result.document, "细节 3"), (0.0, 15.0, 0.0, 10.0, 0.0, 0.0));
        assert_eq!(params(&result.document, "细节 合并"), (5.0, 12.0, 0.0, 9.0, 0.0, 0.0));
        assert!(result.warnings.iter().any(|w| w.contains("2 effects")), "merged panel warning: {:?}", result.warnings);

        // Edit the merged layer: only the six details fields change, the rest stays verbatim.
        for layer in &mut result.document.layers {
            if layer.name == "细节 合并"
                && let LayerContent::Adjustment(Adjustment::Details { sharpness, clarity, emboss, .. }) = &mut layer.content
            {
                *sharpness = 44.0;
                *clarity = 66.0;
                *emboss = 25.0;
            }
        }
        let saved = export(&result.document, &photocraft_raster::Interrupt::NONE).expect("export");
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let layers = project.layers();
        let d1 = layers.iter().find(|l| l["name"] == "细节 1").expect("细节 1").clone();
        assert_eq!(d1["adjustment"]["kind"].as_str(), Some("details"));
        assert_eq!(d1["adjustment"]["enabledKinds"], serde_json::json!(["details"]));
        assert_eq!(d1["adjustment"]["processingOrder"], serde_json::json!(["details"]));
        assert_eq!(d1["adjustment"]["strengths"], serde_json::json!({}));
        assert_eq!(d1["adjustment"]["payload"]["mode"].as_str(), Some("details"));
        for (key, value) in [("sharpness", -20.0), ("clarity", 15.0), ("dehaze", 8.0), ("structure", 10.0), ("center", 30.0), ("emboss", -15.0)] {
            assert_eq!(d1["adjustment"]["payload"]["details"][key].as_f64(), Some(value), "{key}");
        }
        let merged = layers.iter().find(|l| l["name"] == "细节 合并").expect("merged").clone();
        let adj = &merged["adjustment"];
        assert_eq!(adj["kind"].as_str(), Some("chromaticAberration"), "merged panel title survives");
        assert_eq!(adj["enabledKinds"], serde_json::json!(["details", "chromaticAberration"]));
        assert_eq!(adj["processingOrder"], serde_json::json!(["details", "chromaticAberration"]));
        assert_eq!(adj["payload"]["details"]["sharpness"].as_f64(), Some(44.0));
        assert_eq!(adj["payload"]["details"]["clarity"].as_f64(), Some(66.0));
        assert_eq!(adj["payload"]["details"]["emboss"].as_f64(), Some(25.0));
        assert_eq!(adj["payload"]["details"]["extra"].as_f64(), Some(7.0), "unmanaged details fields stay");
        assert_eq!(adj["payload"]["chromaticAberration"]["strength"].as_f64(), Some(62.0));
        assert_eq!(adj["payload"]["chromaticAberration"]["dynamicBlur"].as_f64(), Some(40.0));
    }

    #[test]
    fn blend_modes_round_trip_and_lossy_modes_warn() {
        let mut doc = Document::new("blend", Size::new(8, 8), ColorMode::Rgb, SampleType::F32);
        let mut modes: Vec<BlendMode> = BlendMode::MENU_MODES.into_iter().collect();
        modes.extend(BlendMode::PAINT_NET_MODES);
        modes.extend(BlendMode::SSSP_MODES);
        for mode in &modes {
            let mut layer = raster_layer("label");
            layer.name = format!("{mode:?}");
            layer.blend = *mode;
            doc.layers.push(layer);
        }
        let mut pass = raster_layer("label");
        pass.name = "PassThrough".into();
        pass.blend = BlendMode::PassThrough;
        doc.layers.push(pass);
        let ctl = photocraft_raster::Interrupt::NONE;
        let saved = export(&doc, &ctl).expect("export");
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("project");
        let exported = project.layers();
        let unsupported = [BlendMode::Shade, BlendMode::Reflect, BlendMode::Glow, BlendMode::Negation, BlendMode::Xor, BlendMode::PaintNetColorBurn, BlendMode::PaintNetColorDodge];
        for mode in &modes {
            let layer = exported.iter().find(|layer| layer["name"] == format!("{mode:?}")).expect("layer");
            if unsupported.contains(mode) || *mode == BlendMode::PassThrough || *mode == BlendMode::Normal {
                assert_eq!(layer["blendMode"].as_str(), Some("normal"), "{mode:?}");
            } else {
                assert_ne!(layer["blendMode"].as_str(), Some("normal"), "{mode:?} keeps its C3 name");
            }
        }
        assert_eq!(exported.iter().find(|l| l["name"] == "PassThrough").unwrap()["blendMode"].as_str(), Some("normal"));
        assert_eq!(saved.warnings.iter().filter(|w| w.contains("混合模式")).count(), unsupported.len() + 1);
        let imported = import("blend.sssp", &saved.bytes).expect("import");
        for mode in &modes {
            let layer = imported.document.layers.iter().find(|l| l.name == format!("{mode:?}")).expect("layer");
            let expected = if unsupported.contains(mode) || *mode == BlendMode::PassThrough { BlendMode::Normal } else { *mode };
            assert_eq!(layer.blend, expected, "{mode:?}");
        }
    }

    #[test]
    fn label_colors_map_both_ways_and_survive_export() {
        for label in LabelColor::ALL {
            assert_eq!(label_from_hex(label_hex(label)), Some(label), "{label:?}");
        }
        let mut doc = Document::new("labels", Size::new(8, 8), ColorMode::Rgb, SampleType::F32);
        for label in LabelColor::ALL {
            let mut layer = raster_layer("label");
            layer.name = format!("{label:?}");
            layer.label = label;
            doc.layers.push(layer);
        }
        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("project");
        for layer in project.layers() {
            let label = LabelColor::ALL.into_iter().find(|label| format!("{label:?}") == layer["name"].as_str().unwrap()).unwrap();
            assert_eq!(layer["colorHex"].as_str(), Some(label_hex(label)), "{label:?}");
        }
        let imported = import("labels.sssp", &saved.bytes).expect("import");
        for label in LabelColor::ALL {
            let layer = imported.document.layers.iter().find(|l| l.name == format!("{label:?}")).unwrap();
            assert_eq!(layer.label, label);
        }
    }

    #[test]
    fn stroke_and_shadow_map_to_c3_style_and_back() {
        let mut doc = Document::new("style", Size::new(8, 8), ColorMode::Rgb, SampleType::F32);
        let mut layer = raster_layer("label");
        layer.name = "Styled".into();
        layer.label = LabelColor::Red;
        layer.locks = Locks { transparency: true, position: true, ..Default::default() };
        layer.effects.items = vec![
            Effect::Stroke(StrokeFx {
                common: FxCommon { enabled: true, blend: BlendMode::Normal, opacity: 0.8 },
                size: 5.0,
                position: StrokePosition::Inside,
                paint: FxPaint::Color(Color::rgb(1.0, 0.0, 0.0)),
                overprint: false,
            }),
            Effect::DropShadow(Shadow {
                common: FxCommon { enabled: true, blend: BlendMode::Multiply, opacity: 0.4 },
                color: Color::rgb(0.0, 0.0, 0.0),
                angle: 120.0,
                use_global_light: false,
                distance: 8.0,
                spread: 0.25,
                size: 12.0,
                contour: Contour::Linear,
                anti_alias: true,
                noise: 0.0,
                knocks_out: false,
            }),
        ];
        doc.layers.push(layer);
        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        assert!(saved.warnings.iter().all(|w| !w.contains("图层样式")), "{:?}", saved.warnings);
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("project");
        let layer = &project.layers()[0];
        assert_eq!(layer["colorHex"].as_str(), Some("#E24A4A"));
        assert_eq!(layer["clipsToLayerBelow"], Value::Bool(false));
        assert!(layer["locked"].as_bool().unwrap());
        assert!(layer["isSolidBackground"].as_bool().unwrap());
        assert_eq!(layer["pc"]["locks"]["position"], Value::Bool(true));
        assert_eq!(layer["pc"]["locks"]["transparency"], Value::Bool(true));
        assert_eq!(layer["style"]["stroke"]["enabled"], Value::Bool(true));
        assert_eq!(layer["style"]["stroke"]["color"].as_str(), Some("#FF0000"));
        assert_eq!(layer["style"]["stroke"]["position"].as_str(), Some("inside"));
        assert_eq!(layer["style"]["stroke"]["size"].as_f64(), Some(5.0));
        assert!((layer["style"]["stroke"]["opacity"].as_f64().unwrap() - 0.8).abs() < 1e-6);
        assert_eq!(layer["style"]["shadow"]["enabled"], Value::Bool(true));
        assert_eq!(layer["style"]["shadow"]["blendMode"].as_str(), Some("multiply"));
        assert_eq!(layer["style"]["shadow"]["hardness"].as_f64(), Some(0.25));
        assert_eq!(layer["style"]["shadow"]["distance"].as_f64(), Some(8.0));
        let imported = import("style.sssp", &saved.bytes).expect("import");
        let layer = &imported.document.layers[0];
        assert_eq!(layer.label, LabelColor::Red);
        assert!(!layer.clipped);
        assert!(layer.locks.transparency && layer.locks.position);
        assert!(layer.has_background_traits());
        let stroke = layer.effects.items.iter().find_map(|effect| match effect {
            Effect::Stroke(stroke) => Some(stroke),
            _ => None,
        }).expect("stroke");
        assert_eq!(stroke.size, 5.0);
        assert_eq!(stroke.position, StrokePosition::Inside);
        assert_eq!(stroke.paint, FxPaint::Color(Color::rgb(1.0, 0.0, 0.0)));
        let shadow = layer.effects.items.iter().find_map(|effect| match effect {
            Effect::DropShadow(shadow) => Some(shadow),
            _ => None,
        }).expect("shadow");
        assert_eq!(shadow.spread, 0.25);
        assert_eq!(shadow.distance, 8.0);
        assert_eq!(shadow.common.blend, BlendMode::Multiply);
    }

    #[test]
    fn unmappable_effects_and_extra_lock_bits_are_warned_and_kept_in_pc() {
        let mut doc = Document::new("extra", Size::new(8, 8), ColorMode::Rgb, SampleType::F32);
        let mut layer = raster_layer("label");
        layer.name = "Extra".into();
        layer.locks = Locks { pixels: true, ..Default::default() };
        layer.clipped = true;
        layer.fill_opacity = 0.6;
        layer.effects.items = vec![Effect::ColorOverlay {
            common: FxCommon { enabled: true, blend: BlendMode::Normal, opacity: 0.5 },
            color: Color::rgb(0.0, 1.0, 0.0),
        }];
        doc.layers.push(layer);
        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        assert!(saved.warnings.iter().any(|w| w.contains("图层样式")), "{:?}", saved.warnings);
        assert!(saved.warnings.iter().any(|w| w.contains("填充不透明度")), "{:?}", saved.warnings);
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("project");
        let layer = &project.layers()[0];
        assert_eq!(layer["locked"], Value::Bool(true));
        assert_eq!(layer["clipsToLayerBelow"], Value::Bool(true));
        assert_eq!(layer["isSolidBackground"], Value::Bool(false));
        assert_eq!(layer["pc"]["locks"]["pixels"], Value::Bool(true));
        assert!((layer["pc"]["fillOpacity"].as_f64().unwrap() - 0.6).abs() < 1e-6);
        assert!(layer["pc"]["effects"]["items"].is_array(), "the whole style stays in pc");
        let imported = import("extra.sssp", &saved.bytes).expect("import");
        let layer = &imported.document.layers[0];
        assert!(layer.locks.pixels);
        assert!(layer.clipped);
        assert!((layer.fill_opacity - 0.6).abs() < 1e-5);
        assert!(layer.effects.items.iter().any(|effect| matches!(effect, Effect::ColorOverlay { .. })));
    }

    fn solid_surface(r: f32, g: f32, b: f32, a: f32) -> Surface {
        let mut surface = Surface::new(PixelFormat::RGBA32F);
        let mut samples = Vec::with_capacity(8 * 8 * 4);
        for _ in 0..8 * 8 {
            samples.extend_from_slice(&[r, g, b, a]);
        }
        surface
            .try_write_region(Rect { x0: 0, y0: 0, x1: 8, y1: 8 }, &samples)
            .expect("write 8x8");
        surface
    }

    #[test]
fn pc_adjustment_is_used_only_while_the_c3_stack_matches_its_fingerprint() {
        let mut ranges = photocraft_doc::adjust::HueRange::defaults();
        ranges[0].hue = 90.0;
        ranges[0].saturation = 10.0;
        let hue = Adjustment::HueSaturation {
            hue: 40.0,
            saturation: 0.0,
            lightness: 0.0,
            colorize: false,
            ranges,
        };
        let mut doc = Document::new("fp", Size::new(8, 8), ColorMode::Rgb, SampleType::F32);
        doc.layers.push(Layer::new("Hue", LayerContent::Adjustment(hue.clone())));
        doc.layers.push(Layer::new("Poster", LayerContent::Adjustment(Adjustment::Posterize { levels: 7 })));
        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");

        // Unchanged C3 stack: fingerprint matches and the full PhotoCraft ranges come back.
        let unchanged = import("fp.sssp", &saved.bytes).expect("import unchanged");
        assert_eq!(unchanged.document.layers[0].content, LayerContent::Adjustment(hue));

        // Simulate C3 editing the stack (replacing it with a different native adjustment).
        let mut project = photocraft_sssp::read_bytes(&saved.bytes).expect("project");
        let native = project.layers().iter().find(|l| l["name"] == "Poster").unwrap()["adjustment"].clone();
        if let Some(layer) = project.metadata["layers"].as_array_mut().unwrap().iter_mut().find(|l| l["name"] == "Hue") {
            layer["adjustment"] = native;
        }
        let modified = photocraft_sssp::write_bytes(&project).expect("write modified");
        let changed = import("fp.sssp", &modified).expect("import changed");
        assert!(changed.warnings.iter().any(|w| w.contains("C3 调整参数已被修改")), "{:?}", changed.warnings);
        assert_eq!(changed.document.layers[0].content, LayerContent::Adjustment(Adjustment::Posterize { levels: 7 }));
    }

    #[test]
    fn fill_text_shape_and_smart_layers_export_pixels_and_restore_editable_fill_shape() {
        let mut doc = Document::new("pixelize", Size::new(8, 8), ColorMode::Rgb, SampleType::F32);
        let mut fill = Layer::new("Fill", LayerContent::Fill(photocraft_doc::Fill::Solid(Color::rgb(1.0, 0.0, 0.0))));
        fill.blend = BlendMode::Multiply;
        fill.opacity = 0.5;
        doc.layers.push(fill);

        let shape_path = photocraft_doc::Path::new(vec![
            photocraft_doc::vector::Subpath::polygon(&[(0.0, 0.0), (4.0, 0.0), (4.0, 8.0), (0.0, 8.0)]),
            photocraft_doc::vector::Subpath::polygon(&[(4.0, 0.0), (8.0, 0.0), (8.0, 8.0), (4.0, 8.0)]),
        ]);
        let mut shape_layer = photocraft_doc::ShapeLayer {
            path: shape_path,
            fill: Some(photocraft_doc::Fill::Solid(Color::rgb(0.0, 1.0, 0.0))),
            ..Default::default()
        };
        shape_layer.component_styles = vec![
            None,
            Some(photocraft_doc::ShapeComponentStyle {
                fill: Some(photocraft_doc::Fill::Solid(Color::rgb(0.0, 0.0, 1.0))),
                stroke: None,
            }),
        ];
        shape_layer.cache = Some(photocraft_vector::render_shape(
            &shape_layer,
            PixelFormat::RGBA32F,
            Rect { x0: 0, y0: 0, x1: 8, y1: 8 },
        ));
        let shape = Layer::new("Shape", LayerContent::Shape(shape_layer));
        doc.layers.push(shape);

        let mut text = Layer::new(
            "Text",
            LayerContent::Text(photocraft_doc::TextLayer {
                text: "Hi".into(),
                font_family: "Arial".into(),
                cache: Some(solid_surface(0.0, 0.0, 1.0, 1.0)),
                ..Default::default()
            }),
        );
        text.effects.items = vec![Effect::ColorOverlay {
            common: FxCommon { enabled: true, blend: BlendMode::Normal, opacity: 1.0 },
            color: Color::rgb(1.0, 1.0, 0.0),
        }];
        doc.layers.push(text);

        let smart = Layer::new(
            "Smart",
            LayerContent::Smart(photocraft_doc::SmartObject::new(
                photocraft_doc::SmartSource::Embedded { file_name: "src.png".into(), bytes: std::sync::Arc::new(vec![1, 2, 3]) },
                photocraft_geom::Affine::IDENTITY,
                Some(solid_surface(1.0, 0.0, 1.0, 1.0)),
            )),
        );
        doc.layers.push(smart);

        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        for needle in ["文字", "嵌入对象", "填充"] {
            assert!(saved.warnings.iter().any(|w| w.contains(needle)), "missing warning {needle}: {:?}", saved.warnings);
        }
        assert!(!saved.warnings.iter().any(|w| w.contains("形状")), "shape layers are a first-class extension now: {:?}", saved.warnings);
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("project");
        for layer in project.layers() {
            let expected = if layer["name"] == "Shape" { "shape" } else { "raster" };
            assert_eq!(layer["type"], expected, "{}", layer["name"]);
            assert_eq!(layer["style"], serde_json::json!({}), "{}", layer["name"]);
            assert!(!project.tiles_of(layer["id"].as_str().unwrap()).is_empty(), "{}", layer["name"]);
        }
        let imported = import("pixelize.sssp", &saved.bytes).expect("import");
        assert!(matches!(imported.document.layers[0].content, LayerContent::Fill(photocraft_doc::Fill::Solid(_))));
        assert_eq!(imported.document.layers[0].blend, BlendMode::Multiply, "layer blend stays on the C3 layer");
        let LayerContent::Shape(restored_shape) = &imported.document.layers[1].content else {
            panic!("shape restored")
        };
        assert!(restored_shape.cache.is_some(), "an editable shape re-renders its cache from the path");
        assert!(matches!(
            restored_shape.fill_for_component(1),
            Some(photocraft_doc::Fill::Solid(c)) if c.c[2] > 0.9 && c.c[1] < 0.1
        ));
        assert!(matches!(imported.document.layers[2].content, LayerContent::Raster(_)));
        assert!(matches!(imported.document.layers[3].content, LayerContent::Raster(_)));
        let buffer = photocraft_compose::render_layer_in(&imported.document, &imported.document.layers[1], Rect { x0: 0, y0: 0, x1: 8, y1: 8 });
        assert!(buffer.px[0][1] > 0.9 && buffer.px[0][0] < 0.1, "green pixels kept for component 0: {:?}", buffer.px[0]);
        assert!(buffer.px[7][2] > 0.9 && buffer.px[7][1] < 0.1, "blue pixels kept for component 1: {:?}", buffer.px[7]);
    }

    #[test]
    fn pc_envelope_round_trips_masks_frame_blend_if_and_advanced_fields() {
        let mut doc = Document::new("pc", Size::new(8, 8), ColorMode::Rgb, SampleType::F32);
        let mut layer = raster_layer("pc");
        layer.name = "PcFields".into();
        layer.label = LabelColor::Green;
        layer.link_group = Some(7);
        layer.excluded_channels = 0b101;
        layer.xmp = Some("<x>meta</x>".into());
        layer.vector_mask = Some(photocraft_doc::VectorMask::new(photocraft_doc::Path::default()));
        layer.frame = Some(Box::new(photocraft_doc::frame::Frame {
            path: photocraft_doc::Path::default(),
            transform: photocraft_geom::Affine::IDENTITY,
            stroke: None,
        }));
        layer.blend_if.set(0, [photocraft_doc::blend_if::BlendRange::FULL, photocraft_doc::blend_if::BlendRange { black: [20, 20], white: [240, 240] }]);
        layer.advanced = photocraft_doc::advanced::AdvancedBlending { blend_interior: true, ..Default::default() };
        let mut mask = Surface::new(PixelFormat::GRAY8);
        let mask_values = vec![0.25f32; 8 * 8];
        mask.try_write_region(Rect { x0: 0, y0: 0, x1: 8, y1: 8 }, &mask_values).expect("mask");
        layer.mask = Some(photocraft_doc::LayerMask { surface: mask, enabled: true, linked: false, density: 0.5, feather: 1.5 });
        doc.layers.push(layer);

        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("project");
        let exported = &project.layers()[0];
        assert_eq!(exported["pc"]["label"], "Green");
        assert_eq!(exported["pc"]["linkGroup"], 7);
        assert_eq!(exported["pc"]["excludedChannels"], 5);
        assert_eq!(exported["pc"]["xmp"], "<x>meta</x>");
        assert!(exported["pc"]["mask"]["values"].is_string());
        assert!(exported["pc"]["vectorMask"].is_object());
        assert!(exported["pc"]["frame"].is_object());
        assert!(exported["pc"]["blendIf"].is_object());
        assert!(exported["pc"]["advanced"].is_object());

        let imported = import("pc.sssp", &saved.bytes).expect("import");
        let restored = &imported.document.layers[0];
        assert_eq!(restored.label, LabelColor::Green);
        assert_eq!(restored.link_group, Some(7));
        assert_eq!(restored.excluded_channels, 5);
        assert_eq!(restored.xmp.as_deref(), Some("<x>meta</x>"));
        assert!(restored.vector_mask.is_some());
        assert!(restored.frame.is_some());
        assert!(restored.blend_if.ranges.len() == 1 && !restored.blend_if.is_default());
        assert!(restored.advanced.blend_interior);
        let mask = restored.mask.as_ref().expect("mask restored");
        assert!(!mask.linked);
        assert!((mask.density - 0.5).abs() < 1e-6);
        assert!((mask.feather - 1.5).abs() < 1e-6);
        let samples = mask.surface.read_region(Rect { x0: 0, y0: 0, x1: 8, y1: 8 });
        assert!(samples.iter().all(|value| (value - 0.25).abs() < 0.005), "mask samples: {:?}", &samples[..4]);
    }

    #[test]
    fn nested_groups_export_as_c3_groups_and_import_back() {
        let mut doc = Document::new("groups", Size::new(8, 8), ColorMode::Rgb, SampleType::F32);
        let mut outer = Layer::group("Outer", vec![]);
        outer.label = LabelColor::Blue;
        outer.opacity = 0.75;
        outer.visible = true;
        outer.blend = BlendMode::Normal;
        let inner = Layer::group("Inner", vec![raster_layer("C"), raster_layer("D")]);
        let mut b = raster_layer("B");
        b.visible = false;
        let e = raster_layer("E");
        if let LayerContent::Group(group) = &mut outer.content {
            group.children = vec![b, inner, e];
        }
        doc.layers.push(raster_layer("A"));
        doc.layers.push(outer);
        doc.layers.push(raster_layer("F"));
        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        assert!(saved.warnings.is_empty(), "{:?}", saved.warnings);
        let project = photocraft_sssp::read_bytes(&saved.bytes).expect("project");
        let order: Vec<&str> = project.metadata["layerOrder"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert_eq!(order.len(), 6, "all six leaf layers are exported");
        assert_eq!(project.layers().len(), 6);
        let groups = project.metadata["groups"].as_array().expect("groups metadata");
        assert_eq!(groups.len(), 2);
        let outer_json = groups.iter().find(|g| g["name"] == "Outer").expect("outer group");
        let inner_json = groups.iter().find(|g| g["name"] == "Inner").expect("inner group");
        assert_eq!(outer_json["memberLayerIDs"].as_array().unwrap().len(), 2, "only direct members B/E");
        assert_eq!(inner_json["memberLayerIDs"].as_array().unwrap().len(), 2);
        assert_eq!(inner_json["parentID"], outer_json["id"]);
        assert_eq!(outer_json["colorHex"].as_str(), Some("#4A90E2"));
        assert_eq!(outer_json["opacity"].as_f64(), Some(0.75));
        assert_eq!(outer_json["visible"], Value::Bool(true));

        let imported = import("groups.sssp", &saved.bytes).expect("import");
        let top_names: Vec<&str> = imported.document.layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(top_names, vec!["A", "Outer", "F"]);
        let LayerContent::Group(outer) = &imported.document.layers[1].content else { panic!("outer group") };
        assert_eq!(imported.document.layers[1].label, LabelColor::Blue);
        assert_eq!(imported.document.layers[1].opacity, 0.75);
        let outer_names: Vec<&str> = outer.children.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(outer_names, vec!["B", "Inner", "E"]);
        assert!(!outer.children[0].visible, "B keeps visible=false");
        let LayerContent::Group(inner) = &outer.children[1].content else { panic!("inner group") };
        let inner_names: Vec<&str> = inner.children.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(inner_names, vec!["C", "D"]);
    }

    fn raster_layer(name: &str) -> Layer {
        let mut surface = Surface::new(PixelFormat::RGBA32F);
        let samples = vec![0.0f32; 8 * 8 * 4];
        surface
            .try_write_region(Rect { x0: 0, y0: 0, x1: 8, y1: 8 }, &samples)
            .expect("write 8x8");
        Layer::new(name, LayerContent::Raster(surface))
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

    #[test]
    fn legacy_unknown_adjustment_layers_are_rewritten_with_a_legal_inert_stack() {
        // A file saved by the old exporter: a local Curves layer was written as
        // `kind: "unknown", enabledKinds: []` with an empty payload.
        let mut project = photocraft_sssp::Project::new_document(8, 8, 16);
        project.metadata["layers"] = serde_json::json!([{
            "id": "pc-0", "name": "Curves 1", "type": "adjustment", "visible": true,
            "opacity": 1.0, "blendMode": "normal",
            "adjustment": { "kind": "unknown", "enabledKinds": [], "strengths": {}, "payload": {} }
        }]);
        project.metadata["layerOrder"] = serde_json::json!(["pc-0"]);
        project.metadata["activeLayerID"] = serde_json::json!("pc-0");
        let bytes = photocraft_sssp::write_bytes(&project).expect("write");
        let imported = import("legacy.sssp", &bytes).expect("import");
        assert!(matches!(
            imported.document.layers[0].content,
            LayerContent::Adjustment(Adjustment::Unsupported { .. })
        ));
        let saved = export(&imported.document, &photocraft_raster::Interrupt::NONE).expect("export");
        assert!(
            !saved.warnings.iter().any(|w| w.contains("unknown") || w.contains("saved empty")),
            "{:?}",
            saved.warnings
        );
        let output = photocraft_sssp::read_bytes(&saved.bytes).expect("re-read");
        let stack = &output.layers()[0]["adjustment"];
        assert!(
            c3_adjustment_kind_legal(stack["kind"].as_str().unwrap_or("")),
            "an old unknown stack must not be written back: {stack}"
        );
        assert_eq!(stack["enabledKinds"], serde_json::json!([]));
        assert!(output.layers()[0]["pc"]["adjustment"].is_object(), "the original record stays in pc");

        // Re-saving again stays legal instead of bouncing back to `unknown`.
        let again = import("legacy-again.sssp", &saved.bytes).expect("re-import");
        let saved_again = export(&again.document, &photocraft_raster::Interrupt::NONE).expect("re-export");
        let output_again = photocraft_sssp::read_bytes(&saved_again.bytes).expect("re-read again");
        assert!(c3_adjustment_kind_legal(output_again.layers()[0]["adjustment"]["kind"].as_str().unwrap_or("")));
    }

    #[test]
    fn imported_style_keeps_extra_effect_properties_from_pc() {
        let mut doc = Document::new("effect-extras", Size::new(8, 8), ColorMode::Rgb, SampleType::F32);
        let mut layer = raster_layer("style");
        layer.name = "Styled".into();
        layer.effects.items = vec![
            Effect::Stroke(StrokeFx {
                common: FxCommon { enabled: true, blend: BlendMode::Normal, opacity: 0.8 },
                size: 5.0,
                position: StrokePosition::Inside,
                paint: FxPaint::Color(Color::rgb(1.0, 0.0, 0.0)),
                overprint: true,
            }),
            Effect::DropShadow(Shadow {
                common: FxCommon { enabled: true, blend: BlendMode::Multiply, opacity: 0.4 },
                color: Color::rgb(0.0, 0.0, 0.0),
                angle: 120.0,
                use_global_light: true,
                distance: 8.0,
                spread: 0.25,
                size: 12.0,
                contour: Contour::Linear,
                anti_alias: false,
                noise: 0.25,
                knocks_out: true,
            }),
        ];
        doc.layers.push(layer);
        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        assert!(saved.warnings.iter().any(|w| w.contains("图层样式")), "{:?}", saved.warnings);
        let imported = import("effect-extras.sssp", &saved.bytes).expect("import");
        let restored = &imported.document.layers[0];
        let stroke = restored.effects.items.iter().find_map(|effect| match effect {
            Effect::Stroke(stroke) => Some(stroke),
            _ => None,
        }).expect("stroke");
        assert!(stroke.overprint, "overprint saved in pc.effects survives C3's style merge");
        assert_eq!(stroke.common.opacity, 0.8);
        assert_eq!(stroke.size, 5.0);
        let shadow = restored.effects.items.iter().find_map(|effect| match effect {
            Effect::DropShadow(shadow) => Some(shadow),
            _ => None,
        }).expect("shadow");
        assert!(shadow.use_global_light);
        assert!((shadow.noise - 0.25).abs() < 1e-6);
        assert!(shadow.knocks_out);
        assert!(!shadow.anti_alias);
        assert!((shadow.common.opacity - 0.4).abs() < 1e-6);
        assert_eq!(shadow.common.blend, BlendMode::Multiply);
    }

    #[test]
    fn pixelized_layers_restore_mask_and_effects_once() {
        let rect = Rect { x0: 0, y0: 0, x1: 8, y1: 8 };
        let half_mask = || {
            let mut surface = Surface::new(PixelFormat::GRAY8);
            surface
                .try_write_region(rect, &vec![0.5f32; 8 * 8])
                .expect("write mask");
            photocraft_doc::LayerMask { surface, enabled: true, linked: true, density: 1.0, feather: 0.0 }
        };
        let shadow = || Shadow {
            common: FxCommon { enabled: true, blend: BlendMode::Multiply, opacity: 0.4 },
            color: Color::rgb(0.0, 0.0, 0.0),
            angle: 120.0,
            use_global_light: false,
            distance: 1.0,
            spread: 0.0,
            size: 2.0,
            contour: Contour::Linear,
            anti_alias: true,
            noise: 0.0,
            knocks_out: false,
        };
        let square = || {
            photocraft_doc::Path::new(vec![photocraft_doc::vector::Subpath::polygon(&[
                (-2.0, -2.0), (10.0, -2.0), (10.0, 10.0), (-2.0, 10.0),
            ])])
        };

        let mut doc = Document::new("pixelized", Size::new(8, 8), ColorMode::Rgb, SampleType::F32);
        let mut fill = Layer::new("Fill", LayerContent::Fill(photocraft_doc::Fill::Solid(Color::rgb(1.0, 0.0, 0.0))));
        fill.mask = Some(half_mask());
        fill.effects.items = vec![Effect::DropShadow(shadow())];
        doc.layers.push(fill);

        let mut shape = Layer::new(
            "Shape",
            LayerContent::Shape(photocraft_doc::ShapeLayer {
                path: square(),
                fill: Some(photocraft_doc::Fill::Solid(Color::rgb(0.0, 1.0, 0.0))),
                cache: Some(solid_surface(0.0, 1.0, 0.0, 1.0)),
                ..Default::default()
            }),
        );
        shape.mask = Some(half_mask());
        shape.effects.items = vec![Effect::Stroke(StrokeFx {
            common: FxCommon { enabled: true, blend: BlendMode::Normal, opacity: 0.8 },
            size: 2.0,
            position: StrokePosition::Inside,
            paint: FxPaint::Color(Color::rgb(0.0, 0.0, 1.0)),
            overprint: false,
        })];
        doc.layers.push(shape);

        let mut text = Layer::new(
            "Text",
            LayerContent::Text(photocraft_doc::TextLayer {
                text: "Hi".into(),
                font_family: "Arial".into(),
                cache: Some(solid_surface(0.0, 0.0, 1.0, 1.0)),
                ..Default::default()
            }),
        );
        text.mask = Some(half_mask());
        doc.layers.push(text);

        let before: Vec<_> = doc.layers.iter().map(|layer| photocraft_compose::render_layer_in(&doc, layer, rect).px.clone()).collect();
        let saved = export(&doc, &photocraft_raster::Interrupt::NONE).expect("export");
        let imported = import("pixelized.sssp", &saved.bytes).expect("import");

        let restored_fill = &imported.document.layers[0];
        assert!(matches!(restored_fill.content, LayerContent::Fill(_)));
        assert!(restored_fill.mask.is_some(), "Fill is editable again and keeps its mask");
        assert!(restored_fill.effects.items.iter().any(|effect| matches!(effect, Effect::DropShadow(_))));
        let after_fill = photocraft_compose::render_layer_in(&imported.document, restored_fill, rect);
        for (a, b) in before[0].iter().zip(after_fill.px.iter()) {
            assert!(a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 0.02), "fill masked+styled pixels differ: {a:?} vs {b:?}");
        }

        let restored_shape = &imported.document.layers[1];
        let LayerContent::Shape(shape_content) = &restored_shape.content else { panic!("shape restored") };
        assert!(shape_content.cache.is_some(), "the cache is re-rendered from the vector path");
        assert!(restored_shape.mask.is_some());
        assert!(restored_shape.effects.items.iter().any(|effect| matches!(effect, Effect::Stroke(_))));
        let after_shape = photocraft_compose::render_layer_in(&imported.document, restored_shape, rect);
        for (a, b) in before[1].iter().zip(after_shape.px.iter()) {
            assert!(a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 0.02), "shape masked+styled pixels differ: {a:?} vs {b:?}");
        }

        let restored_text = &imported.document.layers[2];
        assert!(matches!(restored_text.content, LayerContent::Raster(_)));
        assert!(restored_text.mask.is_none(), "text pixels already contain the mask; restoring it would apply it twice");
        let after_text = photocraft_compose::render_layer_in(&imported.document, restored_text, rect);
        for (a, b) in before[2].iter().zip(after_text.px.iter()) {
            assert!(a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 0.02), "text masked pixels differ: {a:?} vs {b:?}");
        }
    }
}
