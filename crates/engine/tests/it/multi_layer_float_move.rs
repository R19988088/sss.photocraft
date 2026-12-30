//! 多选图层 + 选区：`select.float` / `select.drop` 把所有选中像素层选区内的像素作为一套浮动片
//! 一起移动（一步历史），选中的形状等非像素层整体随同平移；Ctrl/⌘ 路径由 UI 测试覆盖。

use photocraft_doc::LayerId;
use photocraft_engine::{Session, float_cmds};
use photocraft_geom::Rect;
use serde_json::{Value, json};

fn id_of(r: Value) -> LayerId {
    LayerId(r["layer"].as_u64().unwrap())
}

fn bounds(s: &Session, id: LayerId) -> Option<Rect> {
    s.active()?.doc.layer(id)?.surface().map(|s| s.content_bounds())
}

fn alpha(s: &Session, id: LayerId, x: i32, y: i32) -> f32 {
    s.active().unwrap().doc.layer(id).unwrap().surface().unwrap().rgba(x, y)[3]
}

/// Two pixel layers: red (10..20)², blue (30..40)²; both selected; selection (5..45)².
fn two_layers() -> (Session, LayerId, LayerId) {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 64, "height": 64, "background": "transparent"})).unwrap();
    let a = s.active().unwrap().active_layer.unwrap();
    s.execute("select.rect", json!({"x": 10, "y": 10, "width": 10, "height": 10})).unwrap();
    s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
    let b = id_of(s.execute("layer.new.layer", json!({})).unwrap());
    s.execute("select.rect", json!({"x": 30, "y": 30, "width": 10, "height": 10})).unwrap();
    s.execute("edit.fill", json!({"color": "#0000ff"})).unwrap();
    s.execute("select.deselect", json!({})).unwrap();
    s.execute("layer.select", json!({"layer": a.0})).unwrap();
    s.execute("layer.select", json!({"layer": b.0, "mode": "add"})).unwrap();
    s.execute("select.rect", json!({"x": 5, "y": 5, "width": 40, "height": 40})).unwrap();
    (s, a, b)
}

#[test]
fn floating_several_layers_moves_only_the_selected_pixels_of_each_in_one_step() {
    let (mut s, a, b) = two_layers();
    let steps = s.active().unwrap().history.past_len();
    let out = s.execute("select.float", json!({"dx": 10, "dy": 5})).unwrap();
    assert_eq!(out["layers"], json!([a.0, b.0]));
    let st = s.active().unwrap();
    let f = float_cmds::floating(st).expect("floating the selected pixels of both layers");
    assert_eq!(f.layers, vec![a, b]);
    assert_eq!(f.parts.len(), 2);
    let outline = f.outline().unwrap();
    // The union of the two pieces' outlines: red (10..20)² and blue (30..40)².
    assert_eq!(outline.content_bounds(), Rect::new(10, 10, 40, 40));
    assert_eq!((alpha(&s, a, 15, 15), alpha(&s, b, 35, 35)), (1.0, 1.0), "unchanged while floating");
    let shown = float_cmds::displayed(st, (0, 0)).unwrap();
    assert_eq!(shown.layer(a).unwrap().surface().unwrap().rgba(25, 20)[3], 1.0, "red moved into the preview");
    assert_eq!(shown.layer(b).unwrap().surface().unwrap().rgba(45, 40)[3], 1.0, "blue moved into the preview");
    assert_eq!(st.history.past_len(), steps, "floating is not a history step");

    s.execute("select.drop", json!({})).unwrap();
    let st = s.active().unwrap();
    assert!(float_cmds::floating(st).is_none());
    assert_eq!(bounds(&s, a), Some(Rect::new(20, 15, 30, 25)));
    assert_eq!(bounds(&s, b), Some(Rect::new(40, 35, 50, 45)));
    assert_eq!(alpha(&s, a, 15, 15), 0.0, "the red hole");
    assert_eq!(alpha(&s, b, 35, 35), 0.0, "the blue hole");
    assert_eq!(st.doc.selection.as_ref().map(|x| x.content_bounds()), Some(Rect::new(20, 15, 50, 45)), "the dropped selection is the union outline moved");
    assert_eq!((st.history.past_len(), st.history.undo_label()), (steps + 1, Some("Move")), "one Move step");
    s.undo();
    let st = s.active().unwrap();
    assert_eq!(bounds(&s, a), Some(Rect::new(10, 10, 20, 20)));
    assert_eq!(bounds(&s, b), Some(Rect::new(30, 30, 40, 40)));
    assert_eq!(st.doc.selection.as_ref().map(|x| x.content_bounds()), Some(Rect::new(5, 5, 45, 45)), "Undo restores the selection too");
}

#[test]
fn copying_several_layers_leaves_every_original_and_one_undo_step() {
    let (mut s, a, b) = two_layers();
    let steps = s.active().unwrap().history.past_len();
    s.execute("select.float", json!({"dx": 10, "dy": 5, "copy": true})).unwrap();
    s.execute("select.drop", json!({})).unwrap();
    let st = s.active().unwrap();
    assert_eq!(st.doc.layers.len(), 2, "no layer was added");
    assert_eq!(bounds(&s, a), Some(Rect::new(10, 10, 30, 25)), "red original + copy");
    assert_eq!(bounds(&s, b), Some(Rect::new(30, 30, 50,45)), "blue original + copy");
    assert_eq!(alpha(&s, a, 15, 15), 1.0);
    assert_eq!(alpha(&s, b, 35, 35), 1.0);
    assert_eq!((st.history.past_len(), st.history.undo_label()), (steps + 1, Some("Move")));
    s.undo();
    assert_eq!(bounds(&s, a), Some(Rect::new(10, 10, 20, 20)));
    assert_eq!(bounds(&s, b), Some(Rect::new(30, 30, 40, 40)));
}

/// 多选像素层 + 形状层 + 选区：像素层只移动选区内的像素，形状层整体随同平移。
#[test]
fn floating_a_pixel_layer_with_a_selected_shape_layer_moves_the_shape_whole() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 120, "height": 120, "background": "transparent"})).unwrap();
    let raster = s.active().unwrap().active_layer.unwrap();
    s.execute("select.rect", json!({"x": 10, "y": 10, "width": 10, "height": 10})).unwrap();
    s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
    s.execute("select.deselect", json!({})).unwrap();
    s.execute("shape.create", json!({"kind": "rect", "rect": [80, 80, 20, 20], "fill": "#0000ff"})).unwrap();
    let shape = s.active().unwrap().active_layer.unwrap();
    assert_eq!(bounds(&s, shape), Some(Rect::new(80, 80, 100, 100)));
    s.execute("layer.select", json!({"layer": raster.0})).unwrap();
    s.execute("layer.select", json!({"layer": shape.0, "mode": "add"})).unwrap();
    s.execute("select.rect", json!({"x": 5, "y": 5, "width": 30, "height": 30})).unwrap();
    let out = s.execute("select.float", json!({"dx": 10, "dy": 5})).unwrap();
    assert_eq!(out["layers"], json!([raster.0]));
    let st = s.active().unwrap();
    let f = float_cmds::floating(st).unwrap();
    assert_eq!(f.layers, vec![raster]);
    assert_eq!(f.whole, vec![shape]);
    s.execute("select.drop", json!({})).unwrap();
    assert_eq!(bounds(&s, raster), Some(Rect::new(20, 15, 30, 25)), "only the selected red pixels moved");
    assert_eq!(bounds(&s, shape), Some(Rect::new(90, 85, 110, 105)), "the shape layer moved whole");
    assert_eq!(s.active().unwrap().history.undo_label(), Some("Move"), "one step for all layers");
    s.undo();
    assert_eq!(bounds(&s, raster), Some(Rect::new(10, 10, 20, 20)));
    assert_eq!(bounds(&s, shape), Some(Rect::new(80, 80, 100, 100)));
}