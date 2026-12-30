//! A stroke with a pattern sampled off the canvas paints the patch's graphic: the stamp takes the
//! mark's silhouette and the mark's colours — never the brush's colour, never black, and never the
//! page the sample was taken on. Run with `PHOTOCRAFT_PROCRAFT_BRUSH=1` for the ProCraft brush.

use photocraft_engine::Session;
use photocraft_paint::brush::ColorPattern;
use serde_json::json;

fn session_with_patch() -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width":120,"height":80,"depth":8,"mode":"rgb","background":"white"})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    // A diamond mark on a see-through layer: the stamp's shape and its colour both come from it.
    let mut pixels = Vec::new();
    for y in 0..12i32 {
        for x in 0..12i32 {
            let d = (x - 6).abs() + (y - 6).abs();
            pixels.push(if d <= 3 { [0.8, 0.2, 0.15, 1.0] } else { [0.0, 0.0, 0.0, 0.0] });
        }
    }
    s.tools.brush.pattern_enabled = true;
    s.tools.brush.sampled_pattern = Some(ColorPattern { width: 12, height: 12, pixels: pixels.into() });
    s.tools.brush.color = [0.0, 0.0, 0.0, 1.0];
    s.tools.brush.size = 24.0;
    s
}

#[test]
fn a_sampled_mark_stamps_the_patch_graphic() {
    let mut s = session_with_patch();
    s.execute("paint.stroke", json!({"points":[[20,40],[100,40]],"size":24,"hardness":100})).unwrap();
    let st = s.active().unwrap();
    let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
    let (mut painted, mut black, mut mark) = (0, 0, 0);
    for y in 26..54 {
        for x in 16..104 {
            let p = surf.rgba(x, y);
            if p[3] < 0.1 {
                continue;
            }
            painted += 1;
            if p[0] < 0.2 && p[1] < 0.2 && p[2] < 0.2 {
                black += 1;
            } else if p[0] > 0.5 && p[2] < 0.4 {
                mark += 1;
            }
        }
    }
    assert!(painted > 0, "the stroke painted nothing");
    assert_eq!(black, 0, "the stroke painted black: {black} pixels");
    assert!(mark > 0, "the mark's own colour is not what the stroke paints");
    // The diamond fills about half of its square, so the stamp is the mark and not the page.
    assert!(painted < 76 * 28, "the stamp took the whole sample square, not the mark's shape: {painted} pixels");
}

/// 图案 armed before any pattern is sampled still paints: with no patch the stroke outputs the
/// solid foreground colour, so the mode can be chosen first.
#[test]
fn pattern_mode_without_a_sample_paints_the_solid_colour() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width":40,"height":40,"depth":8,"mode":"rgb","background":"white"})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("tools.setColors", json!({"foreground": "#0000ff"})).unwrap();
    s.execute("tools.setColorSource", json!({"pattern": true})).unwrap();
    assert!(s.tools.brush.pattern_enabled);
    assert!(s.tools.brush.sampled_pattern.is_none(), "no pattern sampled yet");
    assert!(!s.tools.brush.pattern_solid, "not a solid pick — simply no patch yet");
    s.execute("paint.stroke", json!({"points":[[20,20]],"size":12,"hardness":100})).unwrap();
    let st = s.active().unwrap();
    let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
    let p = surf.rgba(20, 20);
    assert!(p[3] > 0.5 && p[2] > 0.9 && p[0] < 0.1 && p[1] < 0.1, "图案 without a patch paints the solid colour: {p:?}");
}

/// 图案 can output a single colour too: a colour picked while the mode is armed keeps 图案 on and
/// paints that colour (a monochrome stroke) instead of the patch, and the patch is kept for the
/// way back.
#[test]
fn a_solid_pick_in_pattern_mode_paints_that_colour() {
    let mut s = session_with_patch();
    // The same stroke over a patch that cannot paint it: the diamond leaves its square empty.
    let stroke = json!({"points":[[20,40],[100,40]],"size":24,"hardness":100});
    s.execute("paint.stroke", stroke.clone()).unwrap();
    let pattern_pixel = {
        let st = s.active().unwrap();
        let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
        surf.rgba(60, 29)
    };
    assert!(pattern_pixel[3] < 0.1, "the patch's transparent corner shows through: {pattern_pixel:?}");
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("tools.setColors", json!({"foreground": "#0000ff"})).unwrap();
    s.execute("tools.setColorSource", json!({"pattern": true, "solid": true})).unwrap();
    assert!(s.tools.brush.pattern_enabled && s.tools.brush.pattern_solid, "图案 stays armed, on the solid colour");
    let patch = s.tools.brush.sampled_pattern.clone().expect("the patch is kept");
    s.execute("paint.stroke", stroke).unwrap();
    let st = s.active().unwrap();
    let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
    let p = surf.rgba(60, 29);
    assert!(p[3] > 0.5, "the solid stroke fills the dab's whole disc: {p:?}");
    assert!(p[2] > 0.9 && p[0] < 0.1 && p[1] < 0.1, "it paints the picked colour, not the patch: {p:?}");
    assert_eq!(s.tools.brush.sampled_pattern, Some(patch), "the patch is kept");
    // 图案 itself (the button) brings the patch back.
    s.execute("tools.setColorSource", json!({"pattern": true})).unwrap();
    assert!(!s.tools.brush.pattern_solid, "图案 paints the patch again");
}

/// Sampling a pattern puts its average colour on the swatch: the colour area has one value to
/// show while 图案 paints the patch, and a mono stroke paints exactly that value.
#[test]
fn sampling_a_pattern_shows_its_average_colour() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width":8,"height":8,"depth":8,"mode":"rgb","background":"white"})).unwrap();
    s.execute("select.rect", json!({"x":0,"y":0,"width":4,"height":8})).unwrap();
    s.execute("edit.fill", json!({"color":"#ff0000"})).unwrap();
    s.execute("select.rect", json!({"x":4,"y":0,"width":4,"height":8})).unwrap();
    s.execute("edit.fill", json!({"color":"#0000ff"})).unwrap();
    s.execute("select.deselect", json!({})).unwrap();
    s.execute("tools.setColors", json!({"foreground": "#00ff00"})).unwrap();
    s.execute("tools.setColorSource", json!({"pattern": true, "solid": true})).unwrap();
    s.execute("document.samplePattern", json!({"x":4,"y":4,"size":8})).unwrap();
    let fg = s.tools.foreground;
    // Half red, half blue: the alpha-weighted mean, never the colour the swatch had before.
    assert!((fg[0] - 0.5).abs() < 0.06 && (fg[2] - 0.5).abs() < 0.06 && fg[1] < 0.06, "the average shows: {fg:?}");
    assert_eq!(fg[3], 1.0, "the swatch is opaque");
    assert!(!s.tools.brush.pattern_solid, "a new sample brings the patch output back");
}

/// A fully transparent patch has no colour to show: the swatch keeps the colour it had.
#[test]
fn a_transparent_patch_leaves_the_swatch_alone() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width":4,"height":4,"depth":8,"mode":"rgb","background":"transparent"})).unwrap();
    s.execute("tools.setColors", json!({"foreground": "#00ff00"})).unwrap();
    s.execute("document.samplePattern", json!({"x":1,"y":1,"size":4})).unwrap();
    assert_eq!(s.tools.foreground, [0.0, 1.0, 0.0, 1.0], "nothing visible to average");
}
