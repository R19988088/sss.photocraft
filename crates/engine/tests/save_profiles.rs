//! Preferences › Saving: per-format colour profiles and the converted copy the app saves.

use photocraft_cms::{Builtin, Intent};
use photocraft_color::{Color, ColorMode, SampleType};
use photocraft_doc::Document;
use photocraft_engine::{Session, color_cmds};
use photocraft_geom::Size;
use serde_json::json;

#[test]
fn saving_profiles_default_per_format_and_validate() {
    let mut s = Session::new();
    {
        let save = &s.prefs().save;
        assert_eq!((save.sssp.as_str(), save.tiff.as_str()), ("display-p3", "display-p3"), "SSSP and TIFF default to Display P3");
        for (format, value) in [
            ("psd", &save.psd),
            ("jpeg", &save.jpeg),
            ("png", &save.png),
            ("webp", &save.webp),
            ("pdf", &save.pdf),
            ("ora", &save.ora),
        ] {
            assert_eq!(value.as_str(), "srgb", "{format} defaults to sRGB");
        }
        assert_eq!(save.profile_for_extension("tif"), Some("display-p3"));
        assert_eq!(save.profile_for_extension("tiff"), Some("display-p3"));
        assert_eq!(save.profile_for_extension("jpg"), Some("srgb"));
        assert_eq!(save.profile_for_extension("psd"), Some("srgb"));
        assert_eq!(save.profile_for_extension("ora"), Some("srgb"));
        assert_eq!(save.profile_for_extension("gif"), None, "formats without a preference keep the exporter's sRGB output");
    }
    let sections = photocraft_engine::prefs::SECTIONS;
    assert!(sections.iter().any(|(id, title)| *id == "save" && *title == "Saving"), "{sections:?}");
    // Old preferences without the section load the defaults; the choices validate and reset.
    let loaded: photocraft_engine::prefs::Preferences = serde_json::from_value(json!({"export": {}})).unwrap();
    assert_eq!(loaded.save, photocraft_engine::prefs::Save::default());
    s.execute("prefs.set", json!({"path": "save.tiff", "value": "srgb"})).unwrap();
    assert_eq!(s.prefs().save.tiff, "srgb");
    assert!(s.execute("prefs.set", json!({"path": "save.sssp", "value": "vulkan"})).is_err(), "unknown profiles are refused");
    assert_eq!(s.prefs().save.sssp, "display-p3");
    s.execute("prefs.reset", json!({"path": "save"})).unwrap();
    assert_eq!(s.prefs().save, photocraft_engine::prefs::Save::default());
}

#[test]
fn document_for_save_converts_to_the_saving_profile() {
    let red_doc = || {
        Document::with_background("Red", Size::new(8, 8), ColorMode::Rgb, SampleType::U8, Color::rgba(1.0, 0.0, 0.0, 1.0))
    };
    let original = red_doc();
    assert!(original.icc_profile.is_none());
    let red = original.layers[0].surface().unwrap().pixel(4, 4);
    assert!(color_cmds::save_target_profile("srgb").is_some());
    assert!(color_cmds::save_target_profile("display-p3").is_some());
    assert!(color_cmds::save_target_profile("document").is_none());
    assert!(color_cmds::save_target_profile("vulkan").is_none());
    // "document" and unknown ids keep the document unchanged.
    assert!(color_cmds::document_for_save(&original, "document", Intent::RelativeColorimetric, true).unwrap().is_none());
    assert!(color_cmds::document_for_save(&original, "vulkan", Intent::RelativeColorimetric, true).unwrap().is_none());
    // Untagged sRGB → Display P3: converted pixel values, tagged Display P3.
    let p3 = color_cmds::document_for_save(&original, "display-p3", Intent::RelativeColorimetric, true).unwrap().expect("converted");
    assert_eq!(p3.icc_profile.as_deref(), Some(&*Builtin::DisplayP3.profile().to_bytes()));
    assert!(color_cmds::document_profile(&p3).same_colors(Builtin::DisplayP3.profile()));
    let converted = p3.layers[0].surface().unwrap().pixel(4, 4);
    assert!(converted[0] < red[0] - 0.02 && converted[1] > red[1] + 0.05, "sRGB red is wider in P3: {red:?} -> {converted:?}");
    assert!(color_cmds::document_for_save(&original, "srgb", Intent::RelativeColorimetric, true).unwrap().is_some(), "an untagged sRGB document is tagged on save");
    // Original untouched; a document already in the target profile with it attached is unchanged.
    assert_eq!(original.icc_profile, None);
    assert_eq!(original.layers[0].surface().unwrap().pixel(4, 4), red);
    let mut tagged = Session::new();
    let mut doc = red_doc();
    color_cmds::convert_document(&mut doc, Builtin::DisplayP3.profile(), Intent::RelativeColorimetric, true).unwrap();
    tagged.add_document(doc, None);
    assert!(color_cmds::document_for_save(&tagged.active().unwrap().doc, "display-p3", Intent::RelativeColorimetric, true).unwrap().is_none());
    // Non-RGB documents keep their own mode and profile.
    let mut cmyk = Session::new();
    cmyk.add_document(red_doc(), None);
    cmyk.execute("image.mode.cmyk", json!({})).unwrap();
    let active = cmyk.active().unwrap().doc.clone();
    assert_eq!(active.mode, ColorMode::Cmyk);
    assert!(color_cmds::document_for_save(&active, "srgb", Intent::RelativeColorimetric, true).unwrap().is_none());
}
