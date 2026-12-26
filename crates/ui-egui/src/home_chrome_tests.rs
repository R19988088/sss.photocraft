//! The Home screen is only the menu bar and the Home content: the tool strip, options bar, status
//! bar and docks are not drawn under it, and come back when Home is dismissed. The saved panel
//! preferences are never touched by showing Home.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

use crate::PhotocraftApp;
use crate::theme::ThemeKind;

/// The real app (every panel on) in `theme`, with a document open when `document`.
fn app(theme: ThemeKind, document: bool, auto_show: bool) -> Harness<'static, PhotocraftApp> {
    let mut s = photocraft_engine::Session::new();
    if document {
        s.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
    }
    s.edit_prefs(|p| p.general.auto_show_home_screen = auto_show);
    let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_max_steps(64).build_eframe(move |cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, theme);
        let mut app = PhotocraftApp::new(s, crate::Services::default());
        app.ui.theme = theme;
        app
    });
    h.run_steps(6);
    h
}

fn chrome_shown(h: &Harness<'static, PhotocraftApp>, when: &str) -> bool {
    // Tool buttons are named "Move Tool  (V)" (the shortcut follows), the dock's footer button "Create a new layer".
    let toolbar = h.query_all_by_label_contains("Move Tool").next().is_some();
    let dock = h.query_all_by_label_contains("Create a new layer").next().is_some();
    assert_eq!(toolbar, dock, "{when}: the tool strip and the dock come and go together (toolbar {toolbar}, dock {dock})");
    toolbar
}

/// The options bar: the Move tool group appears in both the toolbar and the options bar.
fn options_bar_shown(h: &Harness<'static, PhotocraftApp>) -> bool {
    h.query_all_by_label_contains("Move Tool").count() >= 2
}

/// Put the Home overlay in front of the open documents. The custom build hides the options-bar
/// Home button (514b61f365), so tests show the overlay the way the app stores it.
fn show_home_over_documents(h: &mut Harness<'static, PhotocraftApp>) {
    let n = h.state().session.documents().len();
    h.state_mut().ui.chrome.home = Some(n);
    h.run_steps(2);
}

/// Home has no rail entry any more: Esc returns to the open document.
fn leave_home_with_escape(h: &mut Harness<'static, PhotocraftApp>) {
    h.key_press(egui::Key::Escape);
    h.run_steps(6);
}

#[test]
fn no_documents_with_auto_show_draws_only_the_home_content() {
    let h = app(ThemeKind::Pro, false, true);
    assert!(h.query_by_label("New file").is_some(), "Home content");
    assert!(h.query_by_label("Recent").is_some(), "the date timeline keeps Recent");
    assert!(!chrome_shown(&h, "no documents, auto-show"), "no tool strip or dock under Home");
    assert!(h.query_by_label("No document").is_none(), "no status bar");
    assert_eq!(h.query_all_by_label("Home").count(), 0, "the rail no longer has a Home entry");
    assert!(h.query_by_label("Learn").is_none(), "the rail no longer has a Learn entry");
    assert!(h.query_by_label("Website").is_none(), "the old bottom links are gone");
    assert!(h.query_by_label("Discord").is_none(), "the old bottom links are gone");
    assert!(h.query_by_label("GitHub").is_none(), "the old bottom links are gone");
    for label in ["Weibo", "Xiaohongshu", "Afdian", "photocraft upstream"] {
        assert!(h.query_by_label(label).is_some(), "the bottom rail shows {label}");
    }
}

#[test]
fn home_rail_social_links_share_one_column_and_keep_the_designed_rhythm() {
    let h = app(ThemeKind::Pro, false, true);
    let weibo = h.query_by_label("Weibo").expect("Weibo link").rect();
    let xhs = h.query_by_label("Xiaohongshu").expect("Xiaohongshu link").rect();
    let afdian = h.query_by_label("Afdian").expect("Afdian link").rect();
    let upstream = h.query_by_label("photocraft upstream").expect("upstream link").rect();
    for (name, rect) in [("Xiaohongshu", xhs), ("Afdian", afdian), ("photocraft upstream", upstream)] {
        assert!((rect.left() - weibo.left()).abs() <= 1.0, "{name} shares the link column");
        assert!((rect.width() - weibo.width()).abs() <= 1.0, "{name} has the same hit row");
    }
    assert!((xhs.top() - weibo.top() - 34.0).abs() <= 1.0, "Weibo → Xiaohongshu is one 34 px row");
    assert!((afdian.top() - xhs.top() - 34.0).abs() <= 1.0, "Xiaohongshu → Afdian is one 34 px row");
    assert!((upstream.top() - afdian.top() - 68.0).abs() <= 1.0, "one empty row separates the upstream link");
}

#[test]
fn toggling_home_swaps_the_chrome_and_keeps_the_panel_prefs() {
    for theme in ThemeKind::ALL {
        let mut h = app(theme, true, true);
        let panels = h.state().ui.panels.clone();
        assert!(chrome_shown(&h, &format!("{theme:?}, document open, before Home")), "{theme:?}: chrome with a document");
        assert!(options_bar_shown(&h), "{theme:?}: options bar with a document");
        show_home_over_documents(&mut h);
        assert!(!options_bar_shown(&h), "{theme:?}: no options bar on Home");
        assert!(h.query_by_label("New file").is_some(), "{theme:?}: Home content");
        assert!(!chrome_shown(&h, &format!("{theme:?}, on Home")), "{theme:?}: no chrome on Home");
        assert_eq!(h.query_all_by_label("Home").count(), 0, "{theme:?}: no Home button on Home; Esc returns");
        assert!(h.query_by_label("Recent").is_some(), "{theme:?}: the date timeline still has Recent");
        assert_eq!(h.state().ui.panels, panels, "{theme:?}: showing Home leaves the saved panels alone");
        leave_home_with_escape(&mut h);
        assert!(h.query_by_label("New file").is_none(), "{theme:?}: Esc dismisses Home");
        assert!(chrome_shown(&h, &format!("{theme:?}, after Home")), "{theme:?}: chrome back");
        assert!(options_bar_shown(&h), "{theme:?}: options bar back");
        assert_eq!(h.state().ui.panels, panels);
    }
}

#[test]
fn escape_on_an_empty_home_keeps_the_home_screen() {
    let mut h = app(ThemeKind::Pro, false, true);
    assert!(h.query_by_label("New file").is_some(), "Home content");
    leave_home_with_escape(&mut h);
    assert!(h.query_by_label("New file").is_some(), "nothing behind an empty Home");
    assert!(!chrome_shown(&h, "empty Home after Esc"), "still no chrome");
}

#[test]
fn escape_closes_a_home_dialog_before_leaving_home() {
    let mut h = app(ThemeKind::Pro, true, true);
    show_home_over_documents(&mut h);
    h.get_by_label("New file").click();
    h.run_steps(4);
    assert!(!h.state().ui.dialogs.is_empty(), "New file opens its dialog");
    h.key_press(egui::Key::Escape);
    h.run_steps(6);
    assert!(h.state().ui.dialogs.is_empty(), "Esc closes the dialog first");
    assert!(h.query_by_label("New file").is_some(), "Home stays up after closing the dialog");
}

#[test]
fn home_rail_social_links_open_their_urls() {
    use std::sync::{Arc, Mutex};
    let opened: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let rec = opened.clone();
    let services = crate::Services {
        open_url: Some(Box::new(move |url: &str| {
            rec.lock().unwrap().push(url.to_string());
            Ok(())
        })),
        ..Default::default()
    };
    let mut s = photocraft_engine::Session::new();
    s.edit_prefs(|p| p.general.auto_show_home_screen = true);
    let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_max_steps(64).build_eframe(move |cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, ThemeKind::Pro);
        let mut app = PhotocraftApp::new(s, services);
        app.ui.theme = ThemeKind::Pro;
        app
    });
    h.run_steps(6);
    for (label, url) in [
        ("Weibo", "https://weibo.com/u/1729294695"),
        ("Xiaohongshu", "https://www.xiaohongshu.com/user/profile/6205bf6800000000100094e4"),
        ("Afdian", "https://afdian.com/a/deorr"),
        ("photocraft upstream", "https://github.com/storytold/photocraft"),
    ] {
        h.get_by_label(label).click();
        h.run_steps(2);
        assert_eq!(opened.lock().unwrap().last().map(String::as_str), Some(url), "{label}");
    }
    assert!(h.query_by_label("New file").is_some(), "clicking links keeps Home open");
}

#[test]
fn tab_in_full_screen_does_not_bring_the_chrome_back_over_home() {
    let mut h = app(ThemeKind::Pro, true, true);
    show_home_over_documents(&mut h);
    h.state_mut().ui.view.screen_mode = "fullScreen".into();
    h.state_mut().ui.panels.full_screen_chrome = true;
    h.run_steps(6);
    assert!(h.query_by_label("New file").is_some(), "Home content");
    assert!(!chrome_shown(&h, "Tab-revealed chrome on Home"), "no tool strip or dock");
    assert!(!options_bar_shown(&h), "no options bar");
}
