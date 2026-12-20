//! Importing Photoshop preset files.
//!
//! - `brush.presets.importAbr` adds the presets of an `.abr` file (v1, v2, v6+) to the brush
//!   library as one group named after the file, with the file's own folders nested inside it
//!   as Photoshop does (Brushes panel › Import Brushes…, Preset Manager). Parsing lives in
//!   `photocraft-psd` (`abr`), the mapping onto [`BrushSettings`] in `photocraft-io` (`abr_map`).
//! - `brush.presets.importImage` turns an image file (anything File › Open reads: PNG, JPEG,
//!   TIFF, PSD…) into a sampled-tip brush preset, as Edit › Define Brush Preset does with a
//!   selection: dark pixels paint, white and transparent ones don't (TOOL-213-12).
//! - `gradient.presets.importGrd` adds the gradients of a `.grd` file (version 5) to the
//!   Gradients panel as one group.
//!
//! [`BrushSettings`]: photocraft_paint::BrushSettings

use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::{EngineError, Result, Session};

fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

fn always(_: &Session) -> std::result::Result<(), String> {
    Ok(())
}

/// Largest accepted file (Photoshop's biggest bundled sets are well under this).
pub const MAX_FILE_BYTES: u64 = 512 << 20;
/// Largest accepted `.abr` file: brush libraries of large sampled tips outgrow [`MAX_FILE_BYTES`].
/// Tied to the decoder's sample budget (1 GiB, 512 MiB on 32-bit targets) so it never refuses
/// what this accepts.
pub const MAX_ABR_FILE_BYTES: u64 = photocraft_psd::abr::MAX_TOTAL_BYTES as u64;

/// File bytes from `data` (base64) or `path`, plus a default group name.
pub(crate) fn file_bytes(p: &Value, cmd: &str, what: &str) -> Result<(Vec<u8>, String)> {
    file_bytes_limited(p, cmd, what, MAX_FILE_BYTES)
}

/// Load preset bytes with a format-specific limit; `data` takes precedence over `path`.
/// Inline base64 returns an empty group name; a file returns its filename stem.
/// The encoded-length check bounds base64 allocation, then decoded length is checked exactly.
/// File reads are capped at `max_bytes + 1` so growth after the metadata check is still rejected.
/// This helper does not authorize paths; automation callers must enforce their workspace policy.
pub(crate) fn file_bytes_limited(p: &Value, cmd: &str, what: &str, max_bytes: u64) -> Result<(Vec<u8>, String)> {
    if let Some(d) = p.get("data") {
        let s = d.as_str().ok_or_else(|| bad(cmd, "`data` must be a base64 string"))?;
        if s.len() as u64 > max_bytes / 3 * 4 + 4 {
            return Err(bad(cmd, "`data` is too large"));
        }
        let bytes = photocraft_paint::tile::b64_decode(s).ok_or_else(|| bad(cmd, "`data` is not valid base64"))?;
        if bytes.len() as u64 > max_bytes {
            return Err(bad(cmd, "`data` is too large"));
        }
        return Ok((bytes, String::new()));
    }
    let path =
        p.get("path").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or_else(|| bad(cmd, format!("give `path` ({what}) or `data` (base64)")))?;
    let len = std::fs::metadata(path).map_err(|e| EngineError::Other(format!("{path}: {e}")))?.len();
    if len > max_bytes {
        return Err(bad(cmd, format!("{path}: file too large ({len} bytes)")));
    }
    let file = std::fs::File::open(path).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
    let bytes = read_preset_bytes(file, cmd, path, max_bytes)?;
    let stem = std::path::Path::new(path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    Ok((bytes, stem))
}

/// Bound the actual stream independently of metadata, which can become stale before reading.
/// One extra byte distinguishes an exact-limit file from an oversized or growing input.
fn read_preset_bytes(reader: impl std::io::Read, cmd: &str, path: &str, max_bytes: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    reader.take(max_bytes.saturating_add(1)).read_to_end(&mut bytes).map_err(|error| EngineError::Other(format!("{path}: {error}")))?;
    if bytes.len() as u64 > max_bytes {
        return Err(bad(cmd, format!("{path}: file too large")));
    }
    Ok(bytes)
}

/// The preset names in use, for naming new presets.
pub(crate) struct UniqueNames {
    /// Every name in use, normalized according to the comparison mode.
    taken: std::collections::HashSet<String>,
    /// The next number to try for each normalized repeated name.
    next: std::collections::HashMap<String, usize>,
    exact: bool,
}

impl UniqueNames {
    pub(crate) fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        UniqueNames { taken: names.into_iter().map(str::to_ascii_lowercase).collect(), next: std::collections::HashMap::new(), exact: false }
    }

    pub(crate) fn new_exact<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        UniqueNames { taken: names.into_iter().map(str::to_string).collect(), next: std::collections::HashMap::new(), exact: true }
    }

    /// A name not in use under the selected comparison mode: `name`, `name 2`, `name 3`… It is in use from then on.
    pub(crate) fn unique(&mut self, name: &str) -> String {
        let key = if self.exact { name.to_string() } else { name.to_ascii_lowercase() };
        if self.taken.insert(key.clone()) {
            return name.to_string();
        }
        // Resume numbering per name, so a file of identical names stays linear.
        let from = self.next.get(&key).copied().unwrap_or(2);
        let i = (from..).find(|i| !self.taken.contains(&format!("{key} {i}"))).unwrap_or(from);
        self.taken.insert(format!("{key} {i}"));
        self.next.insert(key, i + 1);
        format!("{name} {i}")
    }
}

fn import_abr(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "brush.presets.importAbr";
    let label = "Import Brushes";
    // A background job when started with `Session::start` (#210): reading and decoding the
    // file run on a worker, cancellable before each brush; the library changes on apply.
    let params = p.clone();
    // Only the keys the apply step reads: `data` can be a ~1.3 GiB base64 string.
    let params_apply = json!({ "replace": p.get("replace"), "select": p.get("select") });
    crate::jobs::run(
        s,
        label,
        false,
        move |ctx| {
            ctx.progress(0.0, "Importing brushes");
            let p = &params;
            let (bytes, stem) = file_bytes_limited(p, cmd, ".abr file", MAX_ABR_FILE_BYTES)?;
            let group = match p.get("group") {
                Some(v) => v.as_str().map(str::trim).filter(|g| !g.is_empty()).ok_or_else(|| bad(cmd, "`group` must be a non-empty string"))?.to_string(),
                None if !stem.is_empty() => stem,
                None => "Imported Brushes".to_string(),
            };
            ctx.check()?;
            let imp = ctx
                .stage(0.05, 1.0, "Importing brushes", |ctl| photocraft_io::abr_map::read_abr_with(&bytes, &group, ctl))
                .map_err(|e| if ctx.cancelled() { EngineError::Cancelled } else { bad(cmd, e) })?;
            Ok((group, imp))
        },
        move |s, (group, imp)| add_abr_presets(s, &params_apply, group, imp),
    )
}

/// `name`, or `name (2)`, `name (3)`… when `taken` says it is in use.
fn free_group(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    (2..=u32::MAX).map(|i| format!("{name} ({i})")).find(|g| !taken(g)).unwrap_or_else(|| name.to_string())
}

/// Every brush format PhotoCraft reads besides `.abr`: Procreate, Krita, GIMP, MyPaint, SAI2,
/// 天生会画, MediBang, Corel Painter, CLIP STUDIO PAINT and Photoshop tool presets.
fn import_brush_file(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "brush.presets.importBrushFile";
    let label = "Import Brushes";
    let params = p.clone();
    let params_apply = json!({ "replace": p.get("replace"), "select": p.get("select") });
    crate::jobs::run(
        s,
        label,
        false,
        move |ctx| {
            ctx.progress(0.0, "Importing brushes");
            let p = &params;
            let (bytes, stem) = file_bytes_limited(p, cmd, "brush file", MAX_ABR_FILE_BYTES)?;
            let file_name = p.get("fileName").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).map(str::to_string).unwrap_or(stem.clone());
            let group = match p.get("group") {
                Some(v) => v.as_str().map(str::trim).filter(|g| !g.is_empty()).ok_or_else(|| bad(cmd, "`group` must be a non-empty string"))?.to_string(),
                None if !stem.is_empty() => stem,
                None => "Imported Brushes".to_string(),
            };
            ctx.check()?;
            let imp = ctx
                .stage(0.05, 1.0, "Importing brushes", |ctl| photocraft_io::brush_import::read_any_with(&bytes, &file_name, &group, ctl))
                .map_err(|e| if ctx.cancelled() { EngineError::Cancelled } else { bad(cmd, e) })?;
            Ok((group, imp))
        },
        move |s, (group, imp)| add_brush_import(s, &params_apply, group, imp),
    )
}

/// Make the first of `names` the current brush when the request asked for it (`select`).
fn select_imported(s: &mut Session, p: &Value, names: &[String], cmd: &str) -> Result<()> {
    if p.get("select").and_then(Value::as_bool).unwrap_or(false)
        && let Some(first) = names.first()
        && let Some(pr) = photocraft_paint::presets::find(&s.tools.presets, first)
    {
        let mut b = pr.brush.clone().picked_over(&s.tools.brush);
        b.opacity = b.opacity.max(0.01);
        s.load_brush_tips(&mut b).map_err(|e| bad(cmd, e))?;
        s.tools.brush = b;
        s.tools.brush_changed();
    }
    Ok(())
}

/// Merge presets from a shared `.pcpresets` pack into the library, directly overwriting:
///
/// - a preset whose internal `id` already belongs to one of the user's presets replaces that
///   preset in place (same slot, so the library order stays): importing a newer share, or the
///   same pack again, updates it instead of adding a second copy;
/// - a preset whose name is held by one of the user's presets with a different id is an edited
///   copy (changing a preset's settings gives it a new id): the edited preset is kept and the
///   incoming copy is skipped, so it is neither overwritten nor duplicated;
/// - anything else is added; a name that clashes with a built-in (or another group) is numbered.
///
/// `group`: when given, every imported preset lands in that group; `None` keeps each preset's
/// own group (the Export/Import Presets dialog). Returns the names added or overwritten, and
/// how many were skipped as edited copies.
pub(crate) fn merge_shared_presets(s: &mut Session, presets: Vec<photocraft_paint::BrushPreset>, group: Option<&str>) -> (Vec<String>, usize) {
    let lib = &mut s.tools.presets;
    let mut taken = UniqueNames::new(lib.iter().map(|x| x.name.as_str()));
    let mut names = Vec::new();
    let mut skipped = 0usize;
    for mut preset in presets {
        preset.builtin = false;
        if let Some(g) = group {
            preset.group = g.to_string();
        }
        let had_id = !preset.id.is_empty();
        if !had_id {
            preset.id = photocraft_paint::BrushPreset::new_id();
        }
        // 1. Same internal id: overwrite in place (keeping the slot's place in the library).
        if had_id
            && let Some(i) = lib.iter().position(|x| !x.builtin && x.id == preset.id)
        {
            if lib.iter().enumerate().any(|(j, x)| j != i && x.name.eq_ignore_ascii_case(&preset.name)) {
                let base = preset.name.clone();
                let mut k = 2;
                preset.name = loop {
                    let candidate = format!("{base} {k}");
                    if !lib.iter().enumerate().any(|(j, x)| j != i && x.name.eq_ignore_ascii_case(&candidate)) {
                        break candidate;
                    }
                    k += 1;
                };
            }
            lib[i] = preset;
            names.push(lib[i].name.clone());
            continue;
        }
        // 2. Same name under another id.
        if let Some(i) = lib.iter().position(|x| x.name.eq_ignore_ascii_case(&preset.name)) {
            if !lib[i].builtin && had_id && lib[i].id != preset.id {
                // Edited by the user: keep their copy, skip this one.
                skipped += 1;
                continue;
            }
            if !lib[i].builtin && !had_id {
                // A pack written before ids existed: overwrite by name, in place.
                lib[i] = preset;
                names.push(lib[i].name.clone());
                continue;
            }
            // A built-in keeps its place: the incoming preset is added beside it under a free name.
        }
        // 3. New: appended, with a name no other preset uses.
        preset.name = taken.unique(&preset.name);
        names.push(preset.name.clone());
        lib.push(preset);
    }
    (names, skipped)
}

fn add_brush_import(s: &mut Session, p: &Value, group: String, imp: photocraft_io::brush_import::BrushImport) -> Result<Value> {
    let group = if p.get("replace").and_then(Value::as_bool).unwrap_or(false) {
        s.tools.presets.retain(|x| x.builtin || x.group != group);
        group
    } else {
        let groups: std::collections::HashSet<&str> = s.tools.presets.iter().map(|x| x.group.as_str()).collect();
        free_group(&group, |g| groups.contains(g))
    };
    let mut taken = UniqueNames::new(s.tools.presets.iter().map(|x| x.name.as_str()));
    let mut names = Vec::with_capacity(imp.presets.len());
    for mut preset in imp.presets {
        preset.group.clone_from(&group);
        preset.name = taken.unique(&preset.name);
        names.push(preset.name.clone());
        s.tools.presets.push(preset);
    }
    s.brush_presets_changed();
    select_imported(s, p, &names, "brush.presets.importBrushFile")?;
    let folders: std::collections::BTreeSet<&[String]> =
        s.tools.presets.iter().filter(|x| !x.builtin && x.group == group).flat_map(|x| (1..=x.folder.len()).filter_map(|d| x.folder.get(..d))).collect();
    Ok(json!({ "group": group, "imported": names, "count": names.len(), "folders": folders.len(), "format": imp.format, "warnings": imp.warnings }))
}

fn add_abr_presets(s: &mut Session, p: &Value, group: String, imp: photocraft_io::abr_map::AbrImport) -> Result<Value> {
    // A file whose name matches a group already in the library becomes a new group beside it, as
    // in Photoshop, unless `replace` asks to drop that group's own presets first: the group name
    // is only the file name, and the library is outside document history (#10640).
    let group = if p.get("replace").and_then(Value::as_bool).unwrap_or(false) {
        s.tools.presets.retain(|x| x.builtin || x.group != group);
        group
    } else {
        // One pass over the library, not one per numbered candidate.
        let groups: std::collections::HashSet<&str> = s.tools.presets.iter().map(|x| x.group.as_str()).collect();
        free_group(&group, |g| groups.contains(g))
    };
    let mut taken = UniqueNames::new(s.tools.presets.iter().map(|x| x.name.as_str()));
    let mut names = Vec::with_capacity(imp.presets.len());
    for mut preset in imp.presets {
        preset.group.clone_from(&group);
        preset.name = taken.unique(&preset.name);
        names.push(preset.name.clone());
        s.tools.presets.push(preset);
    }
    s.brush_presets_changed();
    if p.get("select").and_then(Value::as_bool).unwrap_or(false)
        && let Some(first) = names.first()
        && let Some(pr) = photocraft_paint::presets::find(&s.tools.presets, first)
    {
        let mut b = pr.brush.clone().picked_over(&s.tools.brush);
        // Opacity takes 1-100 %, as `tools.setBrush` floors it: a preset saved at 0 % would show
        // 1 % but paint nothing (#11812).
        b.opacity = b.opacity.max(0.01);
        s.load_brush_tips(&mut b).map_err(|e| bad("brush.presets.importAbr", e))?;
        s.tools.brush = b;
        s.tools.brush_changed();
    }
    // Distinct folder paths the file brought (its Photoshop folders, nested inside `group`).
    let folders: std::collections::BTreeSet<&[String]> =
        s.tools.presets.iter().filter(|x| !x.builtin && x.group == group).flat_map(|x| (1..=x.folder.len()).filter_map(|d| x.folder.get(..d))).collect();
    let folders = folders.len();
    Ok(json!({ "group": group, "imported": names, "count": names.len(), "folders": folders, "version": imp.version, "warnings": imp.warnings }))
}

/// Largest canvas (268 MP) a brush may be made from.
const MAX_BRUSH_SOURCE_PIXELS: u64 = 1 << 28;

/// The image's paint amount (darkness × alpha of its composite, as Define Brush Preset reads a
/// selection), cropped to the painted extent. The composite is rendered in bands twice: once to
/// find the painted bounds, then only those, so a large mostly-white image never needs a
/// full-size buffer.
fn image_paint(doc: &photocraft_doc::Document, cmd: &str) -> Result<(Vec<f32>, usize, usize)> {
    // The whole canvas is rendered (twice) to find the painted part: a sparse native file declares
    // its canvas, so refuse one far past any brush source before rendering it.
    let canvas = doc.bounds();
    if u64::from(canvas.width()) * u64::from(canvas.height()) > MAX_BRUSH_SOURCE_PIXELS {
        return Err(bad(cmd, format!("the image's {}×{} canvas is too large to make a brush from", canvas.width(), canvas.height())));
    }
    let paint = |c: [f32; 4]| ((1.0 - photocraft_color::blend::lum([c[0], c[1], c[2]])) * c[3]).clamp(0.0, 1.0);
    let mut bounds: Option<photocraft_geom::Rect> = None;
    let _ = photocraft_compose::render_bands(doc, doc.bounds(), 0, |band| -> std::result::Result<(), ()> {
        let w = band.rect.width() as usize;
        for (i, c) in band.px.iter().enumerate() {
            if paint(*c) > 1e-4 {
                let (x, y) = (band.rect.x0 + (i % w.max(1)) as i32, band.rect.y0 + (i / w.max(1)) as i32);
                let px = photocraft_geom::Rect::new(x, y, x.saturating_add(1), y.saturating_add(1));
                bounds = Some(bounds.map_or(px, |b| b.union(&px)));
            }
        }
        Ok(())
    });
    let area = bounds.ok_or_else(|| bad(cmd, "the image contains no paint (all white or transparent)"))?;
    let max = crate::brush_cmds::MAX_TIP;
    if area.width().max(area.height()) > max {
        return Err(bad(cmd, format!("the painted part of the image is too large for a brush tip ({}×{}; max {max} px)", area.width(), area.height())));
    }
    let (w, h) = (area.width() as usize, area.height() as usize);
    let mut v = vec![0.0f32; w * h];
    let _ = photocraft_compose::render_bands(doc, area, 0, |band| -> std::result::Result<(), ()> {
        let bw = band.rect.width() as usize;
        for (i, c) in band.px.iter().enumerate() {
            let (x, y) = ((band.rect.x0 - area.x0) as usize + i % bw.max(1), (band.rect.y0 - area.y0) as usize + i / bw.max(1));
            if let Some(out) = v.get_mut(y * w + x) {
                *out = paint(*c);
            }
        }
        Ok(())
    });
    Ok((v, w, h))
}

/// Brushes panel › Import Brushes… with an image file: a new sampled-tip preset named after the
/// file (never overwriting one), made the current brush unless `select` is false.
fn import_image(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "brush.presets.importImage";
    let (bytes, stem) = file_bytes(p, cmd, "image file")?;
    let file_name = match p.get("fileName") {
        None => None,
        Some(v) => Some(v.as_str().map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(cmd, "`fileName` must be a non-empty string"))?),
    };
    // The decoder picks the format by content, falling back to the name's extension.
    let decode_name = p.get("path").and_then(Value::as_str).or(file_name).unwrap_or("image");
    let stem = if stem.is_empty() {
        file_name.and_then(|n| std::path::Path::new(n).file_stem()).map(|s| s.to_string_lossy().trim().to_string()).unwrap_or_default()
    } else {
        stem
    };
    let name = match p.get("name") {
        None if stem.is_empty() => "Imported Brush".to_string(),
        None => stem,
        Some(v) => v.as_str().map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(cmd, "`name` must be a non-empty string"))?.to_string(),
    };
    let doc = crate::file_cmds::import(decode_name, &bytes)?;
    let (v, w, h) = image_paint(&doc, cmd)?;
    let (brush, tw, th) = crate::brush_cmds::sampled_brush(cmd, &v, w, h)?;
    let name = UniqueNames::new(s.tools.presets.iter().map(|x| x.name.as_str())).unique(&name);
    s.tools.presets.push(photocraft_paint::BrushPreset {
        id: photocraft_paint::BrushPreset::new_id(),
        name: name.clone(),
        brush: brush.clone(),
        builtin: false,
        group: String::new(),
        folder: Vec::new(),
        captures: Default::default(),
    });
    s.brush_presets_changed();
    if p.get("select").and_then(Value::as_bool).unwrap_or(true) {
        s.tools.brush = brush;
        s.tools.current_preset = Some(name.clone());
        s.tools.brush_changed();
    }
    Ok(json!({ "name": name, "width": tw, "height": th }))
}

/// A brush file read into memory but not yet added to the library: what the Brushes panel's
/// Import dialog lists, and what the confirmed selection is drawn from.
struct BrushPack {
    file_name: String,
    group: String,
    presets: Vec<photocraft_paint::BrushPreset>,
    warnings: Vec<String>,
    format: &'static str,
    /// A `.pcpresets` pack: imported by internal id, overwriting edited-by-user copies never.
    pc_presets: bool,
}

fn is_pc_presets(file_name: &str, bytes: &[u8]) -> bool {
    file_name.to_ascii_lowercase().ends_with(".pcpresets")
        || crate::preset_pack::is_pack(bytes)
        || bytes.windows(b"photocraft-presets".len()).any(|w| w == b"photocraft-presets")
}

/// Parse any brush file PhotoCraft imports (`.abr`, the other brush applications' formats, a
/// `.pcpresets` preset pack) without changing the session.
fn read_brush_pack(p: &Value, cmd: &str) -> Result<BrushPack> {
    let (bytes, stem) = file_bytes_limited(p, cmd, "brush file", MAX_ABR_FILE_BYTES)?;
    let file_name = p.get("fileName").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).map(str::to_string).unwrap_or_else(|| stem.clone());
    let file_stem = std::path::Path::new(&file_name).file_stem().map(|s| s.to_string_lossy().trim().to_string()).unwrap_or_default();
    let group = match p.get("group") {
        Some(v) => v.as_str().map(str::trim).filter(|g| !g.is_empty()).ok_or_else(|| bad(cmd, "`group` must be a non-empty string"))?.to_string(),
        None if !stem.is_empty() => stem,
        None if !file_stem.is_empty() => file_stem,
        None => "Imported Brushes".to_string(),
    };
    if is_pc_presets(&file_name, &bytes) {
        // A ZIP `.pcpresets` pack (`presets.json` + `images/*.png`) or a legacy inline-JSON file.
        let file = crate::preset_pack::decode_presets(&bytes).map_err(|e| bad(cmd, e))?;
        let mut presets = file.brushes;
        // A shared preset becomes the receiver's own, even when the sender exported a built-in.
        for preset in &mut presets {
            preset.builtin = false;
        }
        if presets.is_empty() {
            return Err(bad(cmd, "the preset file holds no brushes"));
        }
        return Ok(BrushPack { file_name, group, presets, warnings: Vec::new(), format: "PhotoCraft presets", pc_presets: true });
    }
    let imp = photocraft_io::brush_import::read_any_with(&bytes, &file_name, &group, &photocraft_raster::Interrupt::NONE)
        .map_err(|e| bad(cmd, e))?;
    Ok(BrushPack { file_name, group, presets: imp.presets, warnings: imp.warnings, format: imp.format, pc_presets: false })
}

/// Read a brush file's presets for the Import dialog, without importing anything.
fn inspect_brush_file(_s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "brush.presets.inspectFile";
    let pack = read_brush_pack(p, cmd)?;
    let presets: Vec<Value> = pack.presets.iter().map(|pr| json!({"name": pr.name, "folder": pr.folder})).collect();
    Ok(json!({
        "format": pack.format,
        "group": pack.group,
        "file": pack.file_name,
        "count": presets.len(),
        "presets": presets,
        "warnings": pack.warnings,
    }))
}

/// Import the selected presets of a brush file (all but `selected`, a list of preset indices) into
/// the brush library as one group named after the file.
fn import_brush_selection(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "brush.presets.importSelection";
    let pack = read_brush_pack(p, cmd)?;
    let total = pack.presets.len();
    let selected: Vec<usize> = match p.get("selected") {
        Some(v) => {
            let arr = v.as_array().ok_or_else(|| bad(cmd, "`selected` must be an array of preset indices"))?;
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let i = item.as_u64().ok_or_else(|| bad(cmd, "`selected` must be an array of preset indices"))? as usize;
                if i >= total {
                    return Err(bad(cmd, format!("preset index {i} is out of range ({total} presets)")));
                }
                out.push(i);
            }
            out
        }
        None => (0..total).collect(),
    };
    if selected.is_empty() {
        return Err(bad(cmd, "select at least one preset to import"));
    }
    let mut keep = vec![false; total];
    for i in selected {
        keep[i] = true;
    }
    let presets: Vec<_> = pack.presets.into_iter().enumerate().filter(|(i, _)| keep[*i]).map(|(_, p)| p).collect();
    let format = pack.format;
    if pack.pc_presets {
        // A shared preset pack: overwrite in place by internal id (see `merge_shared_presets`).
        let (names, skipped) = merge_shared_presets(s, presets, Some(&pack.group));
        s.brush_presets_changed();
        select_imported(s, p, &names, cmd)?;
        let folders: std::collections::BTreeSet<&[String]> = s
            .tools
            .presets
            .iter()
            .filter(|x| !x.builtin && x.group == pack.group)
            .flat_map(|x| (1..=x.folder.len()).filter_map(|d| x.folder.get(..d)))
            .collect();
        return Ok(json!({
            "group": pack.group,
            "imported": names,
            "count": names.len(),
            "skipped": skipped,
            "folders": folders.len(),
            "format": format,
            "warnings": pack.warnings,
        }));
    }
    let imp = photocraft_io::brush_import::BrushImport { presets, warnings: pack.warnings, format };
    let params = json!({"replace": p.get("replace"), "select": p.get("select")});
    let mut out = add_brush_import(s, &params, pack.group, imp)?;
    if let Some(o) = out.as_object_mut() {
        o.insert("format".into(), json!(format));
    }
    Ok(out)
}

/// Brush-file import command specs.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "brush.presets.inspectFile",
            label: "Inspect Brush File",
            menu: &[],
            shortcut: None,
            params: r##"{"path":brush file?,"data":base64 bytes?,"fileName":string? (with data: the file's name, for its format),"group":string?=file name} → {format, group, file, count, presets:[{name, folder}], warnings}"##,
            enabled: always,
            run: inspect_brush_file,
            journal: false,
        },
        CommandSpec {
            id: "brush.presets.importSelection",
            label: "Import Brushes…",
            menu: &[],
            shortcut: None,
            params: r##"{"path":brush file (.abr/.pcpresets/.brush/.brushset/.kpp/.bundle/.gbr/.gih/.myb/.tpl/.sai2/.gobrush/.gobrushes/.mdp/.ini/.sut/Corel Painter library)?,"data":base64 bytes?,"fileName":string?,"group":string?=file name,"selected":[preset indices]?=all,"replace":bool=false,"select":bool=false} → {group, imported, count, skipped (.pcpresets: edited copies kept), folders, format, warnings} (.pcpresets packs overwrite in place by internal preset id; a same-name preset the user edited is kept, not overwritten or duplicated)"##,
            enabled: always,
            run: import_brush_selection,
            journal: true,
        },
        CommandSpec {
            id: "brush.presets.importAbr",
            label: "Import Brushes…",
            menu: &[],
            shortcut: None,
            params: r##"{"path":".abr file"?,"data":base64 bytes?,"group":string?=file name,"replace":bool=false (first delete the non-built-in presets of a group of the same name; false imports beside it as <group> (2)),"select":bool=false (make the first imported preset current)} → {group, imported, count, folders (nested folders kept from the file), version, warnings}"##,
            enabled: always,
            run: import_abr,
            journal: true,
        },
        CommandSpec {
            id: "brush.presets.importImage",
            label: "Import Brush from Image…",
            menu: &[],
            shortcut: None,
            params: r##"{"path":"image file (PNG, JPEG, TIFF, PSD…)"?,"data":base64 bytes?,"fileName":string? (with data: the file's name, for its format and the default preset name),"name":string?=file name,"select":bool=true (make it the current brush)} → {name, width, height}"##,
            enabled: always,
            run: import_image,
            journal: true,
        },
        CommandSpec {
            id: "brush.presets.importBrushFile",
            label: "Import Brushes…",
            menu: &[],
            shortcut: None,
            params: r##"{"path":"brush file (.brush/.brushset/.kpp/.bundle/.gbr/.gih/.myb/.tpl/.sai2/.gobrush/.gobrushes/.mdp/.ini/.sut, Corel Painter library)"?,"data":base64 bytes?,"fileName":string? (with data: the file's name, for its format),"group":string?=file name,"replace":bool=false (first delete the non-built-in presets of a group of the same name; false imports beside it as <group> (2)),"select":bool=false (make the first imported preset current)} → {group, imported, count, folders, format, warnings}"##,
            enabled: always,
            run: import_brush_file,
            journal: true,
        },
        CommandSpec {
            id: "gradient.presets.importGrd",
            label: "Import Gradients…",
            menu: &[],
            shortcut: None,
            params: r##"{"path":".grd file"?,"data":base64 bytes?,"group":string?=file name,"replace":bool=false (first delete a group of the same name; false imports beside it as <group> (2))} → {group, imported, count, warnings}"##,
            enabled: always,
            run: import_grd,
            journal: true,
        },
    ]
}

// ------------------------------------------------------------------ gradients (.grd)

fn hsb_to_rgb([h, s, v]: [f32; 3]) -> [f32; 3] {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    [r + m, g + m, b + m]
}

/// CIE Lab (D50, as Photoshop stores it) to sRGB through XYZ with Bradford adaptation to D65.
fn lab_to_rgb([l, a, b]: [f32; 3]) -> [f32; 3] {
    let fy = (l + 16.0) / 116.0;
    let (fx, fz) = (fy + a / 500.0, fy - b / 200.0);
    let inv = |t: f32| if t > 6.0 / 29.0 { t * t * t } else { 3.0 * (6.0f32 / 29.0).powi(2) * (t - 4.0 / 29.0) };
    let (x, y, z) = (0.9642 * inv(fx), inv(fy), 0.8249 * inv(fz));
    // XYZ (D50) → linear sRGB (D65), Bradford-adapted matrix.
    let r = 3.1339 * x - 1.6169 * y - 0.4906 * z;
    let g = -0.9788 * x + 1.9161 * y + 0.0335 * z;
    let bb = 0.0719 * x - 0.2290 * y + 1.4052 * z;
    let gamma = |c: f32| {
        let c = c.clamp(0.0, 1.0);
        if c <= 0.003_130_8 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
    };
    [gamma(r), gamma(g), gamma(bb)]
}

fn stop_color(c: photocraft_psd::grd::GrdColor) -> crate::presets::gradients::StopColor {
    use crate::presets::gradients::StopColor;
    use photocraft_psd::grd::GrdColor;
    let clamp = |c: [f32; 3]| StopColor::Rgb(c.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }));
    match c {
        GrdColor::Foreground => StopColor::Foreground,
        GrdColor::Background => StopColor::Background,
        GrdColor::Rgb(c) => clamp(c),
        GrdColor::Hsb(c) => clamp(hsb_to_rgb(c)),
        // Naive (profile-free) ink → RGB, like an uncalibrated preview.
        GrdColor::Cmyk([c, m, y, k]) => clamp([(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)]),
        GrdColor::Lab(c) => clamp(lab_to_rgb(c)),
        GrdColor::Gray(g) => clamp([1.0 - g; 3]),
    }
}

fn import_grd(s: &mut Session, p: &Value) -> Result<Value> {
    use crate::presets::{Group, gradients::GradientPreset};
    let cmd = "gradient.presets.importGrd";
    let (bytes, stem) = file_bytes(p, cmd, ".grd file")?;
    let group = match p.get("group") {
        Some(v) => v.as_str().map(str::trim).filter(|g| !g.is_empty()).ok_or_else(|| bad(cmd, "`group` must be a non-empty string"))?.to_string(),
        None if !stem.is_empty() => stem,
        None => "Imported Gradients".to_string(),
    };
    let grads = photocraft_psd::grd::parse(&bytes).map_err(|e| bad(cmd, format!("not a readable gradient file (.grd): {e}")))?;
    // Same default as the group insertion below and the documented contract (#10640).
    let replace = p.get("replace").and_then(Value::as_bool).unwrap_or(false);
    let mut taken =
        UniqueNames::new_exact(s.presets.gradients.iter().filter(|g| !replace || g.name != group).flat_map(|g| g.items.iter().map(|i| i.name.as_str())));
    let original_names: Vec<String> =
        grads.iter().enumerate().map(|(i, g)| if g.name.trim().is_empty() { format!("Gradient {}", i + 1) } else { g.name.trim().to_string() }).collect();
    let mut reserved = taken.taken.clone();
    reserved.extend(original_names.iter().cloned());
    let mut warnings = Vec::new();
    let mut items = Vec::new();
    let (mut noise, mut midpoints) = (0, false);
    for (i, g) in grads.iter().enumerate() {
        if g.noise || g.stops.len() < 2 {
            noise += 1;
            continue;
        }
        midpoints |= g.stops.iter().any(|st| (st.midpoint - 0.5).abs() > 0.01) || g.opacity.iter().any(|o| (o.2 - 0.5).abs() > 0.01);
        let mut stops: Vec<(f32, _)> = g.stops.iter().map(|st| (st.location, stop_color(st.color))).collect();
        stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut opacity: Vec<(f32, f32)> = g.opacity.iter().map(|o| (o.0, o.1)).collect();
        opacity.sort_by(|a, b| a.0.total_cmp(&b.0));
        if opacity.iter().all(|o| o.1 >= 1.0) {
            opacity.clear();
        }
        let name = if g.name.trim().is_empty() { format!("Gradient {}", i + 1) } else { g.name.trim().to_string() };
        let name = if taken.taken.insert(name.clone()) {
            name
        } else {
            std::mem::swap(&mut taken.taken, &mut reserved);
            let unique = taken.unique(&name);
            std::mem::swap(&mut taken.taken, &mut reserved);
            taken.taken.insert(unique.clone());
            unique
        };
        items.push(GradientPreset { name, stops, opacity });
    }
    if noise > 0 {
        warnings.push(format!("{noise} noise gradients are not supported and were skipped"));
    }
    if midpoints {
        warnings.push("colour and opacity midpoints other than 50 % are drawn at 50 %".to_string());
    }
    if items.is_empty() {
        return Err(bad(cmd, "the file holds no gradients PhotoCraft can use (noise gradients only)"));
    }
    let names: Vec<String> = items.iter().map(|g| g.name.clone()).collect();
    let st = &mut s.presets;
    // As with brushes: a new group beside one of the same name unless `replace` (#10640).
    let group = if replace {
        st.gradients.retain(|g| g.name != group);
        group
    } else {
        free_group(&group, |g| st.gradients.iter().any(|x| x.name == g))
    };
    st.gradients.push(Group::new(&group, items));
    s.presets_changed();
    Ok(json!({"group": group, "imported": names, "count": names.len(), "warnings": warnings}))
}

#[cfg(test)]
mod tests {
    /// A growing stream must fail the actual-read check after at most cap + 1 bytes;
    /// the exact-limit control stays valid, including a zero-byte budget.
    #[test]
    fn preset_stream_limit_does_not_depend_on_metadata() {
        for cap in [0_u64, 2] {
            let mut exact = std::io::Cursor::new(vec![7; cap as usize]);
            assert_eq!(super::read_preset_bytes(&mut exact, "test", "fixture", cap).unwrap(), vec![7; cap as usize]);
            let mut growing = std::io::Cursor::new(vec![7; 32]);
            let error = super::read_preset_bytes(&mut growing, "test", "fixture", cap).unwrap_err();
            assert!(error.to_string().contains("file too large"), "{error}");
            assert_eq!(growing.position(), cap + 1, "the reader must not consume the rest of a growing source");
        }
    }
    #[test]
    fn decoded_preset_data_cannot_exceed_its_format_budget() {
        // Both payloads have four encoded characters: checking base64 length alone is insufficient.
        let at_limit = serde_json::json!({"data": "AQI="});
        let over_limit = serde_json::json!({"data": "AQID"});
        assert_eq!(super::file_bytes_limited(&at_limit, "test", "preset", 2).unwrap().0, [1, 2]);
        assert!(super::file_bytes_limited(&over_limit, "test", "preset", 2).is_err());
    }
    use super::*;
    use photocraft_psd::abr::{AbrSample, LegacyBrush, LegacyTip, write_v6, write_v12};
    use photocraft_psd::descriptor::{Descriptor, UnicodeString, Value as DV};

    fn abr_v2() -> Vec<u8> {
        let tip = AbrSample { id: String::new(), width: 6, height: 4, depth: 8, data: vec![255; 24] };
        write_v12(
            2,
            &[
                LegacyBrush { name: "Hard Round".into(), spacing: 25, anti_alias: true, tip: LegacyTip::Sampled(tip) },
                LegacyBrush {
                    name: String::new(),
                    spacing: 10,
                    anti_alias: true,
                    tip: LegacyTip::Computed { diameter: 9, hardness: 100, angle: 0, roundness: 100 },
                },
            ],
            true,
        )
        .unwrap()
    }

    /// #11812: selecting an imported brush whose tool options hold 0 % opacity floors it at 1 %,
    /// the value its options-bar field shows, so it paints instead of laying down nothing.
    #[test]
    fn selecting_an_imported_zero_opacity_brush_floors_it_at_one_percent() {
        use photocraft_psd::descriptor::{Descriptor, UnicodeString, Value as D};
        let preset = |opacity: i32| {
            Descriptor::new("brushPreset")
                .with("Nm  ", D::Text(UnicodeString::new_nul("Faint")))
                .with("toolOptions", D::Descriptor(Descriptor::new("currentToolOptions").with("Opct", D::Integer(opacity))))
        };
        for (opacity, expected) in [(0, 0.01), (37, 0.37)] {
            let abr = photocraft_psd::abr::write_v6_folders(2, &[], &[], &[preset(opacity)], &[vec![]], true).unwrap();
            let mut s = Session::new();
            s.execute("brush.presets.importAbr", json!({"data": photocraft_paint::tile::b64_encode(&abr), "select": true})).unwrap();
            assert!((s.tools.brush.opacity - expected).abs() < 1e-6, "{opacity}: {}", s.tools.brush.opacity);
        }
    }

    #[test]
    fn import_adds_a_group_and_paints() {
        let mut s = Session::new();
        let before = s.tools.presets.len();
        let data = photocraft_paint::tile::b64_encode(&abr_v2());
        let r = s.execute("brush.presets.importAbr", json!({"data": data, "group": "Legacy", "select": true})).unwrap();
        assert_eq!(r["count"], 2);
        // The name clashing with the built-in Hard Round is made unique.
        assert_eq!(r["imported"], json!(["Hard Round 2", "9 px Round"]));
        assert_eq!(s.tools.presets.len(), before + 2);
        assert!(s.tools.presets.iter().filter(|p| p.group == "Legacy").all(|p| !p.builtin));
        assert!(matches!(s.tools.brush.tip, photocraft_paint::TipShape::Sampled(_)));
        // Re-import with `replace` replaces the group.
        s.execute("brush.presets.importAbr", json!({"data": data, "group": "Legacy", "replace": true})).unwrap();
        assert_eq!(s.tools.presets.len(), before + 2);
        // Imported presets paint.
        s.execute("file.new", json!({"width": 64, "height": 64})).unwrap();
        s.execute("paint.stroke", json!({"points": [[5, 30], [60, 30]], "preset": "9 px Round"})).unwrap();
        // From a file on disk, the group defaults to the file name.
        let dir = std::env::temp_dir().join(format!("pc-abr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("My Set.abr");
        let preset = Descriptor::new("brushPreset")
            .with("Nm  ", DV::Text(UnicodeString::new_nul("Speckle")))
            .with("Brsh", DV::Descriptor(Descriptor::new("sampledBrush").with("sampledData", DV::Text(UnicodeString::new_nul("$s")))));
        let tip = AbrSample { id: "$s".into(), width: 5, height: 5, depth: 16, data: vec![0x80; 50] };
        std::fs::write(&path, write_v6(2, &[tip], &[], &[preset], true).unwrap()).unwrap();
        let r = s.execute("brush.presets.importAbr", json!({"path": path.to_string_lossy()})).unwrap();
        assert_eq!((r["group"].as_str(), r["imported"][0].as_str(), r["version"].as_u64()), (Some("My Set"), Some("Speckle"), Some(6)));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Importing a file named like an existing group keeps that group's brushes, edited or moved
    /// in ones included: the new brushes become "Kit (2)", "Kit (3)"… Only `replace` drops them (#10640).
    #[test]
    fn reimport_keeps_the_groups_brushes_unless_replace() {
        let mut s = Session::new();
        let data = photocraft_paint::tile::b64_encode(&abr_v2());
        let builtin = s.tools.presets.iter().filter(|p| p.builtin).count();
        s.execute("brush.presets.importAbr", json!({"data": data, "group": "Kit"})).unwrap();
        // The user's own brush moved into the group.
        let mut own = s.tools.presets.iter().find(|p| p.group == "Kit").unwrap().clone();
        own.name = "My Ink".into();
        s.tools.presets.push(own);
        let r = s.execute("brush.presets.importAbr", json!({"data": data, "group": "Kit"})).unwrap();
        assert_eq!(r["group"], "Kit (2)");
        let in_group = |s: &Session, g: &str| s.tools.presets.iter().filter(|p| p.group == g).count();
        assert_eq!((in_group(&s, "Kit"), in_group(&s, "Kit (2)")), (3, 2));
        let r = s.execute("brush.presets.importAbr", json!({"data": data, "group": "Kit", "replace": false})).unwrap();
        assert_eq!(r["group"], "Kit (3)");
        assert!(s.tools.presets.iter().any(|p| p.name == "My Ink" && p.group == "Kit"));
        // `replace` drops only that group's non-built-in presets.
        let r = s.execute("brush.presets.importAbr", json!({"data": data, "group": "Kit", "replace": true})).unwrap();
        assert_eq!(r["group"], "Kit");
        assert_eq!((in_group(&s, "Kit"), in_group(&s, "Kit (2)"), in_group(&s, "Kit (3)")), (2, 2, 2));
        assert!(!s.tools.presets.iter().any(|p| p.name == "My Ink"));
        assert_eq!(s.tools.presets.iter().filter(|p| p.builtin).count(), builtin);
    }

    #[test]
    fn free_group_numbers_past_taken_names() {
        let taken = ["Kit", "Kit (2)"];
        assert_eq!(free_group("Set", |g| taken.contains(&g)), "Set");
        assert_eq!(free_group("Kit", |g| taken.contains(&g)), "Kit (3)");
    }

    #[test]
    fn brush_file_import_reads_a_mypaint_preset_into_a_group() {
        let mut s = Session::new();
        let before = s.tools.presets.len();
        let myb = br#"{"name":"Ink","settings":{"radius_logarithmic":{"base_value":2.0},"dabs_per_actual_radius":{"base_value":0.4},"opaque":{"base_value":0.8}}}"#;
        let r = s
            .execute(
                "brush.presets.importBrushFile",
                json!({"data": photocraft_paint::tile::b64_encode(myb), "fileName": "Ink.myb", "group": "MyPaint", "select": true}),
            )
            .unwrap();
        assert_eq!(r["count"], 1);
        assert_eq!(r["format"], "MyPaint");
        assert_eq!(r["imported"], json!(["Ink"]));
        assert_eq!(s.tools.presets.len(), before + 1);
        assert!(s.tools.presets.iter().any(|p| p.group == "MyPaint" && !p.builtin));
    }

    #[test]
    fn bad_params_fail_gracefully() {
        let mut s = Session::new();
        let n = s.tools.presets.len();
        for p in [
            json!({}),
            json!({"path": ""}),
            json!({"path": "/nonexistent/brushes.abr"}),
            json!({"data": 42}),
            json!({"data": "%%%not base64"}),
            json!({"data": ""}),
            json!({"data": "AAAA"}),
            json!({"data": photocraft_paint::tile::b64_encode(b"8BPS\0\x01junk")}),
            json!({"data": photocraft_paint::tile::b64_encode(&abr_v2()), "group": 5}),
            json!({"data": photocraft_paint::tile::b64_encode(&abr_v2()), "group": "  "}),
            json!({"data": photocraft_paint::tile::b64_encode(&abr_v2()[..20])}),
        ] {
            assert!(s.execute("brush.presets.importAbr", p.clone()).is_err(), "{p}");
        }
        assert_eq!(s.tools.presets.len(), n);
    }

    #[test]
    fn duplicate_gradient_names_remain_independently_selectable() {
        use photocraft_psd::grd::{GrdColor, GrdGradient, GrdStop, write};
        let gradients: Vec<_> = [0.2, 0.8]
            .into_iter()
            .map(|red| GrdGradient {
                name: "Duplicate".into(),
                stops: vec![
                    GrdStop { location: 0.0, midpoint: 0.5, color: GrdColor::Rgb([red, 0.0, 0.0]) },
                    GrdStop { location: 1.0, midpoint: 0.5, color: GrdColor::Rgb([1.0, 1.0, 1.0]) },
                ],
                ..Default::default()
            })
            .collect();
        let data = photocraft_paint::tile::b64_encode(&write(&gradients));
        let mut s = Session::new();
        // Re-importing over the group replaces it (`replace`, #10640), so it keeps the same names.
        for _ in 0..2 {
            let result = s.execute("gradient.presets.importGrd", json!({"data": data, "group": "Duplicates", "replace": true})).unwrap();
            assert_eq!(result["imported"], json!(["Duplicate", "Duplicate 2"]));
        }
        s.execute("gradient.presets.select", json!({"preset": "Duplicate"})).unwrap();
        let first = s.presets.gradient.clone();
        s.execute("gradient.presets.select", json!({"preset": "Duplicate 2"})).unwrap();
        assert_ne!(first.stops, s.presets.gradient.stops);
        let mut saved = s.presets.to_json(&s);
        let groups = saved["gradients"].as_array_mut().unwrap();
        let group = groups.iter_mut().find(|g| g["name"] == "Duplicates").unwrap();
        group["items"][1]["name"] = json!("Duplicate");
        s.load_presets_json(saved);
        let restored = s.presets.gradients.iter().find(|g| g.name == "Duplicates").unwrap();
        assert_eq!(restored.items[1].name, "Duplicate 2");
        assert_eq!(s.presets.gradient.name, "Duplicate 2");
        let result = s.execute("gradient.presets.importGrd", json!({"data": data, "group": "Other", "replace": false})).unwrap();
        assert_eq!(result["imported"], json!(["Duplicate 3", "Duplicate 4"]));
    }

    /// Re-importing without `replace` (the default) adds a sibling group, so its presets must get
    /// names distinct from the existing group's, keeping name-only selection unambiguous.
    #[test]
    fn default_gradient_reimport_keeps_names_unique_across_sibling_groups() {
        use photocraft_psd::grd::{GrdColor, GrdGradient, GrdStop, write};
        let gradients = vec![GrdGradient {
            name: "Sunset".into(),
            stops: vec![
                GrdStop { location: 0.0, midpoint: 0.5, color: GrdColor::Rgb([1.0, 0.0, 0.0]) },
                GrdStop { location: 1.0, midpoint: 0.5, color: GrdColor::Rgb([1.0, 1.0, 1.0]) },
            ],
            ..Default::default()
        }];
        let data = photocraft_paint::tile::b64_encode(&write(&gradients));
        let mut s = Session::new();
        let first = s.execute("gradient.presets.importGrd", json!({"data": data, "group": "Sky"})).unwrap();
        assert_eq!(first["imported"], json!(["Sunset"]));
        let second = s.execute("gradient.presets.importGrd", json!({"data": data, "group": "Sky"})).unwrap();
        assert_eq!(second["group"], json!("Sky (2)"));
        assert_eq!(second["imported"], json!(["Sunset 2"]));
        // Explicit `replace` drops the same-named group, so the original name is free again.
        let third = s.execute("gradient.presets.importGrd", json!({"data": data, "group": "Sky", "replace": true})).unwrap();
        assert_eq!(third["group"], json!("Sky"));
        assert_eq!(third["imported"], json!(["Sunset"]));
    }

    #[test]
    fn gradient_import_preserves_original_and_case_distinct_names() {
        use photocraft_psd::grd::{GrdColor, GrdGradient, GrdStop, write};
        let gradients: Vec<_> = ["Foo", "Foo", "Foo 2", "FOO"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| GrdGradient {
                name: name.into(),
                stops: vec![
                    GrdStop { location: 0.0, midpoint: 0.5, color: GrdColor::Rgb([i as f32 / 4.0, 0.0, 0.0]) },
                    GrdStop { location: 1.0, midpoint: 0.5, color: GrdColor::Rgb([1.0, 1.0, 1.0]) },
                ],
                ..Default::default()
            })
            .collect();
        let mut s = Session::new();
        let result = s
            .execute(
                "gradient.presets.importGrd",
                json!({
                    "data": photocraft_paint::tile::b64_encode(&write(&gradients)), "group": "Names"
                }),
            )
            .unwrap();
        assert_eq!(result["imported"], json!(["Foo", "Foo 3", "Foo 2", "FOO"]));
        for (name, red) in [("Foo", 0.0), ("Foo 3", 0.25), ("Foo 2", 0.5), ("FOO", 0.75)] {
            s.execute("gradient.presets.select", json!({"preset": name})).unwrap();
            let current = s.presets.gradient.clone();
            assert_eq!(current.name, name);
            assert_eq!(current.stops[0].1, crate::presets::gradients::StopColor::Rgb([red, 0.0, 0.0]));
        }
        let mut tools = UniqueNames::new(["Foo"]);
        assert_eq!(tools.unique("FOO"), "FOO 2");
    }

    #[test]
    fn grd_import_adds_a_gradient_group() {
        use crate::presets::gradients::StopColor;
        use photocraft_psd::grd::{GrdColor, GrdGradient, GrdStop, write};
        let grads = vec![
            GrdGradient {
                name: "Ember".into(),
                noise: false,
                stops: vec![
                    GrdStop { location: 1.0, midpoint: 0.5, color: GrdColor::Rgb([1.0, 0.0, 0.0]) },
                    GrdStop { location: 0.0, midpoint: 0.5, color: GrdColor::Foreground },
                ],
                opacity: vec![(0.0, 1.0, 0.5), (1.0, 0.0, 0.5)],
            },
            GrdGradient { name: "Static".into(), noise: true, ..Default::default() },
        ];
        let mut s = Session::new();
        let data = photocraft_paint::tile::b64_encode(&write(&grads));
        let r = s.execute("gradient.presets.importGrd", json!({"data": data, "group": "Fire"})).unwrap();
        assert_eq!(r["imported"], json!(["Ember"]));
        assert_eq!(r["warnings"].as_array().map(Vec::len), Some(1));
        let g = s.presets.gradients.iter().find(|g| g.name == "Fire").unwrap();
        assert_eq!(g.items[0].stops, vec![(0.0, StopColor::Foreground), (1.0, StopColor::Rgb([1.0, 0.0, 0.0]))]);
        assert_eq!(g.items[0].opacity, vec![(0.0, 1.0), (1.0, 0.0)]);
        // Re-import adds a group beside it (#10640); with `replace` it replaces the group.
        let n = s.presets.gradients.len();
        let r = s.execute("gradient.presets.importGrd", json!({"data": data, "group": "Fire"})).unwrap();
        assert_eq!(r["group"], "Fire (2)");
        assert_eq!(s.presets.gradients.len(), n + 1);
        s.execute("gradient.presets.importGrd", json!({"data": data, "group": "Fire", "replace": true})).unwrap();
        assert_eq!(s.presets.gradients.len(), n + 1);
        assert_eq!(s.presets.gradients.iter().filter(|g| g.name == "Fire").count(), 1);
        for p in [json!({}), json!({"data": "@@"}), json!({"data": photocraft_paint::tile::b64_encode(b"8BGR\0\x03")}), json!({"path": "/nope.grd"})] {
            assert!(s.execute("gradient.presets.importGrd", p.clone()).is_err(), "{p}");
        }
        let only_noise = photocraft_paint::tile::b64_encode(&write(&grads[1..]));
        assert!(s.execute("gradient.presets.importGrd", json!({"data": only_noise})).is_err());
    }

    #[test]
    fn colour_conversions() {
        assert_eq!(hsb_to_rgb([120.0, 1.0, 1.0]), [0.0, 1.0, 0.0]);
        let w = lab_to_rgb([100.0, 0.0, 0.0]);
        assert!(w.iter().all(|v| (v - 1.0).abs() < 0.01), "{w:?}");
        let k = lab_to_rgb([0.0, 0.0, 0.0]);
        assert!(k.iter().all(|v| *v < 0.01), "{k:?}");
    }

    /// A 40×30 16-bit RGBA PNG: transparent, a white opaque band (no paint) and a black 10×6 block
    /// at (5, 8) (full paint).
    fn stamp_png16() -> Vec<u8> {
        let mut px = vec![0u16; 40 * 30 * 4];
        for y in 0..30 {
            for x in 0..40 {
                let i = (y * 40 + x) * 4;
                if (5..15).contains(&x) && (8..14).contains(&y) {
                    px[i + 3] = u16::MAX;
                } else if y >= 20 {
                    px[i..i + 4].copy_from_slice(&[u16::MAX; 4]);
                }
            }
        }
        let img = photocraft_codecs::Image::from_u16(40, 30, photocraft_codecs::ChannelLayout::Rgba, &px).unwrap();
        photocraft_codecs::encode(&img, photocraft_codecs::Format::Png, &Default::default()).unwrap()
    }

    #[test]
    fn imports_an_image_as_a_brush_tip() {
        use photocraft_paint::TipShape;
        let mut s = Session::new();
        let data = photocraft_paint::tile::b64_encode(&stamp_png16());
        let r = s.execute("brush.presets.importImage", json!({"data": data, "fileName": "Stamp.png"})).unwrap();
        assert_eq!(r, json!({"name": "Stamp", "width": 10, "height": 6}), "cropped to the dark block");
        let pr = s.tools.presets.iter().find(|p| p.name == "Stamp").unwrap();
        let TipShape::Sampled(tip) = &pr.brush.tip else { panic!("sampled tip expected") };
        assert_eq!((tip.width, tip.height), (10, 6));
        assert!((pr.brush.size - 10.0).abs() < 1e-6);
        assert_eq!(s.tools.current_preset.as_deref(), Some("Stamp"), "the imported brush is current");
        assert!(matches!(s.tools.brush.tip, TipShape::Sampled(_)));
        // A second import keeps the first: a new name, and `select: false` leaves the brush alone.
        let r = s.execute("brush.presets.importImage", json!({"data": data, "fileName": "Stamp.png", "select": false})).unwrap();
        assert_eq!(r["name"], "Stamp 2");
        assert_eq!(s.tools.current_preset.as_deref(), Some("Stamp"));

        // An 8-bit grayscale JPEG from disk: named after the file.
        let px: Vec<u8> = (0..24 * 24).map(|i| if (8..16).contains(&(i % 24)) && (4..20).contains(&(i / 24)) { 0 } else { 255 }).collect();
        let img = photocraft_codecs::Image::from_u8(24, 24, photocraft_codecs::ChannelLayout::Gray, px).unwrap();
        let jpeg = photocraft_codecs::encode(&img, photocraft_codecs::Format::Jpeg, &Default::default()).unwrap();
        let path = std::env::temp_dir().join(format!("pc-brush-tip-{}.jpg", std::process::id()));
        std::fs::write(&path, jpeg).unwrap();
        let r = s.execute("brush.presets.importImage", json!({"path": path.to_string_lossy()}));
        let _ = std::fs::remove_file(&path);
        let r = r.unwrap();
        assert!(r["name"].as_str().unwrap().starts_with("pc-brush-tip-"), "{r}");
        let (w, h) = (r["width"].as_u64().unwrap(), r["height"].as_u64().unwrap());
        assert!((8..=10).contains(&w) && (16..=18).contains(&h), "JPEG ringing aside, the bar: {r}");
    }

    #[test]
    fn image_brush_import_fails_cleanly() {
        let mut s = Session::new();
        let white = photocraft_codecs::Image::from_u8(4, 4, photocraft_codecs::ChannelLayout::Gray, vec![255; 16]).unwrap();
        let white = photocraft_paint::tile::b64_encode(&photocraft_codecs::encode(&white, photocraft_codecs::Format::Png, &Default::default()).unwrap());
        let n = s.tools.presets.len();
        for p in [
            json!({}),
            json!({"data": white}),
            json!({"data": "@@"}),
            json!({"data": photocraft_paint::tile::b64_encode(b"not an image")}),
            json!({"data": white, "name": 3}),
            json!({"data": white, "fileName": ""}),
            json!({"path": "/nope/brush.png"}),
        ] {
            assert!(s.execute("brush.presets.importImage", p.clone()).is_err(), "{p}");
        }
        assert_eq!(s.tools.presets.len(), n, "a failed import adds nothing");
    }

    /// A version 1 brush with a computed tip and no name is named after its tip ("9 px Round"). The
    /// import used to number each repeated name by searching the preset names once for every number
    /// it tried, so importing 10,000 such brushes took minutes. The test fails when the import takes
    /// more than 20 seconds.
    #[test]
    fn repeated_brush_names_are_numbered_in_linear_time() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut s = Session::new();
            s.execute("brush.presets.save", json!({"name": "9 PX ROUND 3"})).unwrap();
            let round = LegacyBrush {
                name: String::new(),
                spacing: 25,
                anti_alias: true,
                tip: LegacyTip::Computed { diameter: 9, hardness: 100, angle: 0, roundness: 100 },
            };
            let data = photocraft_paint::tile::b64_encode(&write_v12(1, &vec![round; 10_000], false).unwrap());
            let r = s.execute("brush.presets.importAbr", json!({"data": data})).unwrap();
            let names: Vec<String> = r["imported"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
            let _ = tx.send(names);
        });
        let names = match rx.recv_timeout(std::time::Duration::from_secs(20)) {
            Ok(names) => names,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("importing the brushes did not finish"),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => panic!("the import thread panicked"),
        };
        // Numbering starts at 2 and skips the number a preset already uses, in any letter case.
        assert_eq!(names[..4], ["9 px Round", "9 px Round 2", "9 px Round 4", "9 px Round 5"]);
        assert_eq!(names.last(), Some(&format!("9 px Round {}", names.len() + 1)));
        assert_eq!(names.iter().collect::<std::collections::HashSet<_>>().len(), names.len());
    }

    #[test]
    fn repeated_brush_names_take_the_first_free_number() {
        let mut s = Session::new();
        s.execute("brush.presets.save", json!({"name": "speckle 3"})).unwrap();
        let tip = AbrSample { id: String::new(), width: 6, height: 4, depth: 8, data: vec![255; 24] };
        let brush = |name: &str| LegacyBrush { name: name.into(), spacing: 25, anti_alias: true, tip: LegacyTip::Sampled(tip.clone()) };
        let file = write_v12(2, &["Speckle", "SPECKLE", "speckle", "Speckle 2", "Speckle", "hard round"].map(brush), true).unwrap();
        let r = s.execute("brush.presets.importAbr", json!({"data": photocraft_paint::tile::b64_encode(&file)})).unwrap();
        // Names that differ only in letter case count as the same name. The file's "Speckle 2" comes
        // after "SPECKLE" took that name, and "hard round" clashes with the built-in Hard Round.
        assert_eq!(r["imported"], json!(["Speckle", "SPECKLE 2", "speckle 4", "Speckle 2 2", "Speckle 5", "hard round 2"]));
    }

    #[test]
    fn inspect_lists_a_brush_file_and_import_takes_only_the_selected_presets() {
        let mut s = Session::new();
        let before = s.tools.presets.len();
        let data = photocraft_paint::tile::b64_encode(&abr_v2());
        let r = s.execute("brush.presets.inspectFile", json!({"data": data, "fileName": "Kit.abr", "group": "Kit"})).unwrap();
        assert_eq!(r["count"], 2);
        assert_eq!(r["format"], "Photoshop");
        assert_eq!(r["presets"][0]["name"], "Hard Round");
        assert_eq!(r["presets"][1]["name"], "9 px Round");
        assert_eq!(s.tools.presets.len(), before, "inspection changes nothing");
        let r = s.execute("brush.presets.importSelection", json!({"data": data, "fileName": "Kit.abr", "group": "Kit", "selected": [1], "select": true})).unwrap();
        assert_eq!(r["count"], 1);
        assert_eq!(r["imported"], json!(["9 px Round"]));
        assert_eq!(s.tools.presets.len(), before + 1);
        assert!(s.tools.presets.iter().any(|p| p.name == "9 px Round" && p.group == "Kit" && !p.builtin));
    }

    #[test]
    fn shared_pcpresets_round_trip_into_a_brush_group() {
        let mut s = Session::new();
        let base = s.tools.presets[0].clone();
        for name in ["Pack A", "Pack B"] {
            let mut p = base.clone();
            p.id = photocraft_paint::BrushPreset::new_id();
            p.name = name.into();
            p.group = "Kit".into();
            p.builtin = false;
            s.tools.presets.push(p);
        }
        let out = s
            .execute("edit.presets.exportImportPresets", json!({"action": "export", "kinds": ["brushes"], "includeBuiltins": true, "names": ["Pack A", "Pack B"]}))
            .unwrap();
        assert_eq!(out["data"]["brushes"].as_array().map(Vec::len), Some(2));
        let data = photocraft_paint::tile::b64_encode(&serde_json::to_vec(&out["data"]).unwrap());
        let r = s.execute("brush.presets.inspectFile", json!({"data": data, "fileName": "Shared.pcpresets"})).unwrap();
        assert_eq!(r["count"], 2);
        assert_eq!(r["presets"][0]["name"], "Pack A");
        let r = s.execute("brush.presets.importSelection", json!({"data": data, "fileName": "Shared.pcpresets", "selected": [0]})).unwrap();
        assert_eq!(r["count"], 1);
        assert_eq!(r["group"], "Shared");
        let p = s.tools.presets.iter().find(|p| p.group == "Shared" && p.name.starts_with("Pack A")).expect("imported into a brush group");
        assert!(!p.builtin);
    }

    /// A `.pcpresets` export is a ZIP pack (`presets.json` + `images/*.png`) rather than one
    /// inline-base64 JSON; importing its bytes restores every bitmap unchanged.
    #[test]
    fn zipped_pcpresets_pack_externalises_bitmaps_as_images() {
        use photocraft_paint::brush::{Pattern, TipShape};
        use photocraft_paint::tile::GrayTile;
        let mut s = Session::new();
        let mut p = s.tools.presets[0].clone();
        p.id = photocraft_paint::BrushPreset::new_id();
        p.name = "Packed".into();
        p.group = "Kit".into();
        p.builtin = false;
        let tip = GrayTile::from_fn(32, 24, |x, y| ((x * 7 + y * 11) % 23) as f32 / 23.0);
        let pattern = GrayTile::from_fn(8, 8, |x, y| ((x + y) % 5) as f32 / 4.0);
        p.brush.tip = TipShape::Sampled(tip.clone());
        p.brush.texture.enabled = true;
        p.brush.texture.pattern = Pattern::Tile(pattern.clone());
        s.tools.presets.push(p);
        let out = s
            .execute("edit.presets.exportImportPresets", json!({"action": "export", "kinds": ["brushes"], "names": ["Packed"], "container": true}))
            .unwrap();
        let bytes = photocraft_paint::tile::b64_decode(out["bytes"].as_str().unwrap()).unwrap();
        assert!(bytes.starts_with(b"PK\x03\x04"));
        assert!(bytes.windows(b"presets.json".len()).any(|w| w == b"presets.json"));
        assert!(bytes.windows(b"images/".len()).any(|w| w == b"images/"));
        let legacy = s.execute("edit.presets.exportImportPresets", json!({"action": "export", "kinds": ["brushes"], "names": ["Packed"]})).unwrap();
        assert!(bytes.len() < serde_json::to_vec(&legacy["data"]).unwrap().len());
        let data = photocraft_paint::tile::b64_encode(&bytes);
        let r = s.execute("brush.presets.importSelection", json!({"data": data, "fileName": "Pack.pcpresets", "group": "Pack"})).unwrap();
        assert_eq!(r["count"], 1);
        let got = s.tools.presets.iter().find(|p| p.group == "Pack" && p.name == "Packed").unwrap();
        assert_eq!(got.brush.tip, TipShape::Sampled(tip.clone()));
        assert_eq!(got.brush.texture.pattern, Pattern::Tile(pattern));
        let mut t = Session::new();
        let r = t.execute("edit.presets.exportImportPresets", json!({"action": "import", "kinds": ["brushes"], "bytes": out["bytes"]})).unwrap();
        assert_eq!(r["brushes"], 1);
        assert_eq!(t.tools.presets.iter().find(|p| p.name == "Packed").unwrap().brush.tip, TipShape::Sampled(tip));
    }

    /// Re-importing a shared pack overwrites the presets it brought in place, matched by their
    /// internal id, so no second copy appears. Editing a preset's settings gives it a new id:
    /// importing the original pack again keeps the edited brush (neither overwriting it nor
    /// adding a duplicate of the original).
    #[test]
    fn shared_pack_reimport_overwrites_by_id_and_keeps_edited_presets() {
        let ids = [photocraft_paint::BrushPreset::new_id(), photocraft_paint::BrushPreset::new_id()];
        let pack = |a_size: f32, b_size: f32| -> String {
            let mut src = Session::new();
            for (i, (name, size)) in [("Pack A", a_size), ("Pack B", b_size)].into_iter().enumerate() {
                let mut p = src.tools.presets[0].clone();
                p.id = ids[i].clone();
                p.name = name.into();
                p.group = "Kit".into();
                p.builtin = false;
                p.brush.size = size;
                src.tools.presets.push(p);
            }
            let out = src
                .execute("edit.presets.exportImportPresets", json!({"action": "export", "kinds": ["brushes"], "names": ["Pack A", "Pack B"]}))
                .unwrap();
            photocraft_paint::tile::b64_encode(&serde_json::to_vec(&out["data"]).unwrap())
        };
        let mut t = Session::new();
        let r = t.execute("brush.presets.importSelection", json!({"data": pack(10.0, 10.0), "fileName": "Shared.pcpresets"})).unwrap();
        assert_eq!((r["count"].as_u64(), r["skipped"].as_u64()), (Some(2), Some(0)));
        assert_eq!(t.tools.presets.iter().filter(|p| !p.builtin).count(), 2);
        let pos_b = t.tools.presets.iter().position(|p| p.name == "Pack B").unwrap();
        let size = |t: &Session, name: &str| t.tools.presets.iter().find(|p| p.name == name).map(|p| p.brush.size);
        let id_of = |t: &Session, name: &str| t.tools.presets.iter().find(|p| p.name == name).map(|p| p.id.clone());

        // Same pack again: matched by id, overwritten in place, nothing added.
        let r = t.execute("brush.presets.importSelection", json!({"data": pack(10.0, 10.0), "fileName": "Shared.pcpresets"})).unwrap();
        assert_eq!((r["count"].as_u64(), r["skipped"].as_u64()), (Some(2), Some(0)));
        assert_eq!(t.tools.presets.iter().filter(|p| !p.builtin).count(), 2);
        assert_eq!(t.tools.presets.iter().position(|p| p.name == "Pack B"), Some(pos_b), "overwritten in the same slot");

        // The user edits Pack A's settings: its internal id changes.
        let id_before = id_of(&t, "Pack A").unwrap();
        t.tools.brush.size = 42.0;
        t.execute("brush.presets.update", json!({"name": "Pack A"})).unwrap();
        assert_ne!(id_of(&t, "Pack A").unwrap(), id_before, "editing the settings gives a new id");
        assert_eq!(size(&t, "Pack A"), Some(42.0));

        // A newer share: Pack B (not edited) is overwritten, Pack A (edited) is kept and the
        // original is not added beside it.
        let r = t.execute("brush.presets.importSelection", json!({"data": pack(20.0, 30.0), "fileName": "Shared.pcpresets"})).unwrap();
        assert_eq!(r["imported"], json!(["Pack B"]));
        assert_eq!((r["count"].as_u64(), r["skipped"].as_u64()), (Some(1), Some(1)));
        assert_eq!(size(&t, "Pack A"), Some(42.0), "the edited preset is kept");
        assert_eq!(size(&t, "Pack B"), Some(30.0), "the unedited preset is overwritten");
        assert_eq!(t.tools.presets.iter().filter(|p| p.name == "Pack A" || p.name == "Pack B").count(), 2, "no duplicates");
    }

    #[test]
    fn abr_files_get_a_larger_size_cap() {
        // 1 GiB on 64-bit; 32-bit (wasm) keeps 512 MiB so a big file fails cleanly instead of aborting.
        const WANT: u64 = if cfg!(target_pointer_width = "64") { 1 << 30 } else { 512 << 20 };
        const _: () = assert!(MAX_ABR_FILE_BYTES == WANT && MAX_ABR_FILE_BYTES >= MAX_FILE_BYTES);
        let dir = std::env::temp_dir().join(format!("pc-abr-cap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cap.abr");
        std::fs::write(&path, [0u8; 10]).unwrap();
        let p = json!({"path": path.to_string_lossy()});
        assert!(file_bytes_limited(&p, "t", "f", 10).is_ok());
        assert!(file_bytes_limited(&p, "t", "f", 9).is_err(), "a file over the cap is refused before reading");
        // A sparse file between the two caps: refused as a .grd, which is checked before reading.
        let big = dir.join("big.grd");
        std::fs::File::create(&big).unwrap().set_len(MAX_FILE_BYTES + 1).unwrap();
        let err = Session::new().execute("gradient.presets.importGrd", json!({"path": big.to_string_lossy()})).unwrap_err();
        assert!(err.to_string().contains("too large"), "{err}");
        let data = json!({"data": "A".repeat(16)});
        assert!(file_bytes_limited(&data, "t", "f", 12).is_ok());
        assert!(file_bytes_limited(&data, "t", "f", 8).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unique_names() {
        let mut taken = UniqueNames::new(["A", "a 2"]);
        assert_eq!(taken.unique("a"), "a 3");
        assert_eq!(taken.unique("B"), "B");
    }
}
