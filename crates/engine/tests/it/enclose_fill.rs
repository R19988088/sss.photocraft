//! Enclose & Fill (包围填充): a lasso outlines the region; the line art inside the outline bounds
//! the fill (with gap closing), and the usual options (opacity, clip, unfilled only, erase) apply.

use photocraft_engine::Session;
use serde_json::{Value, json};

fn px(s: &Session, x: i32, y: i32) -> [f32; 4] {
    let st = s.active().unwrap();
    st.active_layer.and_then(|id| st.doc.layer(id)).unwrap().surface().unwrap().rgba(x, y)
}

/// White Background with a black square frame (30..70), plus an empty pixel layer above it.
fn framed() -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 100, "height": 100, "background": "white"})).unwrap();
    s.execute(
        "paint.stroke",
        json!({"points": [[31, 31], [69, 31], [69, 69], [31, 69], [31, 31]], "size": 2, "hardness": 1.0, "color": "#000000"}),
    )
    .unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    s
}

fn outline() -> Value {
    json!([[10, 10], [90, 10], [90, 90], [10, 90]])
}

fn fill(extra: Value) -> Value {
    let mut p = json!({"points": outline(), "color": "#ff0000", "closeGap": 0, "areaScale": 0, "antiAlias": false, "sampleAllLayers": true});
    p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    p
}

#[test]
fn fills_inside_line_art_and_respects_options() {
    let mut s = framed();
    // Without Sample All Layers the empty active layer has no line art to enclose: nothing fills.
    assert_eq!(s.execute("paint.encloseFill", fill(json!({"sampleAllLayers": false}))).unwrap()["filled"], true);
    assert_eq!(px(&s, 50, 50)[3], 0.0, "no barrier on the active layer alone");
    // With Sample All Layers the frame on the layer below bounds the fill.
    assert_eq!(s.execute("paint.encloseFill", fill(json!({}))).unwrap()["filled"], true);
    let p = px(&s, 50, 50);
    assert!(p[0] > 0.99 && p[1] < 0.01 && p[3] > 0.99, "inside the frame is red: {p:?}");
    assert_eq!(px(&s, 10, 10)[3], 0.0, "outside the frame stays empty");
    assert_eq!(px(&s, 15, 15)[3], 0.0, "inside the polygon but outside the frame stays empty");
    assert!(s.undo());
    assert_eq!(px(&s, 50, 50)[3], 0.0, "undo removes the fill in one step");
    // Opacity multiplies the coverage.
    s.execute("paint.encloseFill", fill(json!({"opacity": 50}))).unwrap();
    assert!((px(&s, 50, 50)[3] - 0.5).abs() < 0.02, "half opacity: {:?}", px(&s, 50, 50));
    assert!(s.undo());
    // Selection clips the fill.
    s.execute("select.rect", json!({"x": 40, "y": 40, "width": 20, "height": 20})).unwrap();
    s.execute("paint.encloseFill", fill(json!({"color": "#0000ff"}))).unwrap();
    assert!(px(&s, 50, 50)[2] > 0.99 && px(&s, 50, 50)[3] > 0.99, "inside the selection is filled");
    assert_eq!(px(&s, 36, 36)[3], 0.0, "outside the selection is clipped: {:?}", px(&s, 36, 36));
    s.execute("select.deselect", json!({})).unwrap();
    // Unfilled only skips pixels the active layer already has paint on.
    s.execute("paint.encloseFill", fill(json!({"color": "#00ff00", "unfilledOnly": true}))).unwrap();
    let p = px(&s, 50, 50);
    assert!(p[2] > 0.9 && p[1] < 0.1, "already painted stays blue: {p:?}");
    let p = px(&s, 36, 36);
    assert!(p[1] > 0.99 && p[3] > 0.99, "the unfilled part gets the new colour: {p:?}");
    // Erase clears the enclosed area that is not already line art / paint.
    s.execute("paint.encloseFill", fill(json!({"erase": true}))).unwrap();
    assert_eq!(px(&s, 36, 36)[3], 0.0, "erased");
}

#[test]
fn closes_a_gap_in_the_outline() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 100, "height": 100, "background": "white"})).unwrap();
    // A frame with a 12-px opening on the right side.
    s.execute(
        "paint.stroke",
        json!({"points": [[30, 30], [70, 30], [70, 44]], "size": 2, "hardness": 1.0, "color": "#000000"}),
    )
    .unwrap();
    s.execute("paint.stroke", json!({"points": [[70, 56], [70, 70], [30, 70], [30, 30]], "size": 2, "hardness": 1.0, "color": "#000000"})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    let pts = json!([[10, 10], [90, 10], [90, 90], [10, 90]]);
    s.execute("paint.encloseFill", json!({"points": pts, "color": "#ff0000", "closeGap": 0, "areaScale": 0, "antiAlias": false, "sampleAllLayers": true})).unwrap();
    assert_eq!(px(&s, 50, 50)[3], 0.0, "the opening lets the fill escape");
    s.execute("paint.encloseFill", json!({"points": pts, "color": "#ff0000", "closeGap": 20, "areaScale": 0, "antiAlias": false, "sampleAllLayers": true})).unwrap();
    assert!(px(&s, 50, 50)[0] > 0.99 && px(&s, 50, 50)[3] > 0.99, "closing the gap contains the fill: {:?}", px(&s, 50, 50));
}