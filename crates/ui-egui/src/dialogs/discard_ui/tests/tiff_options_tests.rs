//! TIFF saves: File › Save, Save As and Save a Copy write a TIFF without opening TIFF Options,
//! with LZW compression and the document's full layers (adjustment layers included). Scripted
//! `tiff*` answers still choose for themselves; recording and playback keep the answers.
use super::*;
use crate::{FileDialogAnswer, tiff_options_ui};
use egui_kittest::kittest::Queryable;
use std::{cell::RefCell, rc::Rc};

type Writes = Rc<RefCell<Vec<(String, Vec<u8>)>>>;

/// What a write was asked for: compression, Save Transparency, pyramid, layers.
fn asked(compression: &str, transparency: Option<bool>, pyramid: bool, layers: bool) -> Vec<u8> {
    serde_json::to_vec(&(compression, transparency, pyramid, layers)).unwrap()
}

/// A harness with one 8×8 document (`background`: "white" or "transparent") whose exports record
/// their TIFF settings and whose save dialogs answer with `to`.
fn tiff_app(background: &str, to: &str) -> (Prompted, Writes) {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 8, "height": 8, "background": background})).unwrap();
    app.sync_views();
    let writes: Writes = Rc::default();
    let written = writes.clone();
    app.services.file_dialog = Some(crate::file_dialog::fake(vec![Some(FileDialogAnswer::SaveTo(to.into()))]).0);
    app.services.export = Some(Box::new(|_, _, s| {
        Ok((asked(tiff_options_ui::compression_name(s.tiff_compression), s.tiff_transparency, s.tiff_pyramid, s.tiff_layers), Vec::new()))
    }));
    app.services.write = Some(Box::new(move |path, bytes| {
        written.borrow_mut().push((path.to_string(), bytes.to_vec()));
        Ok(())
    }));
    let builder = egui_kittest::Harness::builder().with_size(egui::vec2(800.0, 600.0));
    let h = builder.build_ui_state(
        |ui, app| {
            show(app, ui.ctx());
            app.poll_file_dialog(ui.ctx(), None);
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::ALL[0]);
    h.ctx.set_os(egui::os::OperatingSystem::Windows);
    (h, writes)
}

/// Save As writes straight away: LZW, the full layer stack kept (the flat background still asks
/// for layers; the exporter writes a plain flat page for it), no TIFF Options dialog.
#[test]
fn save_as_writes_lzw_with_full_layers_and_no_dialog() {
    let (mut h, writes) = tiff_app("white", "unused.tif");
    h.state_mut().run("actions.record", json!({})).unwrap();
    h.state_mut().save_as(Some("p.tif".into())).unwrap();
    h.run_steps(2);
    assert!(!h.state().save_options_open());
    assert!(h.query_by_label("TIFF Options").is_none());
    assert_eq!(writes.borrow().as_slice(), &[("p.tif".to_string(), asked("lzw", None, false, true))]);
    assert_eq!(h.state().session.active().unwrap().path.as_deref(), Some("p.tif"));
    // A raster layer and an adjustment layer: the save asks for every layer to be kept.
    h.state_mut().run("layer.new.layer", json!({})).unwrap();
    h.state_mut().run("layer.newAdjustmentLayer.invert", json!({})).unwrap();
    h.state_mut().save_as(Some("q.tif".into())).unwrap();
    h.run_steps(2);
    assert!(!h.state().save_options_open());
    assert_eq!(writes.borrow().last().unwrap(), &("q.tif".to_string(), asked("lzw", None, false, true)));
    h.state_mut().run("actions.stop", json!({})).unwrap();
    assert_eq!(
        h.state().session.actions.list[0].steps,
        [
            ("file.saveAs".into(), json!({"path": "p.tif", "tiffLayers": true, "tiffCompression": "lzw"})),
            ("layer.new.layer".into(), json!({})),
            ("layer.newAdjustmentLayer.invert".into(), json!({})),
            ("file.saveAs".into(), json!({"path": "q.tif", "tiffLayers": true, "tiffCompression": "lzw"})),
        ]
    );
    // Playback writes the same files without asking.
    writes.borrow_mut().clear();
    let played = h.state_mut().run("actions.play", json!({"action": 0})).unwrap();
    assert!(played.get("failed").is_none(), "{played}");
    h.run_steps(2);
    assert_eq!(
        writes.borrow().as_slice(),
        &[("p.tif".to_string(), asked("lzw", None, false, true)), ("q.tif".to_string(), asked("lzw", None, false, true))]
    );
}

/// Save As through the file chooser: after the user picks a TIFF name the save is written at
/// once, with no follow-up TIFF Options dialog.
#[test]
fn save_as_through_the_file_dialog_writes_a_tiff_without_a_second_dialog() {
    let (mut h, writes) = tiff_app("transparent", "picked.tif");
    h.state_mut().save_as(None).unwrap();
    h.run_steps(4);
    assert!(!h.state().file_dialog_open() && !h.state().save_options_open());
    assert!(h.query_by_label("TIFF Options").is_none());
    assert_eq!(writes.borrow().as_slice(), &[("picked.tif".to_string(), asked("lzw", None, false, true))]);
    assert_eq!(h.state().session.active().unwrap().path.as_deref(), Some("picked.tif"));
}

/// Save a Copy to a TIFF writes LZW with all layers (the adjustment layer included), keeps the
/// document's own path, and replays as a `file.saveACopy` step with the same answer.
#[test]
fn save_a_copy_writes_lzw_with_layers_and_replays() {
    let (mut h, writes) = tiff_app("white", "copy.tif");
    h.state_mut().run("layer.newAdjustmentLayer.invert", json!({})).unwrap();
    h.state_mut().run("actions.record", json!({})).unwrap();
    let ctx = h.ctx.clone();
    crate::menus::invoke(h.state_mut(), &ctx, "file.saveACopy", json!({})).unwrap();
    h.run_steps(3);
    assert!(!h.state().save_options_open());
    assert!(h.query_by_label("TIFF Options").is_none());
    assert_eq!(writes.borrow().as_slice(), &[("copy.tif".to_string(), asked("lzw", None, false, true))]);
    assert_eq!(h.state().session.active().unwrap().path, None, "a copy");
    h.state_mut().run("actions.stop", json!({})).unwrap();
    assert_eq!(
        h.state().session.actions.list[0].steps,
        [("file.saveACopy".into(), json!({"path": "copy.tif", "tiffLayers": true, "tiffCompression": "lzw"}))]
    );
    writes.borrow_mut().clear();
    let played = h.state_mut().run("actions.play", json!({"action": 0})).unwrap();
    assert!(played.get("failed").is_none(), "{played}");
    assert_eq!(writes.borrow().as_slice(), &[("copy.tif".to_string(), asked("lzw", None, false, true))]);
}

/// File › Save on a TIFF the document already owns writes in place with LZW and its layers, with
/// no dialog of any kind. Recorded, it is a plain Save (no path) that keeps the TIFF answer, so
/// playback writes the file the action is played on (#3531).
#[test]
fn recorded_plain_save_of_a_tiff_writes_the_file_it_is_played_on() {
    let (mut h, writes) = tiff_app("white", "unused.tif");
    let ctx = h.ctx.clone();
    crate::menus::invoke(h.state_mut(), &ctx, "file.saveAs", json!({"path": "own.tif", "tiffCompression": "none"})).unwrap();
    h.state_mut().run("actions.record", json!({})).unwrap();
    let r = crate::menus::invoke(h.state_mut(), &ctx, "file.save", json!({})).unwrap();
    assert_eq!(r["path"], "own.tif");
    h.run_steps(2);
    assert!(!h.state().save_options_open() && !h.state().file_dialog_open());
    assert_eq!(writes.borrow().last().unwrap(), &("own.tif".to_string(), asked("lzw", None, false, true)));
    h.state_mut().run("actions.stop", json!({})).unwrap();
    assert_eq!(h.state().session.actions.list[0].steps, [("file.save".into(), json!({"tiffLayers": true, "tiffCompression": "lzw"}))]);
    crate::menus::invoke(h.state_mut(), &ctx, "file.saveAs", json!({"path": "other.tif", "tiffCompression": "none"})).unwrap();
    writes.borrow_mut().clear();
    let played = h.state_mut().run("actions.play", json!({"action": 0})).unwrap();
    assert!(played.get("failed").is_none(), "{played}");
    assert_eq!(writes.borrow().as_slice(), &[("other.tif".to_string(), asked("lzw", None, false, true))]);
}

/// A scripted plain Save that passes the TIFF answers keeps them and is recorded the same way:
/// `file.save` with the answers and no path, so playback writes the file it is played on.
#[test]
fn recorded_scripted_plain_save_of_a_tiff_has_no_path() {
    let (mut h, writes) = tiff_app("white", "unused.tif");
    let ctx = h.ctx.clone();
    crate::menus::invoke(h.state_mut(), &ctx, "file.saveAs", json!({"path": "own.tif", "tiffCompression": "none"})).unwrap();
    h.state_mut().run("actions.record", json!({})).unwrap();
    crate::menus::invoke(h.state_mut(), &ctx, "file.save", json!({"tiffCompression": "lzw", "tiffTransparency": false, "tiffPyramid": true}))
        .unwrap();
    h.run_steps(2);
    h.state_mut().run("actions.stop", json!({})).unwrap();
    assert_eq!(
        h.state().session.actions.list[0].steps,
        [("file.save".into(), json!({"tiffLayers": true, "tiffCompression": "lzw", "tiffTransparency": false, "tiffPyramid": true}))]
    );
    crate::menus::invoke(h.state_mut(), &ctx, "file.saveAs", json!({"path": "other.tif", "tiffCompression": "none"})).unwrap();
    writes.borrow_mut().clear();
    let played = h.state_mut().run("actions.play", json!({"action": 0})).unwrap();
    assert!(played.get("failed").is_none(), "{played}");
    assert_eq!(writes.borrow().as_slice(), &[("other.tif".to_string(), asked("lzw", Some(false), true, true))]);
}

/// Explicit `tiff*` answers still skip the default: a scripted Save As chooses its compression,
/// Save Transparency and pyramid. A bad value is an error, not a save.
#[test]
fn scripted_tiff_answers_override_the_defaults() {
    let (mut h, writes) = tiff_app("transparent", "unused.tif");
    let ctx = h.ctx.clone();
    crate::menus::invoke(h.state_mut(), &ctx, "file.saveAs", json!({"path": "s.tif", "tiffCompression": "zip", "tiffTransparency": true, "tiffPyramid": true}))
        .unwrap();
    h.run_steps(2);
    assert_eq!(writes.borrow().as_slice(), &[("s.tif".to_string(), asked("zip", Some(true), true, true))]);
    for bad in [json!({"path": "b.tif", "tiffCompression": "jpeg"}), json!({"path": "b.tif", "tiffPyramid": "yes"})] {
        assert!(crate::menus::invoke(h.state_mut(), &ctx, "file.saveAs", bad.clone()).is_err(), "{bad}");
    }
    assert_eq!(writes.borrow().len(), 1);
    // Automation saves never prompt, and take the answers too.
    let choices = crate::FormatChoices::from_params(&json!({"tiffCompression": "lzw"}), "app.save").unwrap();
    h.state_mut().services.automation_write = Some(Box::new({
        let w = writes.clone();
        move |path, bytes| {
            w.borrow_mut().push((path.to_string(), bytes.to_vec()));
            Ok(())
        }
    }));
    h.state_mut().save_automation_with(Some("a.tif".into()), choices).unwrap();
    assert_eq!(writes.borrow().last().unwrap(), &("a.tif".to_string(), asked("lzw", None, false, true)));
}

/// The save uses the settings of the document being saved, with its own path, not whichever tab
/// is active when the write runs.
#[test]
fn save_uses_the_documents_own_settings() {
    let (mut h, _) = tiff_app("white", "unused.tif");
    let seen: Rc<RefCell<Vec<Option<std::path::PathBuf>>>> = Rc::default();
    let saw = seen.clone();
    h.state_mut().services.export = Some(Box::new(move |_, _, s| {
        saw.borrow_mut().push(s.document_path.clone());
        Ok((Vec::new(), Vec::new()))
    }));
    h.state_mut().save_as(Some("a.tif".into())).unwrap();
    h.run_steps(2);
    let a = h.state().active_doc_id().unwrap();
    assert_eq!(h.state().session.active().unwrap().path.as_deref(), Some("a.tif"));
    h.state_mut().run("file.new", json!({"width": 8, "height": 8, "background": "white"})).unwrap();
    h.state_mut().sync_views();
    let b = h.state().active_doc_id().unwrap();
    h.state_mut().refocus(a).unwrap();
    seen.borrow_mut().clear();
    h.state_mut().save_as(Some("b.tif".into())).unwrap();
    h.run_steps(2);
    assert_eq!(seen.borrow().as_slice(), &[Some(std::path::PathBuf::from("a.tif"))]);
    let _ = b;
}