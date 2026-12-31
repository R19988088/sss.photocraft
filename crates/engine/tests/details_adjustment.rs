use photocraft_color::ColorMode;
use photocraft_doc::{Adjustment, LayerContent};
use photocraft_engine::Session;
use photocraft_engine::adjust_params::{from_params, to_params};
use serde_json::json;

fn defaults() -> Adjustment {
    Adjustment::Details { sharpness: 0.0, clarity: 15.0, dehaze: 0.0, structure: 10.0, center: 0.0, emboss: 0.0 }
}

#[test]
fn details_params_clamp_default_and_round_trip() {
    assert_eq!(from_params("details", &json!({}), None, ColorMode::Rgb).unwrap(), defaults());
    let a = from_params(
        "details",
        &json!({"sharpness": 250, "clarity": -500, "dehaze": 12.5, "structure": 10, "center": -20}),
        None,
        ColorMode::Rgb,
    )
    .unwrap();
    assert_eq!(a, Adjustment::Details { sharpness: 100.0, clarity: -100.0, dehaze: 12.5, structure: 10.0, center: -20.0, emboss: 0.0 });
    assert_eq!(from_params("details", &to_params(&a), None, ColorMode::Rgb).unwrap(), a);
    let partial = from_params("details", &json!({"clarity": 30}), Some(&a), ColorMode::Rgb).unwrap();
    assert_eq!(partial, Adjustment::Details { sharpness: 100.0, clarity: 30.0, dehaze: 12.5, structure: 10.0, center: -20.0, emboss: 0.0 });
    let embossed = from_params("details", &json!({"emboss": 60, "clarity": 0}), None, ColorMode::Rgb).unwrap();
    assert_eq!(embossed, Adjustment::Details { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 10.0, center: 0.0, emboss: 60.0 });
    assert!(from_params("details", &json!({"sharpness": "loud"}), None, ColorMode::Rgb).is_err());
}

fn textured_session() -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 48, "height": 40, "depth": 8, "mode": "rgb"})).unwrap();
    s.edit("texture", |doc, active| {
        let bounds = doc.bounds();
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        let fmt = surf.format();
        let mut px = Vec::new();
        for y in 0..40 {
            for x in 0..48 {
                let v = if (x / 5 + y / 4) % 2 == 0 { 0.2 } else { 0.8 };
                px.extend(photocraft_raster::from_rgba(&fmt, [v, (v * 0.7 + 0.1), 1.0 - v, 1.0]));
            }
        }
        surf.write_region(bounds, &px);
        Ok(())
    })
    .unwrap();
    s
}

#[test]
fn details_commands_create_default_layer_and_adjust_pixels() {
    let mut s = textured_session();
    let n = s.active().unwrap().doc.layers.len();
    s.execute("layer.newAdjustmentLayer.details", json!({})).unwrap();
    let st = s.active().unwrap();
    assert_eq!(st.doc.layers.len(), n + 1);
    match &st.doc.layers.last().unwrap().content {
        LayerContent::Adjustment(a) => assert_eq!(*a, defaults()),
        other => panic!("{other:?}"),
    }
    // A fresh details layer is active (not a pixel layer): destructive use must be refused.
    assert!(s.execute("image.adjustments.details", json!({"clarity": 40})).is_err());

    let mut s = textured_session();
    let before = {
        let st = s.active().unwrap();
        st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().read_region(st.doc.bounds())
    };
    s.execute(
        "image.adjustments.details",
        json!({"sharpness": 60, "clarity": 80, "dehaze": 20, "structure": 70, "center": 40}),
    )
    .unwrap();
    let after = {
        let st = s.active().unwrap();
        st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().read_region(st.doc.bounds())
    };
    assert_ne!(after, before);
    assert!(after.iter().chain(before.iter()).all(|v| v.is_finite()));
}