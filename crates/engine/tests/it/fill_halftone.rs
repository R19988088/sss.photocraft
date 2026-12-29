//! 网点 fills (Paint Bucket, Enclose & Fill, Lasso Fill): the fill reads only the chosen brush's
//! halftone parameters, prints the full screen (Strength ignored) and uses Opacity as tone.

use photocraft_algo::lasso_fill::LassoFillMode;
use photocraft_engine::Session;
use photocraft_engine::cmd::paint_cmds::paint_lasso_fill_cached;
use serde_json::{Value, json};

fn px(s: &Session, x: i32, y: i32) -> [f32; 4] {
    let st = s.active().unwrap();
    st.active_layer.and_then(|id| st.doc.layer(id)).unwrap().surface().unwrap().rgba(x, y)
}

/// A halftone screen JSON value with the given Strength (which fills ignore).
fn halftone_screen(strength: f32) -> Value {
    json!({"enabled": true, "shape": "round", "size": 8.0, "angle": 0.0, "density": 50.0, "strength": strength})
}

fn alpha_stats(s: &Session, x0: i32, y0: i32, x1: i32, y1: i32) -> (f32, f32, f32) {
    let (mut sum, mut lo, mut hi, mut n) = (0.0_f32, 1.0_f32, 0.0_f32, 0_u32);
    for y in y0..y1 {
        for x in x0..x1 {
            let a = px(s, x, y)[3];
            sum += a;
            lo = lo.min(a);
            hi = hi.max(a);
            n += 1;
        }
    }
    (sum / n as f32, lo, hi)
}

/// 网点 Paint Bucket: the fill reads only the halftone screen; Opacity is its tone (dot size)
/// and Strength is ignored (the full screen prints, even when the brush's Strength is 25%).
#[test]
fn bucket_halftone_fill_prints_dots_without_the_brush_strength() {
    let fill = |opacity: f32, halftone: Option<Value>| {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 96, "height": 96, "background": "transparent"})).unwrap();
        let mut p = json!({"x": 48, "y": 48, "color": "#ff0000", "opacity": opacity, "antiAlias": false, "tolerance": 0});
        if let Some(h) = halftone {
            p["halftone"] = h;
        }
        s.execute("paint.bucket", p).unwrap();
        s
    };
    let s = fill(50.0, Some(halftone_screen(25.0)));
    let (mean, lo, hi) = alpha_stats(&s, 8, 8, 88, 88);
    assert!((mean - 0.5).abs() < 0.06, "50% opacity prints half-coverage dots, got mean {mean} ({lo}..{hi})");
    assert!(lo < 0.05 && hi > 0.9, "must be dots, not a flat wash (Lo {lo}, Hi {hi}); Strength 25% must not blend the fill");
    let solid_dot =
        (8..88).flat_map(|y| (8..88).map(move |x| (x, y))).map(|(x, y)| px(&s, x, y)).find(|p| p[3] > 0.9).expect("50% dots leave solid ink pixels");
    assert!(solid_dot[0] > 0.9 && solid_dot[1] < 0.05 && solid_dot[2] < 0.05, "dots carry the fill colour: {solid_dot:?}");
    let (mean, lo, _) = alpha_stats(&fill(20.0, Some(halftone_screen(100.0))), 8, 8, 88, 88);
    assert!((mean - 0.2).abs() < 0.05 && lo < 0.05, "20% opacity prints smaller dots, mean {mean} lo {lo}");
    let solid = fill(100.0, Some(halftone_screen(100.0)));
    let (_, lo, _) = alpha_stats(&solid, 8, 8, 88, 88);
    assert!(lo > 0.99, "100% opacity prints solid ink like a halftone brush, min {lo}");
    let off = fill(50.0, Some(json!({"enabled": false, "size": 8.0})));
    let (mean, lo, hi) = alpha_stats(&off, 8, 8, 88, 88);
    assert!((mean - 0.5).abs() < 0.01 && (hi - lo).abs() < 0.01, "a disabled screen keeps the solid fill: {mean} {lo}..{hi}");
    let mut bad = Session::new();
    bad.execute("file.new", json!({"width": 16, "height": 16, "background": "transparent"})).unwrap();
    let err = bad.execute("paint.bucket", json!({"x": 4, "y": 4, "color": "#ff0000", "halftone": "bad"})).unwrap_err();
    assert!(matches!(err, photocraft_engine::EngineError::BadParams { .. }), "a malformed halftone is refused: {err:?}");
    assert_eq!(px(&bad, 4, 4)[3], 0.0, "and paints nothing");
}

/// 网点 Lasso Fill (both the fresh and the UI's cached-coverage path).
#[test]
fn lasso_fill_halftone_prints_dots_from_the_screen_only() {
    let points = json!([[8, 8], [88, 8], [88, 88], [8, 88], [8, 8]]);
    for cached in [false, true] {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 96, "height": 96, "background": "transparent"})).unwrap();
        let p = json!({"points": points, "color": "#ff0000", "opacity": 50, "halftone": halftone_screen(10.0)});
        if cached {
            let pts: Vec<(f32, f32)> = vec![(8.0, 8.0), (88.0, 8.0), (88.0, 88.0), (8.0, 88.0), (8.0, 8.0)];
            let clip = s.active().unwrap().doc.bounds();
            let cov = photocraft_algo::lasso_fill::coverage(&pts, clip, LassoFillMode::Interlace).unwrap();
            paint_lasso_fill_cached(&mut s, &p, &cov).unwrap();
        } else {
            s.execute("paint.lassoFill", p).unwrap();
        }
        let (mean, lo, hi) = alpha_stats(&s, 16, 16, 80, 80);
        assert!((mean - 0.5).abs() < 0.06, "cached {cached}: half-opacity dots, mean {mean} ({lo}..{hi})");
        assert!(lo < 0.05 && hi > 0.9, "cached {cached}: dots, Strength ignored; lo {lo} hi {hi}");
        assert_eq!(px(&s, 2, 2)[3], 0.0, "cached {cached}: outside stays empty");
    }
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 96, "height": 96, "background": "transparent"})).unwrap();
    s.execute("paint.lassoFill", json!({"points": points, "color": "#ff0000", "opacity": 100, "halftone": halftone_screen(100.0)})).unwrap();
    let (_, lo, _) = alpha_stats(&s, 28, 28, 68, 68);
    assert!(lo > 0.99, "full opacity prints solid ink, min {lo}");
}

/// 网点 Enclose & Fill: the enclosed area prints the chosen screen with Opacity as tone.
#[test]
fn enclose_fill_halftone_prints_dots_from_the_screen_only() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 100, "height": 100, "background": "white"})).unwrap();
    s.execute("paint.stroke", json!({"points": [[31, 31], [69, 31], [69, 69], [31, 69], [31, 31]], "size": 2, "hardness": 1.0, "color": "#000000"})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    let p = json!({"points": [[10, 10], [90, 10], [90, 90], [10, 90]], "color": "#ff0000", "closeGap": 0, "areaScale": 0, "antiAlias": false, "sampleAllLayers": true, "opacity": 50, "halftone": halftone_screen(20.0)});
    assert_eq!(s.execute("paint.encloseFill", p).unwrap()["filled"], true);
    let (mean, lo, hi) = alpha_stats(&s, 40, 40, 60, 60);
    assert!((mean - 0.5).abs() < 0.06, "half-opacity dots in the enclosed area, mean {mean} ({lo}..{hi})");
    assert!(lo < 0.05 && hi > 0.9, "must be dots with Strength ignored, lo {lo} hi {hi}");
}
