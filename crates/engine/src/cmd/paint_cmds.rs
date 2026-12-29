//! Paint helpers: Paint Bucket and Gradient tool.

use photocraft_algo::lasso_fill::{Coverage, LassoFillMode, coverage};
use photocraft_algo::paint::{
    FillMode, FillScreen, GradientShape, bucket_fill_inks_screened, bucket_fill_region_inks_screened, enclose_fill_screened, lasso_fill_screened, paint_gradient,
};
use photocraft_paint::halftone::{Halftone, HalftoneMask};
use photocraft_paint::rng::{rand_signed, stream};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, blend_from_str};
use crate::presets::gradients;
use crate::{EngineError, Result, Session};

fn f(p: &Value, k: &str, d: f32) -> f32 {
    p.get(k).and_then(Value::as_f64).map_or(d, |v| v as f32)
}
fn b(p: &Value, k: &str, d: bool) -> bool {
    p.get(k).and_then(Value::as_bool).unwrap_or(d)
}
fn color(v: Option<&Value>, d: [f32; 4]) -> [f32; 4] {
    match v {
        Some(Value::Array(a)) if a.len() >= 3 => {
            let c: Vec<f32> = a.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect();
            [c[0], c[1], c[2], c.get(3).copied().unwrap_or(1.0)]
        }
        Some(Value::String(h)) => {
            let h = h.trim_start_matches('#');
            let c = |i: usize| h.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok()).map(|v| f32::from(v) / 255.0);
            match (c(0), c(2), c(4)) {
                (Some(r), Some(g), Some(b)) => [r, g, b, c(6).unwrap_or(1.0)],
                _ => d,
            }
        }
        _ => d,
    }
}
fn point(p: &Value, k: &str) -> Option<(f32, f32)> {
    let a = p.get(k)?.as_array()?;
    Some((a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32))
}

/// `opacity` (1..100 %) as a coverage in 0.01..=1, clamped like the Magic Eraser's: a value
/// above 1 would overshoot the blend (#4167).
fn opacity(p: &Value, cmd: &str) -> Result<f32> {
    Ok(crate::eraser_cmds::number(p, cmd, "opacity", 100.0, 1.0..=100.0)? as f32 / 100.0)
}

/// A fill's optional halftone screen (the options bar's 网点 mode): a brush's halftone settings,
/// read on their own (no other brush parameter applies). The screen strength is not used — a fill
/// prints the full screen; its Opacity is the screen's tone (dot size), like a halftone brush's.
fn fill_halftone(p: &Value, cmd: &str) -> Result<Option<HalftoneMask>> {
    let Some(v) = p.get("halftone").filter(|v| !v.is_null()) else { return Ok(None) };
    let h: Halftone = serde_json::from_value(v.clone())
        .map_err(|e| EngineError::BadParams { cmd: cmd.into(), msg: format!("bad `halftone`: {e}") })?;
    if !h.enabled {
        return Ok(None);
    }
    Ok(HalftoneMask::new(&Halftone { strength: 100.0, ..h }))
}

/// Applies an optional screen to a fill's ink coverage; with no screen the coverage is unchanged.
fn screen_fill(mask: Option<HalftoneMask>) -> impl Fn(f32, i32, i32) -> f32 + Sync {
    move |coverage: f32, x: i32, y: i32| match &mask {
        Some(m) => m.apply(coverage, x, y),
        None => coverage,
    }
}

/// The Paint Bucket's `mode`: a blend mode (not Pass Through, a group's) or `clear`.
fn fill_mode(p: &Value, cmd: &str) -> Result<FillMode> {
    let bad = |msg: String| EngineError::BadParams { cmd: cmd.into(), msg };
    match p.get("mode") {
        None | Some(Value::Null) => Ok(FillMode::Blend(photocraft_color::BlendMode::Normal)),
        Some(Value::String(m)) if m.eq_ignore_ascii_case("clear") => Ok(FillMode::Clear),
        Some(Value::String(m)) => blend_from_str(m)
            .filter(|m| *m != photocraft_color::BlendMode::PassThrough)
            .map(FillMode::Blend)
            .ok_or_else(|| bad(format!("unknown blend mode `{m}`"))),
        Some(v) => Err(bad(format!("`mode` must be a blend mode name or `clear`, not {v}"))),
    }
}

fn bucket(s: &mut Session, p: &Value) -> Result<Value> {
    let fg = s.tools.foreground;
    let c = color(p.get("color"), fg);
    let (x, y) = (f(p, "x", 0.0).floor() as i32, f(p, "y", 0.0).floor() as i32);
    let (tol, contiguous, aa) = (f(p, "tolerance", 32.0), b(p, "contiguous", true), b(p, "antiAlias", true));
    let opacity = opacity(p, "paint.bucket")?;
    let mode = fill_mode(p, "paint.bucket")?;
    let screen = screen_fill(fill_halftone(p, "paint.bucket")?);
    let screen_ref: FillScreen<'_> = &screen;
    let all = b(p, "sampleAllLayers", false) && crate::channel_cmds::target_of(p) == crate::channel_cmds::Target::Pixels;
    // Other visible layers can define the region, but the fill still writes only to the target.
    let region = if all {
        let (area, img) = crate::selection_cmds::sample_rgba8(s, true)?;
        let region = photocraft_algo::selection::wand_region(&img, area, (x, y), tol, contiguous, aa);
        drop(img);
        region
    } else {
        None
    };
    // Fill source: foreground colour (default) or a pattern (the Paint Bucket "Fill" dropdown).
    let source = p.get("contents").or_else(|| p.get("source")).and_then(Value::as_str).unwrap_or("foreground");
    let pattern = if source == "pattern" {
        let pat = crate::pattern_cmds::resolve_param(s, "paint.bucket", p)?;
        let tile = photocraft_compose::pattern::Tile::new(&pat)
            .ok_or_else(|| EngineError::BadParams { cmd: "paint.bucket".into(), msg: "the pattern is empty or too large to paint".into() })?;
        let (scale, angle, _, phase) = crate::pattern_cmds::placement("paint.bucket", p)?;
        Some((tile, scale, angle, phase))
    } else {
        None
    };
    // A foreground picked as CMYK fills a CMYK document with the picked inks (#4196).
    let inks = s.tools.picked_cmyk([c[0], c[1], c[2]]).filter(|_| c[3] >= 1.0 && pattern.is_none());
    let layer = if p.get("layer").is_some() { Some(crate::commands::layer_param(s, p)?) } else { s.active().and_then(|st| st.active_layer) };
    let filled = s.edit("Paint Bucket", |doc, _| {
        let area = doc.bounds();
        let sel = doc.selection.clone();
        let (surf, lock) = crate::channel_cmds::target_surface(doc, layer, p)?;
        let ok = if all && region.is_none() {
            false
        } else if let Some((tile, scale, angle, phase)) = &pattern {
            // Render the pattern over the canvas once, then sample it at each filled pixel.
            let place = photocraft_compose::pattern::Placement::new(photocraft_geom::Rect::EMPTY, false, *phase, *scale, *angle);
            let rendered = photocraft_compose::pattern::render(tile, &place, area);
            let w = area.width() as usize;
            let src = |px: i32, py: i32| rendered[(py - area.y0) as usize * w + (px - area.x0) as usize];
            if let Some(region) = &region {
                bucket_fill_region_inks_screened(surf, region, opacity, sel.as_ref(), lock, src, None, mode, Some(screen_ref));
                true
            } else {
                bucket_fill_inks_screened(surf, area, (x, y), tol, contiguous, aa, opacity, sel.as_ref(), lock, src, None, mode, Some(screen_ref))
            }
        } else if let Some(region) = &region {
            bucket_fill_region_inks_screened(surf, region, opacity, sel.as_ref(), lock, |_, _| c, inks, mode, Some(screen_ref));
            true
        } else {
            bucket_fill_inks_screened(surf, area, (x, y), tol, contiguous, aa, opacity, sel.as_ref(), lock, |_, _| c, inks, mode, Some(screen_ref))
        };
        surf.prune();
        Ok(ok)
    })?;
    Ok(json!({ "filled": filled }))
}

fn gradient(s: &mut Session, p: &Value) -> Result<Value> {
    let from = point(p, "from").ok_or_else(|| EngineError::BadParams { cmd: "paint.gradient".into(), msg: "missing from".into() })?;
    let to = point(p, "to").ok_or_else(|| EngineError::BadParams { cmd: "paint.gradient".into(), msg: "missing to".into() })?;
    let shape = match p.get("style").and_then(Value::as_str).unwrap_or("linear") {
        "radial" => GradientShape::Radial,
        "angle" => GradientShape::Angle,
        "reflected" => GradientShape::Reflected,
        "diamond" => GradientShape::Diamond,
        _ => GradientShape::Linear,
    };
    let (fg, bg) = (s.tools.foreground, s.tools.background);
    // A preset (`gradient`), explicit `stops`, or the current gradient (Gradients panel); the
    // legacy `colors` list spaces its colours evenly. Explicit `transparency` applies to all.
    let stops: Vec<(f32, [f32; 4])> = match gradients::tool_stops(s, p)? {
        Some(st) => st,
        None => {
            let colors: Vec<[f32; 4]> =
                p.get("colors").and_then(Value::as_array).map(|a| a.iter().map(|v| color(Some(v), fg)).collect()).unwrap_or_else(|| vec![fg, bg]);
            let n = colors.len();
            let cs = colors.into_iter().enumerate().map(|(i, c)| (if n > 1 { i as f32 / (n - 1) as f32 } else { 0.0 }, c)).collect();
            gradients::apply_opacity(cs, &gradients::transparency_param(p, "paint.gradient")?.unwrap_or_default())
        }
    };
    // Photoshop's interpolation (`method`, with `smoothness` 0..=100, default 100) baked into dense
    // stops, as for Gradient Overlay: Photoshop 27.11's Classic black → white is 0.037 at t = 1/16
    // where straight stops give 0.0625.
    let stops = match p.get("method").and_then(Value::as_str).and_then(photocraft_io::GradientMethod::from_name) {
        Some(m) if stops.len() >= 2 => {
            let colors = stops.iter().map(|(t, c)| (*t, photocraft_color::Color::rgba(c[0], c[1], c[2], c[3]))).collect();
            let mids = vec![0.5; stops.len() - 1];
            photocraft_io::bake_gradient(colors, &mids, (f(p, "smoothness", 100.0) / 100.0).clamp(0.0, 1.0), m)
                .into_iter()
                .map(|(t, c)| {
                    let rgb = c.to_rgb();
                    (t, [rgb[0], rgb[1], rgb[2], c.alpha])
                })
                .collect()
        }
        _ => stops,
    };
    let reverse = b(p, "reverse", false);
    let opacity = opacity(p, "paint.gradient")?;
    let blend = p.get("mode").and_then(Value::as_str).and_then(blend_from_str).unwrap_or(photocraft_color::BlendMode::Normal);
    let dither = b(p, "dither", true); // Photoshop dithers gradients by default (reduces banding).
    let layer = if p.get("layer").is_some() { Some(crate::commands::layer_param(s, p)?) } else { s.active().and_then(|st| st.active_layer) };
    s.edit("Gradient", |doc, _| {
        let sel = doc.selection.clone();
        let area = sel.as_ref().map(|m| m.content_bounds()).filter(|r| !r.is_empty()).unwrap_or_else(|| doc.bounds()).intersect(&doc.bounds());
        let (surf, lock) = crate::channel_cmds::target_surface(doc, layer, p)?;
        paint_gradient(surf, area, from, to, shape, &stops, reverse, opacity, blend, dither, sel.as_ref(), lock);
        Ok(())
    })?;
    Ok(Value::Null)
}

/// The Lasso Fill's outline: `[[x, y], …]` in document pixels, at least three points.
fn lasso_points(p: &Value) -> Result<Vec<(f32, f32)>> {
    let bad = |msg: &str| EngineError::BadParams { cmd: "paint.lassoFill".into(), msg: msg.into() };
    let a = p.get("points").and_then(Value::as_array).ok_or_else(|| bad("missing points"))?;
    let mut out = Vec::with_capacity(a.len());
    for v in a {
        let pair = v.as_array().filter(|b| b.len() >= 2).ok_or_else(|| bad("points must be [x, y] pairs"))?;
        let (x, y) = (
            pair[0].as_f64().ok_or_else(|| bad("points must be [x, y] numbers"))? as f32,
            pair[1].as_f64().ok_or_else(|| bad("points must be [x, y] numbers"))? as f32,
        );
        if x.is_finite() && y.is_finite() {
            out.push((x, y));
        }
    }
    if out.len() < 3 {
        return Err(bad("a lasso needs at least three points"));
    }
    Ok(out)
}

fn rgb_to_hsv(c: [f32; 3]) -> [f32; 3] {
    let mx = c[0].max(c[1]).max(c[2]);
    let mn = c[0].min(c[1]).min(c[2]);
    let d = mx - mn;
    let h = if d <= 0.0 {
        0.0
    } else if mx == c[0] {
        ((c[1] - c[2]) / d).rem_euclid(6.0)
    } else if mx == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    } / 6.0;
    [h, if mx > 0.0 { d / mx } else { 0.0 }, mx]
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h6 = h.rem_euclid(1.0) * 6.0;
    let i = h6.floor();
    let f = h6 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match i as i32 {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// C3's 柳叶笔 colour jitter, once per stroke: hue ±180°, saturation ±45 and value ±35
/// (of 255), all scaled by the jitter strength.
fn jittered_color(c: [f32; 4], amount: f32, seed: u64) -> [f32; 4] {
    if amount <= 0.0 {
        return c;
    }
    let [h, s, v] = rgb_to_hsv([c[0], c[1], c[2]]);
    let dh = rand_signed(seed, 0, stream::HUE) * 0.5 * amount;
    let ds = rand_signed(seed, 0, stream::SAT) * (45.0 / 255.0) * amount;
    let dv = rand_signed(seed, 0, stream::BRIGHT) * (35.0 / 255.0) * amount;
    let [r, g, b] = hsv_to_rgb(h + dh, (s + ds).clamp(0.0, 1.0), (v + dv).clamp(0.0, 1.0));
    [r, g, b, c[3]]
}

fn lasso_fill(s: &mut Session, p: &Value) -> Result<Value> {
    lasso_fill_impl(s, p, None)
}

/// Paints the mask the UI's tile cache already rasterized. This is C3's release path: the exact
/// previewed coverage is merged into the layer, with no second rasterization of the outline.
pub fn paint_lasso_fill_cached(s: &mut Session, p: &Value, coverage: &Coverage) -> Result<Value> {
    lasso_fill_impl(s, p, Some(coverage))
}

fn lasso_fill_impl(s: &mut Session, p: &Value, cached: Option<&Coverage>) -> Result<Value> {
    let fg = s.tools.foreground;
    let points = lasso_points(p)?;
    let mode = match p.get("fillMode").and_then(Value::as_str).unwrap_or("interlace") {
        "expand" => LassoFillMode::Expand,
        _ => LassoFillMode::Interlace,
    };
    let opacity = opacity(p, "paint.lassoFill")?;
    let fill_mode = fill_mode(p, "paint.lassoFill")?;
    let screen = screen_fill(fill_halftone(p, "paint.lassoFill")?);
    let screen_ref: FillScreen<'_> = &screen;
    let strength = (crate::eraser_cmds::number(p, "paint.lassoFill", "strength", 100.0, 0.0..=100.0)? as f32 / 100.0).clamp(0.0, 1.0);
    let jitter = (crate::eraser_cmds::number(p, "paint.lassoFill", "colorJitter", 0.0, 0.0..=100.0)? as f32 / 100.0).clamp(0.0, 1.0);
    let seed = p.get("seed").and_then(Value::as_u64).unwrap_or(0);
    let c = jittered_color(color(p.get("color"), fg), jitter, seed);
    let layer = if p.get("layer").is_some() { Some(crate::commands::layer_param(s, p)?) } else { s.active().and_then(|st| st.active_layer) };
    let filled = s.edit("Lasso Fill", |doc, _| {
        let sel = doc.selection.clone();
        let generated;
        let cov = match cached {
            Some(cov) => cov,
            None => {
                let Some(cov) = coverage(&points, doc.bounds(), mode) else {
                    return Ok(false);
                };
                generated = cov;
                &generated
            }
        };
        let (surf, lock) = crate::channel_cmds::target_surface(doc, layer, p)?;
        lasso_fill_screened(surf, cov, opacity, sel.as_ref(), lock, c, fill_mode, strength, Some(screen_ref));
        surf.prune();
        Ok(true)
    })?;
    Ok(json!({ "filled": filled }))
}

/// The Enclose & Fill lasso outline: `[[x, y], …]` in document pixels, at least three points.
fn enclose_points(p: &Value) -> Result<Vec<[f64; 2]>> {
    let bad = |msg: &str| EngineError::BadParams { cmd: "paint.encloseFill".into(), msg: msg.into() };
    let a = p.get("points").and_then(Value::as_array).ok_or_else(|| bad("missing points"))?;
    let mut out = Vec::with_capacity(a.len());
    for v in a {
        let pair = v.as_array().filter(|b| b.len() >= 2).ok_or_else(|| bad("points must be [x, y] pairs"))?;
        let (x, y) = (
            pair[0].as_f64().ok_or_else(|| bad("points must be [x, y] numbers"))?,
            pair[1].as_f64().ok_or_else(|| bad("points must be [x, y] numbers"))?,
        );
        if x.is_finite() && y.is_finite() {
            out.push([x, y]);
        }
    }
    if out.len() < 3 {
        return Err(bad("a lasso needs at least three points"));
    }
    Ok(out)
}

/// Enclose & Fill (包围填充), ported from GrazySAI: a freehand lasso whose interior is filled,
/// bounded by the line art under the outline (gaps up to `closeGap` are bridged).
fn enclose_fill(s: &mut Session, p: &Value) -> Result<Value> {
    use photocraft_algo::enclose_fill::{EncloseFillOptions, EncloseTarget, ReferMode};
    let cmd = "paint.encloseFill";
    let fg = s.tools.foreground;
    let c = color(p.get("color"), fg);
    let points = enclose_points(p)?;
    let target = if b(p, "unfilledOnly", false) { EncloseTarget::UnfilledOnly } else { EncloseTarget::AllEnclosed };
    let all = b(p, "sampleAllLayers", false) && crate::channel_cmds::target_of(p) == crate::channel_cmds::Target::Pixels;
    let opts = EncloseFillOptions {
        refer: if all { ReferMode::AllVisible } else { ReferMode::Active },
        target,
        tolerance: crate::eraser_cmds::number(p, cmd, "tolerance", 32.0, 0.0..=255.0)?.round() as u8,
        close_gap: crate::eraser_cmds::number(p, cmd, "closeGap", 10.0, 0.0..=40.0)?.round() as u32,
        area_scale: crate::eraser_cmds::number(p, cmd, "areaScale", 1.0, -20.0..=20.0)?.round() as i32,
        anti_alias: b(p, "antiAlias", true),
        opacity: opacity(p, cmd)?,
        erase: b(p, "erase", false),
        clip: b(p, "clip", true),
    }
    .normalized();
    let layer = if p.get("layer").is_some() { Some(crate::commands::layer_param(s, p)?) } else { s.active().and_then(|st| st.active_layer) };
    let filled = s.edit("Enclose & Fill", |doc, _| {
        let screen = screen_fill(fill_halftone(p, cmd)?);
        let screen_ref: FillScreen<'_> = &screen;
        let bounds = doc.bounds();
        let Some(rect) = photocraft_algo::enclose_fill::enclose_work_rect(&points, &opts, bounds.width().max(0) as u32, bounds.height().max(0) as u32) else {
            return Ok(false);
        };
        let area = photocraft_geom::Rect::new(bounds.x0 + rect.x, bounds.y0 + rect.y, bounds.x0 + rect.x + rect.w as i32, bounds.y0 + rect.y + rect.h as i32);
        // Reference pixels inside the work rectangle. With Sample All Layers the boundary is read
        // from the other visible layers' composite, leaving out the target layer itself (so paint
        // already on the target never becomes a barrier, as in GrazySAI's reference-layer mode).
        let ref_rgba: Vec<[u8; 4]> = if opts.refer == ReferMode::AllVisible {
            let pixels = crate::channel_cmds::target_of(p) == crate::channel_cmds::Target::Pixels;
            let saved = if pixels { layer.and_then(|id| doc.layer_mut(id).map(|l| (id, l.visible))) } else { None };
            if let Some((id, _)) = saved {
                if let Some(l) = doc.layer_mut(id) {
                    l.visible = false;
                }
            }
            let buf = photocraft_compose::render(doc, area);
            if let Some((id, visible)) = saved {
                if let Some(l) = doc.layer_mut(id) {
                    l.visible = visible;
                }
            }
            buf.px.iter().map(|q| q.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)).collect()
        } else {
            let target: &photocraft_raster::Surface = crate::channel_cmds::read_target_surface(doc, layer, p)?;
            let mut px = vec![[0u8; 4]; rect.len()];
            target.read_rgba8_into(area, &mut px);
            px
        };
        // The target surface's own alpha, for "unfilled only".
        let active_alpha: Vec<u8> = if opts.target == EncloseTarget::UnfilledOnly {
            if opts.refer == ReferMode::Active {
                ref_rgba.iter().map(|q| q[3]).collect()
            } else {
                let target: &photocraft_raster::Surface = crate::channel_cmds::read_target_surface(doc, layer, p)?;
                let mut px = vec![[0u8; 4]; rect.len()];
                target.read_rgba8_into(area, &mut px);
                px.iter().map(|q| q[3]).collect()
            }
        } else {
            Vec::new()
        };
        let Some(work) = photocraft_algo::enclose_fill::prepare_work_data(rect, ref_rgba, active_alpha, &points, None, &opts) else {
            return Ok(false);
        };
        let Some(cov) = photocraft_algo::enclose_fill::build_coverage_cpu(&work, &opts) else {
            return Ok(false);
        };
        let sel = if opts.clip { doc.selection.clone() } else { None };
        let (surf, lock) = crate::channel_cmds::target_surface(doc, layer, p)?;
        enclose_fill_screened(surf, area, &cov, opts.opacity, sel.as_ref(), lock, c, opts.erase, Some(screen_ref));
        surf.prune();
        Ok(true)
    })?;
    Ok(json!({ "filled": filled }))
}

/// Paint helper command specs.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "paint.bucket",
            label: "Paint Bucket",
            menu: &[],
            shortcut: None,
            params: r##"{"x":px,"y":px,"tolerance":0..255=32,"contiguous":bool=true,"antiAlias":bool=true,"sampleAllLayers":bool=false,"contents":"foreground|pattern"="foreground","color":"#rrggbb"=foreground,"pattern":id|name (contents=pattern),"scale":%=100,"angle":deg,"opacity":1..100=100 (in halftone mode it is the screen's tone: dot size),"mode":"normal|multiply|…|clear (erases the filled area)"="normal","halftone":{…brush Halftone settings…}? (网点 fill: only the halftone parameters apply, strength is not used; omitted=solid),"target":"pixels"|"mask"|"filterMask"|"quickMask"|{"channel":i}=Channels panel target}"##,
            enabled: crate::commands::has_paintable,
            run: bucket,
            journal: true,
        },
        CommandSpec {
            id: "paint.lassoFill",
            label: "Lasso Fill",
            menu: &[],
            shortcut: None,
            params: r##"{"points":[[x,y],…] (at least 3, document pixels),"fillMode":"interlace|expand"="interlace" (C3's 交错/扩张),"opacity":1..100=100 (in halftone mode it is the screen's tone: dot size),"mode":"normal|multiply|…|clear"="normal","strength":0..100=100 (blend strength),"colorJitter":0..100=0,"color":"#rrggbb"=foreground,"seed":int=0,"halftone":{…brush Halftone settings…}? (网点 fill: only the halftone parameters apply, strength is not used; omitted=solid),"target":"pixels"|"mask"|"filterMask"|"quickMask"|{"channel":i}=Channels panel target}"##,
            enabled: crate::commands::has_paintable,
            run: lasso_fill,
            journal: true,
        },
        CommandSpec {
            id: "paint.encloseFill",
            label: "Enclose & Fill",
            menu: &[],
            shortcut: None,
            params: r##"{"points":[[x,y],…] (at least 3, document pixels),"tolerance":0..255=32,"closeGap":0..40=10,"areaScale":-20..20=1,"antiAlias":bool=true,"opacity":1..100=100 (in halftone mode it is the screen's tone: dot size),"erase":bool=false,"unfilledOnly":bool=false,"sampleAllLayers":bool=false (boundaries from the other visible layers; the target layer is left out),"clip":bool=true,"color":"#rrggbb"=foreground,"halftone":{…brush Halftone settings…}? (网点 fill: only the halftone parameters apply, strength is not used; omitted=solid),"target":"pixels"|"mask"|"filterMask"|"quickMask"|{"channel":i}=Channels panel target}"##,
            enabled: crate::commands::has_paintable,
            run: enclose_fill,
            journal: true,
        },
        CommandSpec {
            id: "paint.gradient",
            label: "Gradient",
            menu: &[],
            shortcut: None,
            params: r##"{"from":[x,y],"to":[x,y],"style":"linear|radial|angle|reflected|diamond"="linear","colors":["#rrggbb",…]? (evenly spaced),"gradient":preset name?,"stops":[[t,"#rrggbb"|"foreground"|"background"],…]?,"transparency":[[t,0..100],…]? (default: the current gradient, see gradient.presets.select),"method":"classic|perceptual|linear|smooth"? (Photoshop's interpolation; omitted: straight stops),"smoothness":0..100=100,"reverse":bool=false,"dither":bool=true,"opacity":1..100=100,"mode":"normal|multiply|…"="normal","target":"pixels"|"mask"|"filterMask"|"quickMask"|{"channel":i}=Channels panel target}"##,
            enabled: crate::commands::has_paintable,
            run: gradient,
            journal: true,
        },
    ]
}

#[cfg(test)]
mod tests;
