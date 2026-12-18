//! The save/close workflow for a document whose own file is a TIFF: closing saves in place with
//! LZW and the full layers, without a file chooser or TIFF Options, and a failed write keeps the
//! unsaved-changes prompt up.
use super::*;
use crate::tiff_options_ui;
use egui_kittest::kittest::Queryable;
use std::{cell::RefCell, rc::Rc};

type Writes = Rc<RefCell<Vec<(String, Vec<u8>)>>>;

/// A harness over two documents, the first dirty with `original.tif` as its own file, with the
/// close command intercepted. Exports record the document, the TIFF compression and whether the
/// layers were kept.
fn tiff_close_app(command: &str) -> (Prompted, Writes, DocId, DocId) {
    let _gpu = photocraft_testkit::gpu_lock();
    let mut app = app_with_docs(2);
    make_dirty(&mut app, 0);
    let (saved, other) = (doc_id(&app, 0), doc_id(&app, 1));
    app.session.active_mut().unwrap().path = Some("original.tif".into());
    let writes: Writes = Rc::default();
    let written = writes.clone();
    app.services.export = Some(Box::new(move |doc, _, settings| {
        Ok((serde_json::to_vec(&(doc.id, tiff_options_ui::compression_name(settings.tiff_compression), settings.tiff_layers)).unwrap(), Vec::new()))
    }));
    app.services.write = Some(Box::new(move |path, bytes| {
        written.borrow_mut().push((path.to_string(), bytes.to_vec()));
        Ok(())
    }));
    let builder = egui_kittest::Harness::builder().with_size(egui::vec2(800.0, 600.0));
    let mut h = builder.build_ui_state(
        |ui, app| {
            show(app, ui.ctx());
            app.poll_file_dialog(ui.ctx(), None);
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::ALL[0]);
    h.ctx.set_os(egui::os::OperatingSystem::Windows);
    assert!(intercept(h.state_mut(), command, &Value::Null));
    h.run_steps(2);
    (h, writes, saved, other)
}

fn tiff_payload(doc: DocId) -> Vec<u8> {
    serde_json::to_vec(&(doc, "lzw", true)).unwrap()
}

#[test]
fn closing_a_dirty_tiff_saves_in_place_with_lzw_and_layers_without_a_dialog() {
    for command in ["file.close", "file.closeAll", EXIT] {
        let (mut h, writes, saved, other) = tiff_close_app(command);
        h.key_press(Key::Y);
        h.run_steps(3);
        assert_eq!(writes.borrow().as_slice(), &[("original.tif".into(), tiff_payload(saved))], "{command}");
        assert!(!h.state().file_dialog_open() && !h.state().save_options_open(), "{command}");
        assert!(h.state().discard.is_none(), "{command}");
        match command {
            EXIT => assert!(h.state().allow_close),
            "file.closeAll" => assert!(h.state().session.documents().is_empty()),
            _ => {
                assert_eq!(h.state().session.documents().len(), 1);
                assert_eq!(doc_id(h.state(), 0), other);
            }
        }
    }
}

#[test]
fn failing_a_tiff_save_keeps_the_original_unsaved_and_asks_again() {
    for outcome in ["export error", "write error"] {
        let (mut h, writes, _, _) = tiff_close_app("file.close");
        match outcome {
            "export error" => h.state_mut().services.export = Some(Box::new(|_, _, _| Err("cannot encode".into()))),
            _ => h.state_mut().services.write = Some(Box::new(|_, _| Err("disk full".into()))),
        }
        h.key_press(Key::Y);
        h.run_steps(3);
        assert_eq!(h.state().session.documents().len(), 2, "{outcome}");
        assert_eq!(docs_left(&h), Some(1), "{outcome}");
        assert!(h.query_by_label("(Y)es").is_some(), "{outcome}: the close prompt is still up");
        let original = &h.state().session.documents()[0];
        assert!(original.is_dirty(), "{outcome}");
        assert_eq!(original.path.as_deref(), Some("original.tif"), "{outcome}");
        assert!(writes.borrow().is_empty(), "{outcome}");
        assert!(h.state().ui.status_error, "{outcome}");
    }
}

#[test]
fn close_all_saves_each_dirty_tiff_in_place() {
    let (mut h, writes, first, second) = tiff_close_app("file.closeAll");
    make_dirty(h.state_mut(), 1);
    h.state_mut().session.active_mut().unwrap().path = Some("second.tif".into());
    // Rebuild the prompt after making the second document dirty.
    h.state_mut().discard = None;
    assert!(intercept(h.state_mut(), "file.closeAll", &Value::Null));
    h.run_steps(2);
    h.key_press(Key::Y);
    h.run_steps(3);
    assert_eq!(writes.borrow().as_slice(), &[("original.tif".into(), tiff_payload(first))]);
    assert_eq!(h.state().session.documents().len(), 1, "each saved document closes once written");
    assert!(h.query_by_label("(Y)es").is_some(), "the next unsaved document is asked about");
    h.key_press(Key::Y);
    h.run_steps(3);
    assert_eq!(writes.borrow().as_slice(), &[("original.tif".into(), tiff_payload(first)), ("second.tif".into(), tiff_payload(second))]);
    assert!(h.state().session.documents().is_empty());
    assert!(h.state().discard.is_none());
}