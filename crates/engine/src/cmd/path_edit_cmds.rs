//! Point-level path edits, what Photoshop's Direct Selection (A), Convert Point and Add / Delete
//! Anchor Point tools do on the canvas: move anchors, drag direction handles, bend segments,
//! convert points, and insert or remove anchors. The
//! geometry is `photocraft_vector::edit`; the canvas previews a drag with it and commits the
//! whole drag as one command (one history step).
//!
//! Every command targets a path like `path.transform`: `"name":"work"` (default), a saved path's
//! name, or `"layer"` with `"layer":id?` for a shape layer's path (re-rendered; it stops being a
//! live shape), a layer's vector mask, or type on a path's Type Path (`"typePath":true` when the
//! type layer also has a vector mask). Knots are addressed by `subpath` and `knot` index, as
//! listed by `path.info`, and the result is `{name, path}` in the compact JSON form.

use photocraft_doc::vector::{LiveShape, Subpath};
use photocraft_doc::{LayerContent, Path, PathOp};
use photocraft_geom::Point;
use photocraft_vector::edit::{self, Handle};
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::vector_cmds::{bad, has_doc, layer_id, nums, path_json, path_mut, pt, with_shape};
use crate::{Result, Session};

/// Coordinates and offsets beyond this are mistakes (the same bound as `path.transform`).
const MAX: f64 = 1_000_000.0;

fn finite(v: [f64; 2]) -> bool {
    v.iter().all(|c| c.is_finite() && c.abs() <= MAX)
}

fn offset(cmd: &str, p: &Value) -> Result<[f64; 2]> {
    nums::<2>(p, "move").filter(|d| finite(*d)).ok_or_else(|| bad(cmd, "`move` must be [dx, dy] with finite numbers of magnitude at most 1000000"))
}

fn point(cmd: &str, p: &Value, key: &str) -> Result<Option<Point>> {
    p.get(key)
        .map(|v| {
            pt(v).filter(|q| finite([q.x, q.y])).ok_or_else(|| bad(cmd, format!("`{key}` must be [x, y] with finite numbers of magnitude at most 1000000")))
        })
        .transpose()
}

fn index(cmd: &str, p: &Value, key: &str) -> Result<usize> {
    p.get(key).and_then(Value::as_u64).and_then(|i| usize::try_from(i).ok()).ok_or_else(|| bad(cmd, format!("missing `{key}` index")))
}

fn knot(cmd: &str, p: &Value) -> Result<[usize; 2]> {
    Ok([index(cmd, p, "subpath")?, index(cmd, p, "knot")?])
}

/// The offset every knot (and its handles) of `b` was moved by from `a`, when both subpaths
/// have the same knots and `b` is `a` translated by that one offset.
fn subpath_translation(a: &Subpath, b: &Subpath) -> Option<[f64; 2]> {
    if a.knots.len() != b.knots.len() || a.closed != b.closed {
        return None;
    }
    let mut d: Option<[f64; 2]> = None;
    for (ka, kb) in a.knots.iter().zip(&b.knots) {
        if ka.smooth != kb.smooth {
            return None;
        }
        let delta = [kb.anchor.x - ka.anchor.x, kb.anchor.y - ka.anchor.y];
        match d {
            Some(d) if (delta[0] - d[0]).abs() > 1e-9 || (delta[1] - d[1]).abs() > 1e-9 => return None,
            Some(_) => {}
            None => d = Some(delta),
        }
        for (ca, cb) in [(ka.in_ctrl, kb.in_ctrl), (ka.out_ctrl, kb.out_ctrl)] {
            if (cb.x - ca.x - delta[0]).abs() > 1e-9 || (cb.y - ca.y - delta[1]).abs() > 1e-9 {
                return None;
            }
        }
    }
    d
}

fn subpaths_match(a: &Subpath, b: &Subpath) -> bool {
    let close = |p: Point, q: Point| (p.x - q.x).abs() <= 1e-7 && (p.y - q.y).abs() <= 1e-7;
    a.closed == b.closed
        && a.knots.len() == b.knots.len()
        && a.knots.iter().zip(&b.knots).all(|(ka, kb)| {
            ka.smooth == kb.smooth && close(ka.anchor, kb.anchor) && close(ka.in_ctrl, kb.in_ctrl) && close(ka.out_ctrl, kb.out_ctrl)
        })
}

/// The live shape parameters shifted by `d`: a whole component moved with ⌘/Ctrl or ⇧ keeps its
/// live rectangle/ellipse/polygon/line/arrow parameters.
fn translate_live(live: &LiveShape, d: [f64; 2]) -> LiveShape {
    let rect = |r: [f64; 4]| [r[0] + d[0], r[1] + d[1], r[2], r[3]];
    let pt = |p: [f64; 2]| [p[0] + d[0], p[1] + d[1]];
    match live.clone() {
        LiveShape::Rect { rect: r, radii } => LiveShape::Rect { rect: rect(r), radii },
        LiveShape::Ellipse { rect: r } => LiveShape::Ellipse { rect: rect(r) },
        LiveShape::Polygon { rect: r, sides, star_ratio, corner_radius } => LiveShape::Polygon { rect: rect(r), sides, star_ratio, corner_radius },
        LiveShape::ArrowLine { from, to, weight, start, end, width, length, concavity } => {
            LiveShape::ArrowLine { from: pt(from), to: pt(to), weight, start, end, width, length, concavity }
        }
        LiveShape::Line { from, to, weight } => LiveShape::Line { from: pt(from), to: pt(to), weight },
    }
}

/// `sp`'s rectangle when it is exactly the rounded rectangle `radii` over its anchor bounds:
/// parallel edges and corners kept while points moved with ⇧, so the radii can still be set.
fn fitted_rect(sp: &Subpath, radii: [f64; 4]) -> Option<[f64; 4]> {
    if !sp.closed || sp.knots.len() < 4 {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for k in &sp.knots {
        if !k.anchor.x.is_finite() || !k.anchor.y.is_finite() {
            return None;
        }
        x0 = x0.min(k.anchor.x);
        y0 = y0.min(k.anchor.y);
        x1 = x1.max(k.anchor.x);
        y1 = y1.max(k.anchor.y);
    }
    if !(x1 > x0 && y1 > y0) {
        return None;
    }
    let rect = [x0, y0, x1 - x0, y1 - y0];
    let generated = photocraft_vector::shapes::rounded_rect(x0, y0, x1 - x0, y1 - y0, radii);
    let [candidate] = generated.subpaths.as_slice() else { return None };
    subpaths_match(candidate, sp).then_some(rect)
}

/// Keeps the live parameters of one edited subpath:
/// - moved as a whole (translated anchors and handles) → the same live shape shifted by that offset;
/// - a rectangle whose corner/edge points moved keeping horizontal/vertical edges → a live
///   rectangle with the new bounds and the same radii (regenerated to canonical exact geometry).
/// Returns the live shape and whether the subpath should be regenerated from it.
fn preserve_subpath(before: &Subpath, after: &Subpath, live: &LiveShape) -> Option<(LiveShape, bool)> {
    if let Some(d) = subpath_translation(before, after) {
        return Some((translate_live(live, d), false));
    }
    if let LiveShape::Rect { radii, .. } = live {
        if let Some(rect) = fitted_rect(after, *radii) {
            return Some((LiveShape::Rect { rect, radii: *radii }, true));
        }
    }
    None
}

fn regenerate_subpath(live: &LiveShape, old: &Subpath) -> Option<Subpath> {
    let mut sp = photocraft_vector::shapes::live_path(live).subpaths.into_iter().next()?;
    sp.op = old.op;
    Some(sp)
}

/// After `f` edited a shape's path: preserves the layer's `live` and per-component live shapes
/// that still describe their edited subpaths, dropping only the ones the edit broke.
fn preserve_lives(before: &Path, after: &mut Path, live: Option<LiveShape>, mut components: Vec<Option<LiveShape>>) -> (Option<LiveShape>, Vec<Option<LiveShape>>) {
    if before.subpaths.len() != after.subpaths.len() {
        return (None, Vec::new());
    }
    let mut new_live = None;
    if let Some(l) = live.as_ref().filter(|_| before.subpaths.len() == 1) {
        if let Some((nl, regen)) = preserve_subpath(&before.subpaths[0], &after.subpaths[0], l) {
            if regen && let Some(sp) = regenerate_subpath(&nl, &after.subpaths[0]) {
                after.subpaths[0] = sp;
            }
            new_live = Some(nl);
        }
    }
    if !components.is_empty() {
        if components.len() != before.subpaths.len() {
            components.clear();
        } else {
            for i in 0..before.subpaths.len() {
                let Some(l) = components[i].clone() else { continue };
                if subpaths_match(&before.subpaths[i], &after.subpaths[i]) {
                    continue;
                }
                match preserve_subpath(&before.subpaths[i], &after.subpaths[i], &l) {
                    Some((nl, regen)) => {
                        if regen && let Some(sp) = regenerate_subpath(&nl, &after.subpaths[i]) {
                            after.subpaths[i] = sp;
                        }
                        components[i] = Some(nl);
                    }
                    None => components[i] = None,
                }
            }
        }
    }
    (new_live, components)
}

/// Applies `f` to the targeted path in one undoable step labelled `label`.
fn edit_path(s: &mut Session, cmd: &str, p: &Value, label: &str, f: impl FnOnce(&mut Path) -> std::result::Result<(), String>) -> Result<Value> {
    // A malformed target is an error, never a silent edit of the Work Path or the active layer.
    let name = match p.get("name") {
        Some(v) => v.as_str().ok_or_else(|| bad(cmd, "`name` must be a path name, \"work\" or \"layer\""))?,
        None => "work",
    }
    .to_owned();
    if name == "layer" && p.get("layer").is_some_and(|v| !v.is_u64()) {
        return Err(bad(cmd, "`layer` must be a layer id"));
    }
    let layer = if name == "layer" { Some(layer_id(s, p)?) } else { None };
    // Type on a path: its own path, the text laid along it again (#9114). A vector mask on the
    // layer stays what `"layer"` edits, as with `path.info`, unless `"typePath": true`.
    let type_path = p.get("typePath").and_then(Value::as_bool).unwrap_or(false);
    let typed = layer.filter(|id| {
        s.active().and_then(|d| d.doc.layer(*id)).is_some_and(|l| {
            matches!(&l.content, LayerContent::Text(t) if crate::type_extra_cmds::type_path(t).is_some()) && (type_path || l.vector_mask.is_none())
        })
    });
    if let Some(id) = typed {
        let path = crate::type_extra_cmds::with_text(s, &json!({"layer": id.0}), label, |t, _| {
            let mut path = crate::type_extra_cmds::type_path(t).ok_or_else(|| bad(cmd, "the type layer is not on a path"))?;
            f(&mut path).map_err(|e| bad(cmd, e))?;
            crate::type_extra_cmds::set_type_path(t, &path)?;
            Ok(path_json(&path))
        })?;
        return Ok(json!({ "name": name, "path": path }));
    }
    let shape = layer.filter(|id| s.active().and_then(|d| d.doc.layer(*id)).is_some_and(|l| matches!(l.content, LayerContent::Shape(_))));
    let path = match shape {
        Some(id) => with_shape(s, id, label, |sh, _| {
            let before = sh.path.clone();
            let old_components = before.components().len();
            f(&mut sh.path).map_err(|e| bad(cmd, e))?;
            let (live, components) = preserve_lives(&before, &mut sh.path, sh.live.clone(), sh.component_live.clone());
            sh.live = live;
            sh.component_live = components;
            if old_components != sh.path.components().len() {
                sh.component_styles.clear();
            } else {
                sh.reconcile_component_styles();
            }
            sh.psd_raw = None;
            Ok(path_json(&sh.path))
        })?,
        None => s.edit(label, |doc, _| {
            let path = path_mut(doc, &name, layer)?;
            f(path).map_err(|e| bad(cmd, e))?;
            Ok(path_json(path))
        })?,
    };
    Ok(json!({ "name": name, "path": path }))
}

fn move_anchors(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "path.moveAnchors";
    let anchors: Vec<[usize; 2]> = p
        .get("anchors")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| bad(CMD, "`anchors` must list [subpath, knot] pairs"))?
        .iter()
        .map(|a| {
            let n = |i: usize| a.get(i).and_then(Value::as_u64).and_then(|v| usize::try_from(v).ok());
            n(0).zip(n(1)).map(|(s, k)| [s, k]).ok_or_else(|| bad(CMD, "each anchor is [subpath, knot]"))
        })
        .collect::<Result<_>>()?;
    let d = offset(CMD, p)?;
    if p.get("curvature").and_then(Value::as_bool).unwrap_or(false) {
        return edit_path(s, CMD, p, "Drag Anchor Points", |path| edit::move_anchors_curvature(path, &anchors, d));
    }
    edit_path(s, CMD, p, "Drag Anchor Points", |path| edit::move_anchors(path, &anchors, d))
}

fn move_handle(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "path.moveHandle";
    let k = knot(CMD, p)?;
    let h = p.get("handle").and_then(Value::as_str).and_then(Handle::parse).ok_or_else(|| bad(CMD, "`handle` must be \"in\" or \"out\""))?;
    let to = point(CMD, p, "to")?.ok_or_else(|| bad(CMD, "missing `to`"))?;
    let independent = p.get("independent").and_then(Value::as_bool).unwrap_or(false);
    edit_path(s, CMD, p, "Drag Direction Point", |path| edit::move_handle(path, k, h, to, independent))
}

fn bend_segment(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "path.bendSegment";
    let k = knot(CMD, p)?;
    let t = match p.get("t") {
        Some(v) => v.as_f64().filter(|t| (0.0..=1.0).contains(t)).ok_or_else(|| bad(CMD, "`t` must be between 0 and 1"))?,
        None => 0.5,
    };
    let d = offset(CMD, p)?;
    edit_path(s, CMD, p, "Drag Segment", |path| edit::bend_segment(path, k, t, d))
}

fn convert_point(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "path.convertPoint";
    let k = knot(CMD, p)?;
    if p.get("curvature").and_then(Value::as_bool).unwrap_or(false) {
        return edit_path(s, CMD, p, "Convert Point", |path| edit::toggle_curvature_point(path, k));
    }
    let out = point(CMD, p, "out")?;
    edit_path(s, CMD, p, "Convert Point", |path| edit::convert_point(path, k, out))
}

fn add_anchor(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "path.addAnchor";
    let k = knot(CMD, p)?;
    let t = match p.get("t") {
        Some(v) => v.as_f64().filter(|t| *t > 0.0 && *t < 1.0).ok_or_else(|| bad(CMD, "`t` must be strictly between 0 and 1"))?,
        None => 0.5,
    };
    let mut added = None;
    let mut r = edit_path(s, CMD, p, "Add Anchor Point", |path| {
        added = Some(edit::add_anchor(path, k, t)?);
        Ok(())
    })?;
    if let (Some(o), Some([sp, kn])) = (r.as_object_mut(), added) {
        o.insert("anchor".into(), json!({"subpath": sp, "knot": kn}));
    }
    Ok(r)
}

fn delete_anchor(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "path.deleteAnchor";
    let k = knot(CMD, p)?;
    let mut removed = false;
    let mut r = edit_path(s, CMD, p, "Delete Anchor Point", |path| {
        removed = edit::delete_anchor(path, k)?;
        Ok(())
    })?;
    if let Some(o) = r.as_object_mut() {
        o.insert("subpathRemoved".into(), json!(removed));
    }
    Ok(r)
}

/// Merge Shape Components on a path (the Pen's and Path Selection's Path Operations menu): the
/// components' operations are baked into plain combined outlines, as for a shape layer.
fn merge_components(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "path.mergeShapeComponents";
    let tol = match p.get("tolerance") {
        Some(v) => v.as_f64().filter(|t| t.is_finite()).ok_or_else(|| bad(CMD, "`tolerance` must be a number"))?.clamp(0.05, 10.0),
        None => 0.1,
    };
    let mask = p.get("name").and_then(Value::as_str) == Some("layer")
        && layer_id(s, p).ok().and_then(|id| s.active()?.doc.layer(id).map(|l| !matches!(l.content, LayerContent::Shape(_)))).unwrap_or(false);
    edit_path(s, CMD, p, "Merge Shape Components", |path| {
        let mut merged = crate::vector_cmds::bake_path(path, tol).map_err(|e| e.to_string())?;
        // Components that cancel out cover nothing, but an empty vector mask reveals the whole
        // layer (hides it when inverted): flip it so the mask still shows what it did.
        if mask && merged.is_empty() && !path.is_empty() {
            merged.inverted = !path.inverted;
        }
        *path = merged;
        Ok(())
    })
}

/// The Path Operations menu (or + / −) with path components selected: the components holding
/// `subpaths` take `op`, the way Photoshop changes the operation of the selected components. A
/// component's operation lives on its first subpath; the subpaths joined to it keep theirs. The
/// first component is what the others combine with and always draws as Combine
/// (`Path::effective_op`), so it keeps its operation; naming only it is refused.
fn set_operation(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "path.setOperation";
    let op = p
        .get("op")
        .and_then(Value::as_str)
        .and_then(crate::vector_cmds::op_from)
        .filter(|op| *op != PathOp::Join)
        .ok_or_else(|| bad(CMD, "`op` must be \"combine\", \"subtract\", \"intersect\" or \"exclude\""))?;
    let subpaths: Vec<usize> = p
        .get("subpaths")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| bad(CMD, "`subpaths` must list subpath indices"))?
        .iter()
        .map(|v| v.as_u64().and_then(|i| usize::try_from(i).ok()).ok_or_else(|| bad(CMD, "each subpath is an index")))
        .collect::<Result<_>>()?;
    edit_path(s, CMD, p, "Path Operation", |path| {
        let components = path.components();
        let mut heads = Vec::with_capacity(subpaths.len());
        for i in &subpaths {
            let c = components.iter().find(|c| c.contains(i)).ok_or_else(|| format!("no subpath {i} (the path has {})", path.subpaths.len()))?;
            if c.start != 0 {
                heads.push(c.start);
            }
        }
        if heads.is_empty() {
            return Err("the first component always combines: it is the shape the others act on".into());
        }
        for h in heads {
            if let Some(sp) = path.subpaths.get_mut(h) {
                sp.op = op;
            }
        }
        Ok(())
    })
}

/// Copies the components holding `subpaths` inside the same path and layer (a Shape tool's
/// ⌘⌥-drag). Original components stay put; the copies are appended and returned with their new
/// head subpath indices and anchors. A compound shape keeps the live parameters of the original
/// components (a single live shape turns compound) and copies the component's paint override.
fn duplicate_components(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "path.duplicateComponents";
    let requested: Vec<usize> = p
        .get("subpaths")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| bad(CMD, "`subpaths` must list subpath indices"))?
        .iter()
        .map(|v| v.as_u64().and_then(|i| usize::try_from(i).ok()).ok_or_else(|| bad(CMD, "each subpath is an index")))
        .collect::<Result<_>>()?;
    let name = match p.get("name") {
        Some(v) => v.as_str().ok_or_else(|| bad(CMD, "`name` must be a path name, \"work\" or \"layer\""))?,
        None => "work",
    }
    .to_owned();
    if name == "layer" && p.get("layer").is_some_and(|v| !v.is_u64()) {
        return Err(bad(CMD, "`layer` must be a layer id"));
    }
    let layer = if name == "layer" { Some(layer_id(s, p)?) } else { None };
    let type_path = p.get("typePath").and_then(Value::as_bool).unwrap_or(false);
    let typed = layer.filter(|id| {
        s.active().and_then(|d| d.doc.layer(*id)).is_some_and(|l| {
            matches!(&l.content, LayerContent::Text(t) if crate::type_extra_cmds::type_path(t).is_some()) && (type_path || l.vector_mask.is_none())
        })
    });
    if typed.is_none()
        && let Some(id) = layer.filter(|id| s.active().and_then(|d| d.doc.layer(*id)).is_some_and(|l| matches!(l.content, LayerContent::Shape(_))))
    {
        let mut new_heads = Vec::new();
        let mut new_anchors: Vec<[usize; 2]> = Vec::new();
        let path = with_shape(s, id, "Duplicate Shape Components", |sh, _| {
            let comps = sh.path.components();
            let mut ranges = Vec::new();
            for i in &requested {
                let c = comps.iter().find(|c| c.contains(i)).ok_or_else(|| bad(CMD, format!("no subpath {i} (the path has {})", sh.path.subpaths.len())))?;
                if !ranges.contains(c) {
                    ranges.push(c.clone());
                }
            }
            let old_len = sh.path.subpaths.len();
            let old_components = comps.len();
            // A single live shape turns compound: its live parameters stay with its component.
            if sh.component_live.is_empty()
                && let Some(live) = sh.live.take()
            {
                let mut lives = vec![None; old_len];
                if let Some(slot) = lives.first_mut() {
                    *slot = Some(live);
                }
                sh.component_live = lives;
            }
            if !sh.component_live.is_empty() {
                sh.component_live.resize(old_len, None);
            }
            let styles_were_present = !sh.component_styles.is_empty();
            if styles_were_present && sh.component_styles.len() != old_components {
                sh.component_styles.resize(old_components, None);
            }
            let mut copied_styles = Vec::new();
            for range in &ranges {
                let comp_index = comps.iter().position(|c| c == range).unwrap_or(0);
                let live = sh.component_live.get(range.start).cloned().flatten();
                let style = styles_were_present.then(|| sh.component_styles.get(comp_index).cloned().flatten());
                let mut head = None;
                for (j, si) in range.clone().enumerate() {
                    let mut sp = sh.path.subpaths[si].clone();
                    if j == 0 {
                        sp.op = sh.path.effective_op(range.start);
                        head = Some(sh.path.subpaths.len());
                    }
                    let at = sh.path.subpaths.len();
                    sh.path.subpaths.push(sp);
                    if !sh.component_live.is_empty() {
                        sh.component_live.push(if j == 0 { live.clone() } else { None });
                    }
                    for k in 0..sh.path.subpaths[at].knots.len() {
                        new_anchors.push([at, k]);
                    }
                }
                if let Some(h) = head {
                    new_heads.push(h);
                }
                if let Some(style) = style {
                    copied_styles.push(style);
                }
            }
            if styles_were_present {
                sh.component_styles.extend(copied_styles);
                let total = sh.path.components().len();
                sh.component_styles.resize(total, None);
            }
            sh.live = None;
            sh.psd_raw = None;
            photocraft_vector::flatten::validate_shape(&sh.path, sh.stroke.as_ref()).map_err(|e| bad(CMD, e))?;
            Ok(path_json(&sh.path))
        })?;
        return Ok(json!({"name": name, "path": path, "heads": new_heads, "anchors": new_anchors}));
    }
    let mut result = None;
    let r = edit_path(s, CMD, p, "Duplicate Path Components", |path| {
        let comps = path.components();
        let mut ranges = Vec::new();
        for i in &requested {
            let c = comps.iter().find(|c| c.contains(i)).ok_or_else(|| format!("no subpath {i} (the path has {})", path.subpaths.len()))?;
            if !ranges.contains(c) {
                ranges.push(c.clone());
            }
        }
        let mut heads = Vec::new();
        let mut anchors = Vec::new();
        for range in ranges {
            let mut head = None;
            for (j, si) in range.clone().enumerate() {
                let mut sp = path.subpaths[si].clone();
                if j == 0 {
                    sp.op = path.effective_op(range.start);
                    head = Some(path.subpaths.len());
                }
                let at = path.subpaths.len();
                path.subpaths.push(sp);
                for k in 0..path.subpaths[at].knots.len() {
                    anchors.push([at, k]);
                }
            }
            if let Some(h) = head {
                heads.push(h);
            }
        }
        result = Some((heads, anchors));
        Ok(())
    })?;
    let (heads, anchors) = result.unwrap_or_default();
    Ok(json!({"name": r["name"].clone(), "path": r["path"].clone(), "heads": heads, "anchors": anchors}))
}

pub fn specs() -> Vec<CommandSpec> {
    const TARGET: &str = r#""name":str|"work"|"layer"="work","layer":id? (with "layer": a shape layer's path, a vector mask, or else type on a path's Type Path),"typePath":bool=false (with "layer": the Type Path even when the type layer has a vector mask)"#;
    let spec = |id: &'static str, label: &'static str, params: String, run: fn(&mut Session, &Value) -> Result<Value>| CommandSpec {
        id,
        label,
        menu: &[],
        shortcut: None,
        params: crate::vector_cmds::leak(format!("{{{TARGET},{params}}} → {{name,path}}")),
        enabled: has_doc,
        run,
        journal: true,
    };
    vec![
        spec("path.moveAnchors", "Drag Anchor Points", r#""anchors":[[subpath,knot],…],"move":[dx,dy],"curvature":bool=false (anchors move with their handles; Direct Selection drag. curvature = the Curvature Pen's drag: every smooth knot of the touched subpaths gets its handles recomputed so the curve flows through the anchors)"#.into(), move_anchors),
        spec(
            "path.moveHandle",
            "Drag Direction Point",
            r#""subpath":i,"knot":j,"handle":"in|out","to":[x,y],"independent":bool=false (a smooth point turns its other handle to stay collinear; independent = ⌥ / Convert Point, makes a corner)"#.into(),
            move_handle,
        ),
        spec(
            "path.bendSegment",
            "Drag Segment",
            r#""subpath":i,"knot":j (the segment leaving it),"t":0..1=0.5 (where it was grabbed),"move":[dx,dy] (a straight segment moves with its anchors; a curve reshapes through the dragged point)"#.into(),
            bend_segment,
        ),
        spec(
            "path.convertPoint",
            "Convert Point",
            r#""subpath":i,"knot":j,"out":[x,y]? (none: corner with retracted handles; given: smooth with this out handle and its mirror),"curvature":bool=false (the Curvature Pen's double-click: toggles smooth/corner and reflows the smooth knots of the subpath; out ignored)"#.into(),
            convert_point,
        ),
        spec(
            "path.addAnchor",
            "Add Anchor Point",
            r#""subpath":i,"knot":j (the segment leaving it),"t":0<t<1=0.5 (where on the segment) (a curve is split there without changing its shape and gets a smooth anchor; a straight segment gets a corner) (the result also has anchor:{subpath,knot})"#.into(),
            add_anchor,
        ),
        spec(
            "path.deleteAnchor",
            "Delete Anchor Point",
            r#""subpath":i,"knot":j (its neighbours are joined, keeping their handles; a subpath's last anchor removes the subpath; the path's only anchor is refused) (the result also has subpathRemoved:bool)"#.into(),
            delete_anchor,
        ),
        spec(
            "path.mergeShapeComponents",
            "Merge Shape Components",
            r#""tolerance":px=0.1 (bakes the components' path operations into plain combined outlines, traced from the exact coverage)"#.into(),
            merge_components,
        ),
        spec(
            "path.setOperation",
            "Path Operation",
            r#""subpaths":[i,…],"op":"combine|subtract|intersect|exclude" (the shape components holding these subpaths take the operation; the first component always combines and keeps its own; the Path Operations menu with components selected)"#.into(),
            set_operation,
        ),
        spec(
            "path.duplicateComponents",
            "Duplicate Shape Components",
            r#""subpaths":[i,…] (the components holding these subpaths are copied in the same path and layer, originals stay; the copies are appended; the result also has heads:[new subpath,…] and anchors:[[subpath,knot],…])"#.into(),
            duplicate_components,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use photocraft_doc::{LayerId, PathOp, ShapeLayer};
    use serde_json::json;

    use crate::Session;

    fn session() -> Session {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 120, "height": 100, "background": "white"})).unwrap();
        s
    }

    fn square() -> serde_json::Value {
        json!({"subpaths": [{"closed": true, "knots": [[10, 10], [60, 10], [60, 60], [10, 60]]}]})
    }

    fn anchor(v: &serde_json::Value, k: usize) -> [f64; 2] {
        serde_json::from_value(v["path"]["subpaths"][0]["knots"][k]["anchor"].clone()).unwrap()
    }

    fn work(s: &Session) -> photocraft_doc::Path {
        s.active().unwrap().doc.work_path.clone().unwrap()
    }

    #[test]
    fn anchors_move_in_one_undoable_step() {
        let mut s = session();
        s.execute("path.set", json!({"path": square()})).unwrap();
        let before = work(&s);
        let r = s.execute("path.moveAnchors", json!({"anchors": [[0, 1], [0, 2]], "move": [5, -3]})).unwrap();
        assert_eq!((anchor(&r, 1), anchor(&r, 2), anchor(&r, 0)), ([65.0, 7.0], [65.0, 57.0], [10.0, 10.0]));
        assert_eq!(s.active().unwrap().history.undo_label(), Some("Drag Anchor Points"));
        assert!(s.undo());
        assert_eq!(work(&s), before);
    }

    #[test]
    fn a_curvature_anchor_drag_reflows_the_smooth_knots() {
        let mut s = session();
        let smooth = |a: [f64; 2]| json!({"anchor": a, "in": a, "out": a, "smooth": true});
        let path = json!({"subpaths": [{"closed": true, "knots": [smooth([0.0, 50.0]), smooth([100.0, 0.0]), smooth([200.0, 50.0]), smooth([100.0, 100.0])]}]});
        s.execute("path.set", json!({"path": path})).unwrap();
        s.execute("path.moveAnchors", json!({"anchors": [[0, 1]], "move": [0, 60], "curvature": true})).unwrap();
        let p = work(&s);
        let pts = [[0.0, 50.0], [100.0, 60.0], [200.0, 50.0], [100.0, 100.0]];
        let want = photocraft_vector::edit::curvature_knots(&pts, &[false; 4], true);
        for (k, w) in p.subpaths[0].knots.iter().zip(want) {
            assert_eq!([[k.anchor.x, k.anchor.y], [k.in_ctrl.x, k.in_ctrl.y], [k.out_ctrl.x, k.out_ctrl.y]], w);
        }
        assert_eq!(s.active().unwrap().history.undo_label(), Some("Drag Anchor Points"));
        assert!(s.execute("path.moveAnchors", json!({"anchors": [[0, 9]], "move": [1, 0], "curvature": true})).is_err());
    }

    #[test]
    fn a_curvature_convert_toggles_the_point_and_reflows() {
        let mut s = session();
        s.execute("path.set", json!({"path": square()})).unwrap();
        let before = work(&s);
        s.execute("path.convertPoint", json!({"subpath": 0, "knot": 1, "curvature": true})).unwrap();
        let k = work(&s).subpaths[0].knots[1];
        assert!(k.smooth && k.in_ctrl != k.anchor && k.out_ctrl != k.anchor, "{k:?}");
        s.execute("path.convertPoint", json!({"subpath": 0, "knot": 1, "curvature": true})).unwrap();
        assert_eq!(work(&s), before);
        assert!(s.execute("path.convertPoint", json!({"subpath": 0, "knot": 9, "curvature": true})).is_err());
    }

    #[test]
    fn a_coalesced_drag_is_one_history_step() {
        let mut s = session();
        s.execute("path.set", json!({"path": square()})).unwrap();
        let steps = s.active().unwrap().history.entries().len();
        for _ in 0..3 {
            s.execute("path.moveAnchors", json!({"anchors": [[0, 0]], "move": [1, 0], "coalesce": "drag-1"})).unwrap();
        }
        assert_eq!(s.active().unwrap().history.entries().len(), steps + 1);
        assert_eq!(work(&s).subpaths[0].knots[0].anchor.x, 13.0);
    }

    #[test]
    fn handles_segments_and_convert_point() {
        let mut s = session();
        s.execute("path.set", json!({"path": square()})).unwrap();
        // Pull smooth handles out of the corner at (60, 10), then turn one: the other follows.
        s.execute("path.convertPoint", json!({"subpath": 0, "knot": 1, "out": [70, 10]})).unwrap();
        let r = s.execute("path.moveHandle", json!({"subpath": 0, "knot": 1, "handle": "out", "to": [60, 20]})).unwrap();
        let k = &r["path"]["subpaths"][0]["knots"][1];
        assert_eq!((k["in"].clone(), k["smooth"].clone()), (json!([60.0, 0.0]), json!(true)));
        let r = s.execute("path.moveHandle", json!({"subpath": 0, "knot": 1, "handle": "in", "to": [50, 0], "independent": true})).unwrap();
        let k = &r["path"]["subpaths"][0]["knots"][1];
        assert_eq!((k["out"].clone(), k["smooth"].clone()), (json!([60.0, 20.0]), json!(false)));
        // The straight bottom edge (2 → 3) drags with its anchors.
        let r = s.execute("path.bendSegment", json!({"subpath": 0, "knot": 2, "move": [0, 8]})).unwrap();
        assert_eq!((anchor(&r, 2), anchor(&r, 3)), ([60.0, 68.0], [10.0, 68.0]));
        let r = s.execute("path.convertPoint", json!({"subpath": 0, "knot": 1})).unwrap();
        assert_eq!(r["path"]["subpaths"][0]["knots"][1]["out"], json!([60.0, 10.0]));
    }

    #[test]
    fn shape_paths_and_vector_masks_are_edited_and_rerendered() {
        for depth in [8, 16, 32] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 120, "height": 100, "depth": depth})).unwrap();
            let id = s.execute("shape.create", json!({"kind": "rect", "rect": [10, 10, 40, 40], "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
            let r = s.execute("path.moveAnchors", json!({"name": "layer", "layer": id, "anchors": [[0, 1], [0, 2]], "move": [30, 0]})).unwrap();
            assert_eq!(anchor(&r, 1), [80.0, 10.0]);
            let st = s.active().unwrap();
            let photocraft_doc::LayerContent::Shape(ShapeLayer { live, cache, .. }) = &st.doc.layer(LayerId(id)).unwrap().content else { panic!("shape") };
            assert_eq!(
                *live,
                Some(photocraft_doc::vector::LiveShape::Rect { rect: [10.0, 10.0, 70.0, 40.0], radii: [0.0; 4] }),
                "the right edge moved parallel: still a live rectangle"
            );
            assert_eq!(cache.as_ref().unwrap().content_bounds().x1, 80, "depth {depth}: re-rendered");
        }
        let mut s = session();
        let id = s.active().unwrap().active_layer.unwrap().0;
        s.execute("layer.vectorMask.add", json!({"layer": id, "path": square()})).unwrap();
        s.execute("path.moveAnchors", json!({"name": "layer", "layer": id, "anchors": [[0, 0]], "move": [-5, -5]})).unwrap();
        let vm = s.active().unwrap().doc.layer(LayerId(id)).unwrap().vector_mask.clone().unwrap();
        assert_eq!(vm.path.subpaths[0].knots[0].anchor, photocraft_geom::Point::new(5.0, 5.0));
    }

    #[test]
    fn moving_rectangle_anchors_that_stay_parallel_keeps_it_live_and_settable() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 160, "height": 160})).unwrap();
        let id = s.execute("shape.create", json!({"kind": "rect", "rect": [20, 20, 60, 40], "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
        let live = |s: &Session| -> Option<photocraft_doc::vector::LiveShape> {
            let st = s.active().unwrap();
            let photocraft_doc::LayerContent::Shape(sh) = &st.doc.layer(LayerId(id)).unwrap().content else { panic!("shape") };
            sh.live.clone()
        };
        // The top edge (knots 0 and 1 of the clockwise rectangle) moved up: the edges stay parallel
        // and the outline is still an axis-aligned rectangle.
        let r = s.execute("path.moveAnchors", json!({"name": "layer", "layer": id, "anchors": [[0, 0], [0, 1]], "move": [0, -10]})).unwrap();
        assert_eq!((anchor(&r, 0), anchor(&r, 1)), ([20.0, 10.0], [80.0, 10.0]));
        assert_eq!(
            live(&s),
            Some(photocraft_doc::vector::LiveShape::Rect { rect: [20.0, 10.0, 60.0, 50.0], radii: [0.0; 4] }),
            "an edge moved in parallel stays a live rectangle"
        );
        // Its corner radius can be set again on the same live shape.
        let r = s.execute("shape.edit", json!({"layer": id, "radii": [8, 8, 8, 8]})).unwrap();
        assert_eq!(r["path"]["subpaths"][0]["knots"].as_array().unwrap().len(), 8, "rounded again");
        assert!(matches!(live(&s), Some(photocraft_doc::vector::LiveShape::Rect { radii, .. }) if radii == [8.0; 4]));
        // Moving every anchor of the rounded rectangle keeps it live too.
        let anchors: Vec<[usize; 2]> = (0..8).map(|k| [0, k]).collect();
        s.execute("path.moveAnchors", json!({"name": "layer", "layer": id, "anchors": anchors, "move": [5, 6]})).unwrap();
        assert_eq!(
            live(&s),
            Some(photocraft_doc::vector::LiveShape::Rect { rect: [25.0, 16.0, 60.0, 50.0], radii: [8.0; 4] }),
            "a moved rounded rectangle stays live"
        );
        // One anchor off the rectangle drops live: the path is no longer a rectangle.
        s.execute("path.moveAnchors", json!({"name": "layer", "layer": id, "anchors": [[0, 0]], "move": [4, 0]})).unwrap();
        assert!(live(&s).is_none(), "no longer a rectangle: a plain path");
    }

    #[test]
    fn compound_shape_components_stay_live_when_added_moved_and_rounded() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 320, "height": 220})).unwrap();
        let id = s.execute("shape.create", json!({"kind": "rect", "rect": [20, 20, 80, 60], "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("shape.edit", json!({"layer": id, "radii": [10, 10, 10, 10]})).unwrap();
        s.execute("shape.create", json!({"kind": "rect", "rect": [170, 40, 90, 70], "fill": "#00ff00", "addTo": id, "op": "combine"})).unwrap();
        let shape = |s: &Session| -> ShapeLayer {
            let st = s.active().unwrap();
            let photocraft_doc::LayerContent::Shape(sh) = &st.doc.layer(LayerId(id)).unwrap().content else { panic!("shape") };
            sh.clone()
        };
        let sh = shape(&s);
        assert!(sh.live.is_none(), "a compound shape is edited per component");
        assert_eq!(sh.path.subpaths.len(), 2);
        assert_eq!(
            sh.component_live,
            vec![
                Some(photocraft_doc::vector::LiveShape::Rect { rect: [20.0, 20.0, 80.0, 60.0], radii: [10.0; 4] }),
                Some(photocraft_doc::vector::LiveShape::Rect { rect: [170.0, 40.0, 90.0, 70.0], radii: [0.0; 4] }),
            ],
            "both the existing rounded shape and the added shape stay live"
        );
        // The selected component's radii alone are edited; the other component keeps its own.
        s.execute("shape.edit", json!({"layer": id, "component": 1, "radii": [12, 12, 12, 12]})).unwrap();
        let sh = shape(&s);
        assert_eq!(sh.path.subpaths[1].knots.len(), 8, "component 1 rounded");
        assert_eq!(sh.path.subpaths[0].knots.len(), 8, "component 0 unchanged");
        assert_eq!(
            sh.component_live,
            vec![
                Some(photocraft_doc::vector::LiveShape::Rect { rect: [20.0, 20.0, 80.0, 60.0], radii: [10.0; 4] }),
                Some(photocraft_doc::vector::LiveShape::Rect { rect: [170.0, 40.0, 90.0, 70.0], radii: [12.0; 4] }),
            ]
        );
        // Dragging the selected rounded component keeps its live rectangle (and radii).
        let anchors: Vec<[usize; 2]> = (0..8).map(|k| [1, k]).collect();
        s.execute("path.moveAnchors", json!({"name": "layer", "layer": id, "anchors": anchors, "move": [5, -3]})).unwrap();
        assert_eq!(
            shape(&s).component_live[1],
            Some(photocraft_doc::vector::LiveShape::Rect { rect: [175.0, 37.0, 90.0, 70.0], radii: [12.0; 4] })
        );
        // Changing its path operation keeps its live parameters.
        s.execute("path.setOperation", json!({"name": "layer", "layer": id, "subpaths": [1], "op": "subtract"})).unwrap();
        assert_eq!(shape(&s).path.subpaths[1].op, PathOp::Subtract);
        assert!(shape(&s).component_live[1].is_some(), "operation is not geometry");
        // Moving the whole compound layer shifts every component's live parameters.
        s.execute("shape.edit", json!({"layer": id, "move": [10, 20]})).unwrap();
        let sh = shape(&s);
        assert_eq!(
            sh.component_live,
            vec![
                Some(photocraft_doc::vector::LiveShape::Rect { rect: [30.0, 40.0, 80.0, 60.0], radii: [10.0; 4] }),
                Some(photocraft_doc::vector::LiveShape::Rect { rect: [185.0, 57.0, 90.0, 70.0], radii: [12.0; 4] }),
            ]
        );
    }

    fn curve() -> serde_json::Value {
        json!({"subpaths": [{"closed": false, "knots": [
            {"anchor": [10, 80], "in": [10, 80], "out": [10, 20]},
            {"anchor": [60, 50], "in": [40, 20], "out": [80, 80], "smooth": true},
            {"anchor": [110, 80], "in": [110, 20], "out": [110, 80]}
        ]}]})
    }

    fn knots(s: &Session) -> usize {
        work(s).subpaths.iter().map(|sp| sp.knots.len()).sum()
    }

    #[test]
    fn anchors_are_added_and_deleted_in_one_undoable_step_each() {
        let mut s = session();
        s.execute("path.set", json!({"path": curve()})).unwrap();
        let before = work(&s);
        let steps = s.active().unwrap().history.entries().len();
        let r = s.execute("path.addAnchor", json!({"subpath": 0, "knot": 0, "t": 0.5})).unwrap();
        assert_eq!(r["anchor"], json!({"subpath": 0, "knot": 1}));
        assert_eq!((knots(&s), s.active().unwrap().history.entries().len()), (4, steps + 1));
        assert_eq!(s.active().unwrap().history.undo_label(), Some("Add Anchor Point"));
        assert!(work(&s).subpaths[0].knots[1].smooth);
        let added = work(&s);
        assert!(s.undo());
        assert_eq!(work(&s), before, "one undo restores the path exactly");
        assert!(s.redo());
        assert_eq!(work(&s), added);
        let r = s.execute("path.deleteAnchor", json!({"subpath": 0, "knot": 1})).unwrap();
        assert_eq!(r["subpathRemoved"], json!(false));
        assert_eq!(s.active().unwrap().history.undo_label(), Some("Delete Anchor Point"));
        assert_eq!(knots(&s), 3);
        // Deleting the middle anchor of the original curve joins the ends with their own handles.
        s.execute("path.set", json!({"path": curve()})).unwrap();
        s.execute("path.deleteAnchor", json!({"subpath": 0, "knot": 1})).unwrap();
        let k = &work(&s).subpaths[0].knots;
        assert_eq!((k.len(), k[0].out_ctrl, k[1].in_ctrl), (2, before.subpaths[0].knots[0].out_ctrl, before.subpaths[0].knots[2].in_ctrl));
    }

    #[test]
    fn anchor_tools_edit_saved_paths_shapes_and_vector_masks() {
        let mut s = session();
        s.execute("path.set", json!({"name": "Outline", "path": square()})).unwrap();
        let r = s.execute("path.deleteAnchor", json!({"name": "Outline", "subpath": 0, "knot": 0})).unwrap();
        assert_eq!((r["path"]["subpaths"][0]["knots"].as_array().unwrap().len(), r["path"]["subpaths"][0]["closed"].clone()), (3, json!(true)));
        for depth in [8, 16, 32] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 120, "height": 100, "depth": depth})).unwrap();
            let id = s.execute("shape.create", json!({"kind": "rect", "rect": [10, 10, 40, 40], "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
            // Top edge, then pull the new midpoint up: the layer re-renders from the edited path.
            let r = s.execute("path.addAnchor", json!({"name": "layer", "layer": id, "subpath": 0, "knot": 0, "t": 0.5})).unwrap();
            assert_eq!(anchor(&r, 1), [30.0, 10.0]);
            s.execute("path.moveAnchors", json!({"name": "layer", "layer": id, "anchors": [[0, 1]], "move": [0, -8]})).unwrap();
            let st = s.active().unwrap();
            let photocraft_doc::LayerContent::Shape(ShapeLayer { live, cache, .. }) = &st.doc.layer(LayerId(id)).unwrap().content else { panic!("shape") };
            assert!(live.is_none());
            assert_eq!(cache.as_ref().unwrap().content_bounds().y0, 2, "depth {depth}: re-rendered");
            s.execute("path.deleteAnchor", json!({"name": "layer", "layer": id, "subpath": 0, "knot": 1})).unwrap();
            let st = s.active().unwrap();
            let photocraft_doc::LayerContent::Shape(ShapeLayer { cache, path, .. }) = &st.doc.layer(LayerId(id)).unwrap().content else { panic!("shape") };
            assert_eq!((path.subpaths[0].knots.len(), cache.as_ref().unwrap().content_bounds().y0), (4, 10), "depth {depth}");
        }
        let id = s.active().unwrap().active_layer.unwrap().0;
        s.execute("layer.vectorMask.add", json!({"layer": id, "path": square()})).unwrap();
        s.execute("path.addAnchor", json!({"name": "layer", "layer": id, "subpath": 0, "knot": 3, "t": 0.5})).unwrap();
        let vm = s.active().unwrap().doc.layer(LayerId(id)).unwrap().vector_mask.clone().unwrap();
        assert_eq!(vm.path.subpaths[0].knots[4].anchor, photocraft_geom::Point::new(10.0, 35.0), "the closing segment's midpoint");
    }

    #[test]
    fn the_last_anchor_of_a_shape_is_refused() {
        let mut s = session();
        let one = json!({"subpaths": [{"closed": false, "knots": [[10, 10], [50, 10]]}]});
        let id = s.execute("shape.create", json!({"kind": "path", "path": one, "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("path.deleteAnchor", json!({"name": "layer", "layer": id, "subpath": 0, "knot": 0})).unwrap();
        let steps = s.active().unwrap().history.entries().len();
        let e = s.execute("path.deleteAnchor", json!({"name": "layer", "layer": id, "subpath": 0, "knot": 0})).unwrap_err();
        assert!(e.to_string().contains("only anchor"), "{e}");
        assert_eq!(s.active().unwrap().history.entries().len(), steps);
    }

    /// Coverage of `path` at the pixel `(x, y)`.
    fn covered(path: &photocraft_doc::Path, x: i32, y: i32) -> f32 {
        photocraft_vector::fill_rasterizer(path, photocraft_vector::DEFAULT_TOLERANCE).render(photocraft_geom::Rect::from_xywh(x, y, 1, 1))[0]
    }

    /// A 10..60 square with a front 25..45 square cut out of it (Subtract Front Shape), then
    /// Merge Shape Components: plain combined outlines covering the same area, in one step.
    #[test]
    fn merge_shape_components_bakes_a_paths_operations() {
        let mut s = session();
        s.execute("path.set", json!({"path": square()})).unwrap();
        let hole = json!({"subpaths": [{"closed": true, "knots": [[25, 25], [45, 25], [45, 45], [25, 45]]}]});
        s.execute("path.set", json!({"path": hole, "op": "subtract"})).unwrap();
        let before = work(&s);
        let r = s.execute("path.mergeShapeComponents", json!({})).unwrap();
        assert_eq!(r["name"], json!("work"));
        assert_eq!(s.active().unwrap().history.undo_label(), Some("Merge Shape Components"));
        let merged = work(&s);
        assert_eq!(merged.subpaths.len(), 2, "the outline and its hole");
        for (x, y) in [(15, 15), (35, 35), (55, 50), (5, 5)] {
            assert!((covered(&merged, x, y) - covered(&before, x, y)).abs() < 0.01, "({x}, {y})");
        }
        assert_eq!((covered(&merged, 35, 35), covered(&merged, 15, 15)), (0.0, 1.0), "the hole stays a hole");
        assert!(s.undo());
        assert_eq!(work(&s), before);
        // A saved path and a vector mask merge the same way; an inverted mask stays inverted.
        s.execute("path.set", json!({"name": "Mug", "path": square()})).unwrap();
        s.execute("path.mergeShapeComponents", json!({"name": "Mug"})).unwrap();
        let id = s.active().unwrap().active_layer.unwrap().0;
        s.execute("layer.vectorMask.add", json!({"layer": id, "path": square()})).unwrap();
        s.execute("layer.vectorMask.edit", json!({"layer": id, "path": {"subpaths": square()["subpaths"], "inverted": true}})).unwrap();
        s.execute("path.mergeShapeComponents", json!({"name": "layer", "layer": id})).unwrap();
        let vm = s.active().unwrap().doc.layer(LayerId(id)).unwrap().vector_mask.clone().unwrap();
        assert!(vm.path.inverted && !vm.path.subpaths.is_empty());
    }

    #[test]
    fn merge_shape_components_on_a_shape_layer_rerenders_it() {
        let mut s = session();
        let id = s.execute("shape.create", json!({"kind": "rect", "rect": [10, 10, 50, 50], "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("shape.create", json!({"kind": "rect", "rect": [25, 25, 20, 20], "addTo": id, "op": "subtract"})).unwrap();
        s.execute("path.mergeShapeComponents", json!({"name": "layer", "layer": id})).unwrap();
        let st = s.active().unwrap();
        let photocraft_doc::LayerContent::Shape(ShapeLayer { path, cache, .. }) = &st.doc.layer(LayerId(id)).unwrap().content else { panic!("shape") };
        assert_eq!(covered(path, 35, 35), 0.0);
        assert!(cache.is_some());
    }

    /// Mask components that cancel out (a square minus itself) cover nothing. Merged, the mask
    /// must still hide (or, inverted, reveal) what it did, not turn into an empty revealing mask.
    #[test]
    fn merging_a_vector_mask_to_nothing_keeps_what_it_shows() {
        for inverted in [false, true] {
            let mut s = session();
            let id = s.active().unwrap().active_layer.unwrap().0;
            let mut cancelled = square();
            cancelled["subpaths"].as_array_mut().unwrap().push(json!({"closed": true, "op": "subtract", "knots": [[10, 10], [60, 10], [60, 60], [10, 60]]}));
            cancelled["inverted"] = json!(inverted);
            s.execute("layer.vectorMask.add", json!({"layer": id, "path": cancelled})).unwrap();
            let mask = |s: &Session| s.active().unwrap().doc.layer(LayerId(id)).unwrap().vector_mask.clone().unwrap();
            let shown = |s: &Session| photocraft_vector::vector_mask_values(&mask(s), photocraft_geom::Rect::from_xywh(0, 0, 120, 100));
            let before = shown(&s);
            assert!(before.iter().all(|v| *v == if inverted { 1.0 } else { 0.0 }), "inverted {inverted}");
            s.execute("path.mergeShapeComponents", json!({"name": "layer", "layer": id})).unwrap();
            assert!(mask(&s).path.is_empty());
            assert_eq!(shown(&s), before, "inverted {inverted}");
        }
    }

    /// A hole cut with Combine by mistake becomes a hole: the component takes Subtract Front Shape,
    /// in one step, on the Work Path, a shape layer (re-rendered) and a vector mask alike.
    #[test]
    fn set_operation_changes_existing_components() {
        let mut s = session();
        let hole = json!({"subpaths": [{"closed": true, "knots": [[25, 25], [45, 25], [45, 45], [25, 45]]}]});
        s.execute("path.set", json!({"path": square()})).unwrap();
        s.execute("path.set", json!({"path": hole, "op": "combine"})).unwrap();
        assert_eq!(covered(&work(&s), 35, 35), 1.0);
        s.execute("path.setOperation", json!({"subpaths": [1], "op": "subtract"})).unwrap();
        assert_eq!(s.active().unwrap().history.undo_label(), Some("Path Operation"));
        assert_eq!(covered(&work(&s), 35, 35), 0.0);
        assert_eq!(work(&s).subpaths[1].op, PathOp::Subtract);
        assert!(s.undo());
        assert_eq!(work(&s).subpaths[1].op, PathOp::Combine);

        let id = s.execute("shape.create", json!({"kind": "rect", "rect": [10, 10, 50, 50], "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
        s.execute("shape.create", json!({"kind": "rect", "rect": [25, 25, 20, 20], "addTo": id, "op": "combine"})).unwrap();
        s.execute("path.setOperation", json!({"name": "layer", "layer": id, "subpaths": [1], "op": "subtract"})).unwrap();
        let st = s.active().unwrap();
        let photocraft_doc::LayerContent::Shape(ShapeLayer { path, cache, .. }) = &st.doc.layer(LayerId(id)).unwrap().content else { panic!("shape") };
        assert_eq!(covered(path, 35, 35), 0.0);
        assert!(cache.is_some());
    }

    /// A component's operation is its first subpath's: naming a joined subpath changes the head,
    /// and the joined subpaths stay joined.
    #[test]
    fn set_operation_on_a_joined_subpath_changes_its_component() {
        let mut s = session();
        let mut p = square();
        let subs = p["subpaths"].as_array_mut().unwrap();
        subs.push(json!({"closed": true, "op": "combine", "knots": [[70, 10], [110, 10], [110, 50], [70, 50]]}));
        subs.push(json!({"closed": true, "op": "join", "knots": [[80, 20], [80, 40], [100, 40], [100, 20]]}));
        s.execute("path.set", json!({"path": p})).unwrap();
        s.execute("path.setOperation", json!({"subpaths": [2], "op": "exclude"})).unwrap();
        let ops: Vec<_> = work(&s).subpaths.iter().map(|sp| sp.op).collect();
        assert_eq!(ops, [PathOp::Combine, PathOp::Exclude, PathOp::Join]);
    }

    /// The first component always draws as Combine: naming it with others changes only the
    /// others, and naming only it is refused without a History step (feedback on #7648).
    #[test]
    fn set_operation_leaves_the_first_component_combining() {
        let mut s = session();
        let hole = json!({"subpaths": [{"closed": true, "knots": [[25, 25], [45, 25], [45, 45], [25, 45]]}]});
        s.execute("path.set", json!({"path": square()})).unwrap();
        s.execute("path.set", json!({"path": hole, "op": "combine"})).unwrap();
        let steps = s.active().unwrap().history.entries().len();
        let e = s.execute("path.setOperation", json!({"subpaths": [0], "op": "subtract"})).unwrap_err().to_string();
        assert!(e.contains("first component"), "{e}");
        assert_eq!(s.active().unwrap().history.entries().len(), steps);
        s.execute("path.setOperation", json!({"subpaths": [0, 1], "op": "subtract"})).unwrap();
        let ops: Vec<_> = work(&s).subpaths.iter().map(|sp| sp.op).collect();
        assert_eq!(ops, [PathOp::Combine, PathOp::Subtract]);
        assert_eq!((covered(&work(&s), 35, 35), covered(&work(&s), 15, 15)), (0.0, 1.0));
    }

    #[test]
    fn bad_set_operation_params_change_nothing() {
        let mut s = session();
        s.execute("path.set", json!({"path": square()})).unwrap();
        let steps = s.active().unwrap().history.entries().len();
        for (p, msg) in [
            (json!({"subpaths": [0]}), "`op`"),
            (json!({"subpaths": [0], "op": "join"}), "`op`"),
            (json!({"subpaths": [0], "op": 3}), "`op`"),
            (json!({"op": "subtract"}), "`subpaths`"),
            (json!({"subpaths": [], "op": "subtract"}), "`subpaths`"),
            (json!({"subpaths": [-1], "op": "subtract"}), "index"),
            (json!({"subpaths": [7], "op": "subtract"}), "no subpath 7"),
            (json!({"subpaths": [0], "op": "subtract", "name": "Nope"}), ""),
            (json!({"subpaths": [0], "op": "subtract", "name": "layer", "layer": "x"}), "`layer`"),
        ] {
            let e = s.execute("path.setOperation", p.clone()).unwrap_err().to_string();
            assert!(e.contains(msg), "{p}: {e}");
        }
        assert_eq!(s.active().unwrap().history.entries().len(), steps);
        assert_eq!(work(&s).subpaths[0].op, PathOp::Combine);
    }

    /// Rejected merges name the problem and leave every path as it was, including the one a
    /// malformed target would otherwise have fallen back to (the Work Path, the active layer).
    #[test]
    fn bad_merge_params_change_nothing() {
        let mut s = session();
        s.execute("path.set", json!({"path": square()})).unwrap();
        let hole = json!({"subpaths": [{"closed": true, "knots": [[25, 25], [45, 25], [45, 45], [25, 45]]}]});
        s.execute("path.set", json!({"path": hole, "op": "subtract"})).unwrap();
        let id = s.active().unwrap().active_layer.unwrap().0;
        s.execute("layer.vectorMask.add", json!({"layer": id, "path": square()})).unwrap();
        let state = |s: &Session| {
            let d = s.active().unwrap();
            (d.doc.work_path.clone(), d.doc.paths.clone(), d.doc.layer(LayerId(id)).unwrap().vector_mask.clone(), d.history.entries().len())
        };
        let before = state(&s);
        for (p, msg) in [
            (json!({"tolerance": "fine"}), "tolerance"),
            (json!({"name": 5}), "`name`"),
            (json!({"name": "nope"}), "no path named"),
            (json!({"name": "layer", "layer": "x"}), "`layer`"),
            (json!({"name": "layer", "layer": 999}), "999"),
        ] {
            let e = s.execute("path.mergeShapeComponents", p.clone()).unwrap_err().to_string();
            assert!(e.contains(msg), "{p}: {e}");
            assert!(state(&s) == before, "{p}: nothing changed");
        }
    }

    /// Tracing an open subpath's fill would close it, or drop a straight one or a lone
    /// anchor (a dot under a round or square cap) entirely: the merge
    /// is refused and the path, its stroked layer and the history stay as they were.
    #[test]
    fn merge_refuses_open_subpaths() {
        for open in [json!({"closed": false, "knots": [[10, 10], [60, 60]]}), json!({"closed": false, "knots": [[70, 70]]})] {
            let mut s = session();
            let mut mixed = square();
            mixed["subpaths"].as_array_mut().unwrap().push(open);
            s.execute("path.set", json!({"path": mixed})).unwrap();
            let id = s.execute("shape.create", json!({"kind": "rect", "rect": [10, 10, 50, 50]})).unwrap()["layer"].as_u64().unwrap();
            s.execute("shape.edit", json!({"layer": id, "path": mixed})).unwrap();
            let state = |s: &Session| {
                let d = s.active().unwrap();
                let photocraft_doc::LayerContent::Shape(sh) = &d.doc.layer(LayerId(id)).unwrap().content else { panic!("shape") };
                (d.doc.work_path.clone(), sh.path.clone(), d.history.entries().len())
            };
            let before = state(&s);
            for (cmd, p) in [
                ("path.mergeShapeComponents", json!({})),
                ("path.mergeShapeComponents", json!({"name": "layer", "layer": id})),
                ("layer.combineShapes.mergeShapeComponents", json!({"layer": id})),
            ] {
                let e = s.execute(cmd, p.clone()).unwrap_err().to_string();
                assert!(e.contains("open subpaths"), "{cmd} {p}: {e}");
                assert!(state(&s) == before, "{cmd} {p}: nothing changed");
            }
        }
    }

    #[test]
    fn bad_params_fail_without_an_edit() {
        let mut s = session();
        assert!(s.execute("path.moveAnchors", json!({"anchors": [[0, 0]], "move": [1, 1]})).is_err(), "no work path");
        s.execute("path.set", json!({"path": square()})).unwrap();
        let steps = s.active().unwrap().history.entries().len();
        for (id, p) in [
            ("path.moveAnchors", json!({"anchors": [[0, 9]], "move": [1, 1]})),
            ("path.moveAnchors", json!({"anchors": [], "move": [1, 1]})),
            ("path.moveAnchors", json!({"anchors": [[0]], "move": [1, 1]})),
            ("path.moveAnchors", json!({"anchors": [[0, 0]], "move": [1e300, 1]})),
            ("path.moveAnchors", json!({"anchors": [[0, 0]]})),
            ("path.moveHandle", json!({"subpath": 0, "knot": 0, "handle": "up", "to": [1, 1]})),
            ("path.moveHandle", json!({"subpath": 0, "knot": 0, "handle": "in"})),
            ("path.moveHandle", json!({"subpath": -1, "knot": 0, "handle": "in", "to": [1, 1]})),
            ("path.bendSegment", json!({"subpath": 0, "knot": 0, "t": 2, "move": [1, 1]})),
            ("path.bendSegment", json!({"subpath": 5, "knot": 0, "move": [1, 1]})),
            ("path.convertPoint", json!({"subpath": 0, "knot": 4})),
            ("path.convertPoint", json!({"subpath": 0, "knot": 0, "out": "x"})),
            ("path.convertPoint", json!({"name": "nope", "subpath": 0, "knot": 0})),
            ("path.convertPoint", json!({"name": "layer", "subpath": 0, "knot": 0})),
            ("path.addAnchor", json!({"subpath": 0, "knot": 0, "t": 0})),
            ("path.addAnchor", json!({"subpath": 0, "knot": 0, "t": 1})),
            ("path.addAnchor", json!({"subpath": 0, "knot": 0, "t": -0.5})),
            ("path.addAnchor", json!({"subpath": 0, "knot": 0, "t": "half"})),
            ("path.addAnchor", json!({"subpath": 0, "knot": 4})),
            ("path.addAnchor", json!({"subpath": 1, "knot": 0})),
            ("path.addAnchor", json!({"knot": 0})),
            ("path.addAnchor", json!({"name": "nope", "subpath": 0, "knot": 0})),
            ("path.deleteAnchor", json!({"subpath": 0, "knot": 4})),
            ("path.deleteAnchor", json!({"subpath": 0, "knot": -1})),
            ("path.deleteAnchor", json!({"subpath": 0})),
            ("path.deleteAnchor", json!({"name": "layer", "subpath": 0, "knot": 0})),
        ] {
            assert!(s.execute(id, p.clone()).is_err(), "{id} {p}");
        }
        assert_eq!(s.active().unwrap().history.entries().len(), steps);
    }
}
