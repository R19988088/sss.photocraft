//! The Mixer Brush's live preview must end on the pixels its commit writes: the same dabs, the
//! same mixing, one dab at a time. (An integration test so it builds without the crate's legacy
//! unit-test modules.)
use photocraft_engine::brush_cmds::mixer_live::LiveMixer;
use photocraft_engine::Session;
use serde_json::json;

fn layer_surface(s: &Session) -> photocraft_raster::Surface {
    let st = s.active().unwrap();
    st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().clone()
}

#[test]
fn live_mixer_ends_on_the_committed_pixels() {
    for sample_all in [false, true] {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 240, "height": 120, "background": "white"})).unwrap();
    // A blue block on the left half: the wet brush picks it up and drags it right.
    s.execute("select.rect", json!({"x": 0, "y": 0, "width": 110, "height": 120})).unwrap();
    s.execute("edit.fill", json!({"color": [0.1, 0.3, 0.9, 1.0]})).unwrap();
    s.execute("select.deselect", json!({})).unwrap();

    let p = json!({
        "points": [[40.0, 60.0], [200.0, 60.0]],
        "size": 36.0,
        "hardness": 0.6,
        "wet": 80,
        "mix": 80,
        "load": 100,
        "flow": 100,
        "color": [0.9, 0.2, 0.1, 1.0],
        "sampleAllLayers": sample_all,
    });
    let live = LiveMixer::begin(&s, &p).unwrap();
    let id = s.active().unwrap().active_layer.unwrap();
    let preview = live.doc.layer(id).unwrap().surface().unwrap().clone();
    // The preview is a copy: the session's document has not changed.
    assert_eq!(layer_surface(&s).rgba(160, 60), [1.0, 1.0, 1.0, 1.0], "the preview must not paint the document");

    s.execute("paint.mixerBrush", p).unwrap();
    let committed = layer_surface(&s);
    let bounds = live.bounds();
    let (x0, y0, x1, y1) = (bounds.x0, bounds.y0, bounds.x1 - 4, bounds.y1);
    let mut worst = 0.0f32;
    for y in y0..y1 {
        for x in x0..x1 {
            let (a, b) = (preview.rgba(x, y), committed.rgba(x, y));
            worst = worst.max(a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max));
        }
    }
    // The commit works over the whole stroke's bounds, the preview one dab at a time: a soft tip's
    // falloff just past a dab's radius can differ by a level or two at the seams.
    assert!(worst <= 4.0 / 255.0, "sampleAllLayers {sample_all}: preview vs commit differ by {worst}");
    }
}
#[test]
fn live_mixer_offer_is_taken_and_release_is_the_preview() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 240, "height": 120, "background": "white"})).unwrap();
    s.execute("select.rect", json!({"x": 0, "y": 0, "width": 110, "height": 120})).unwrap();
    s.execute("edit.fill", json!({"color": [0.1, 0.3, 0.9, 1.0]})).unwrap();
    s.execute("select.deselect", json!({})).unwrap();

    let settings = json!({
        "size": 36.0,
        "hardness": 0.6,
        "wet": 80,
        "mix": 80,
        "load": 100,
        "flow": 100,
        "color": [0.9, 0.2, 0.1, 1.0],
    });
    let mut press = settings.clone();
    press["points"] = json!([[40.0, 60.0]]);
    let mut live = LiveMixer::begin(&s, &press).unwrap();
    live.push(&[photocraft_engine::paint::StrokePoint::new(200.0, 60.0, 1.0)]).unwrap();
    live.finish().unwrap();
    let id = s.active().unwrap().active_layer.unwrap();
    let preview = live.doc.layer(id).unwrap().surface().unwrap().clone();
    let bounds = live.bounds();
    s.offer_live_mixer(live).unwrap();

    let mut release = settings.clone();
    release["points"] = json!([[40.0, 60.0], [200.0, 60.0]]);
    let r = s.execute("paint.mixerBrush", release).unwrap();
    assert_eq!(r["fromLive"], json!(true), "the commit stores the preview: {r}");
    let committed = layer_surface(&s);
    for y in bounds.y0..bounds.y1 {
        for x in bounds.x0..bounds.x1 {
            assert_eq!(preview.rgba(x, y), committed.rgba(x, y), "pixel {x},{y}");
        }
    }
}
