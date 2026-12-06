use super::tabs::{open_on_double_click, paint_dots};
use super::{PhotocraftApp, Rect, Sense};

pub(super) fn start_screen(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let area = ui.available_rect_before_wrap();
    paint_dots(ui, area, app.session.prefs().interface.show_canvas_dots);
    open_on_double_click(app, ui, area);

    // File › Open Recent, newest first (on the web there are no paths to reopen). A folder
    // picked for the calendar replaces that list with the folder's own files.
    let show_recent = app.session.prefs().interface.show_home_recent_files;
    let is_narrow = area.width() < 640.0;
    let pad_x = if is_narrow { 16.0 } else { 36.0 };
    let pad_y = if is_narrow { 24.0 } else { 54.0 };
    let rail_w = 170.0;
    // Grouped by local modification day for the calendar, rebuilt only when the source changes.
    let data = crate::home_recent_calendar::refresh(app);
    let recent_len = data.paths.len().min(HOME_RECENT);
    let source: &[String] = if cfg!(target_arch = "wasm32") || (!show_recent && data.folder.is_none()) {
        &[]
    } else if data.folder.is_some() {
        &data.paths
    } else {
        &data.paths[..recent_len]
    };

    if is_narrow {
        let card_w = (area.width() - 32.0).clamp(0.0, 520.0);
        let card = Rect::from_center_size(area.center(), egui::vec2(card_w, (area.height() - 40.0).max(0.0)));
        ui.scope_builder(egui::UiBuilder::new().max_rect(card), |ui| {
            render_start_actions_row(app, ui, card.width());
            ui.add_space(12.0);
            render_home_toolbar(app, ui, card.width());
            ui.add_space(12.0);
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                render_start_content(app, ui, source, card.width(), data.as_ref());
            });
        });
    } else {
        let rail_rect = Rect::from_min_size(egui::pos2(area.left() + pad_x, area.top() + pad_y), egui::vec2(rail_w, area.height() - pad_y * 2.0));
        let content_x = rail_rect.right() + 36.0;
        let content_rect = Rect::from_min_max(egui::pos2(content_x, area.top() + pad_y), egui::pos2(area.right() - pad_x, area.bottom() - 16.0));

        // 1. Left Navigation Rail
        ui.scope_builder(egui::UiBuilder::new().max_rect(rail_rect), |ui| {
            render_start_rail(app, ui, rail_rect.width(), data.as_ref());
        });

        // 2. Right Content Area: a fixed search/filter toolbar over a scrolling calendar.
        ui.scope_builder(egui::UiBuilder::new().max_rect(content_rect), |ui| {
            render_home_toolbar(app, ui, content_rect.width());
            ui.add_space(14.0);
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                render_start_content(app, ui, source, content_rect.width(), data.as_ref());
            });
        });
    }

    // Long-press preview sits above the whole Home screen, including the narrow layout.
    crate::home_recent_calendar::show_preview(app, ui.ctx());
}

fn render_start_actions_row(app: &mut PhotocraftApp, ui: &mut egui::Ui, avail_w: f32) {
    let t = crate::theme::Tokens::get(ui.ctx());
    let btn_w = ((avail_w - 12.0) / 2.0).clamp(0.0, 150.0);

    ui.horizontal(|ui| {
        // [ New file ]
        let new_label = tl!("New file");
        let (new_rect, new_resp) = ui.allocate_exact_size(egui::vec2(btn_w, 32.0), Sense::click());
        new_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, new_label));
        let new_resp = new_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        let new_bg = if new_resp.hovered() { egui::Color32::from_rgb(41, 131, 245) } else { egui::Color32::from_rgb(26, 115, 232) };
        ui.painter().rect_filled(new_rect, 4.0, new_bg);
        ui.painter().text(new_rect.center(), egui::Align2::CENTER_CENTER, new_label, crate::theme::semibold(13.0), egui::Color32::WHITE);
        if new_resp.clicked() {
            let fields = app.new_document_fields();
            app.ui.open_dialog(crate::state::DialogKind::NewDocument, fields);
        }

        ui.add_space(8.0);

        // [ Open… ]
        let open_label = tl!("Open…");
        let (open_rect, open_resp) = ui.allocate_exact_size(egui::vec2(btn_w, 32.0), Sense::click());
        open_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, open_label));
        let open_resp = open_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        if open_resp.hovered() {
            ui.painter().rect_filled(open_rect, 4.0, t.hover);
        }
        ui.painter().rect_stroke(open_rect, 4.0, egui::Stroke::new(1.0, t.separator), egui::StrokeKind::Inside);
        ui.painter().text(open_rect.center(), egui::Align2::CENTER_CENTER, open_label, crate::theme::semibold(13.0), t.text);
        if open_resp.clicked() {
            let _ = app.open_dialog_file();
        }
    });
}

fn render_start_rail(app: &mut PhotocraftApp, ui: &mut egui::Ui, rail_w: f32, data: &crate::home_recent_calendar::CalendarData) {
    let t = crate::theme::Tokens::get(ui.ctx());

    ui.add_space(8.0);

    // 1. [ New file ] button
    let new_label = tl!("New file");
    let (new_rect, new_resp) = ui.allocate_exact_size(egui::vec2(rail_w.min(130.0), 32.0), Sense::click());
    new_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, new_label));
    let new_resp = new_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let new_bg = if new_resp.hovered() { egui::Color32::from_rgb(41, 131, 245) } else { egui::Color32::from_rgb(26, 115, 232) };
    ui.painter().rect_filled(new_rect, 4.0, new_bg);
    ui.painter().text(new_rect.center(), egui::Align2::CENTER_CENTER, new_label, crate::theme::semibold(13.0), egui::Color32::WHITE);
    if new_resp.clicked() {
        let fields = app.new_document_fields();
        app.ui.open_dialog(crate::state::DialogKind::NewDocument, fields);
    }

    ui.add_space(8.0);

    // 2. [ Open… ] button
    let open_label = tl!("Open…");
    let (open_rect, open_resp) = ui.allocate_exact_size(egui::vec2(rail_w.min(130.0), 30.0), Sense::click());
    open_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, open_label));
    let open_resp = open_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if open_resp.hovered() {
        ui.painter().rect_filled(open_rect, 4.0, t.hover);
    }
    ui.painter().rect_stroke(open_rect, 4.0, egui::Stroke::new(1.0, t.separator), egui::StrokeKind::Inside);
    ui.painter().text(open_rect.center(), egui::Align2::CENTER_CENTER, open_label, crate::theme::semibold(13.0), t.text);
    if open_resp.clicked() {
        let _ = app.open_dialog_file();
    }

    ui.add_space(16.0);

    // Separator line
    let sep_w = 150.0f32.min(rail_w);
    let (sep_rect, _) = ui.allocate_exact_size(egui::vec2(sep_w, 1.0), Sense::hover());
    ui.painter().line_segment([sep_rect.min, egui::pos2(sep_rect.max.x, sep_rect.min.y)], egui::Stroke::new(1.0, t.separator));

    ui.add_space(14.0);

    // 3. "Home" Nav Item (Selected)
    let (home_rect, home_resp) = ui.allocate_exact_size(egui::vec2(rail_w, 32.0), Sense::click());
    home_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tl!("Home")));
    // Home hides the tab strip and options bar, so this entry is the way back to the open
    // documents (with none open there is nothing behind Home).
    if app.session.documents().is_empty() {
        // Nothing to go back to.
    } else if home_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        app.ui.chrome.home = None;
    }
    let active_bar = Rect::from_min_size(egui::pos2(home_rect.left(), home_rect.center().y - 7.0), egui::vec2(1.5, 14.0));
    ui.painter().rect_filled(active_bar, 1.0, t.accent);
    let house_box = Rect::from_center_size(egui::pos2(home_rect.left() + 20.0, home_rect.center().y), egui::vec2(16.0, 16.0));
    crate::icons::paint(ui, house_box, "house", 16.0, t.text);
    ui.painter().text(egui::pos2(home_rect.left() + 34.0, home_rect.center().y), egui::Align2::LEFT_CENTER, tl!("Home"), crate::theme::semibold(13.5), t.text);

    ui.add_space(4.0);

    // 4. "Learn" Nav Item
    let (learn_rect, learn_resp) = ui.allocate_exact_size(egui::vec2(rail_w, 32.0), Sense::click());
    let learn_resp = learn_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    learn_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tl!("Learn")));
    if learn_resp.hovered() {
        ui.painter().rect_filled(learn_rect, 4.0, t.hover);
    }
    let learn_color = if learn_resp.hovered() { t.text } else { t.text_dim };
    let sparkle_box = Rect::from_center_size(egui::pos2(learn_rect.left() + 20.0, learn_rect.center().y), egui::vec2(16.0, 16.0));
    crate::icons::paint(ui, sparkle_box, "sparkles", 16.0, learn_color);
    ui.painter().text(
        egui::pos2(learn_rect.left() + 34.0, learn_rect.center().y),
        egui::Align2::LEFT_CENTER,
        tl!("Learn"),
        crate::theme::semibold(13.5),
        learn_color,
    );
    if learn_resp.clicked() {
        crate::links::open(app, ui.ctx(), crate::links::TUTORIALS);
    }

    // 5. C3's year/month timeline, below the navigation entries and above the community links.
    ui.add_space(16.0);
    let (timeline_sep, _) = ui.allocate_exact_size(egui::vec2(sep_w, 1.0), Sense::hover());
    ui.painter().line_segment([timeline_sep.min, egui::pos2(timeline_sep.max.x, timeline_sep.min.y)], egui::Stroke::new(1.0, t.separator));
    ui.add_space(6.0);
    crate::home_recent_calendar::rail(ui, rail_w, data, &mut app.home_calendar);

    // 6. Bottom pinned community links
    let bottom_h = 100.0;
    let avail_h = ui.available_height();
    let spacer = (avail_h - bottom_h - 20.0).max(16.0);
    ui.add_space(spacer);

    let (b_sep_rect, _) = ui.allocate_exact_size(egui::vec2(sep_w, 1.0), Sense::hover());
    ui.painter().line_segment([b_sep_rect.min, egui::pos2(b_sep_rect.max.x, b_sep_rect.min.y)], egui::Stroke::new(1.0, t.separator));

    ui.add_space(8.0);

    render_rail_link(app, ui, rail_w, tl!("Website"), "link", crate::links::APP_PAGE);
    render_rail_link(app, ui, rail_w, tl!("Discord"), "message-square", crate::links::DISCORD);
    render_rail_link(app, ui, rail_w, tl!("GitHub"), "link-2", crate::links::GITHUB);
}

fn render_rail_link(app: &mut PhotocraftApp, ui: &mut egui::Ui, rail_w: f32, label: &str, icon_name: &str, url: &str) {
    let t = crate::theme::Tokens::get(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(rail_w, 28.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(url);
    if resp.hovered() {
        ui.painter().rect_filled(rect, 4.0, t.hover);
    }
    let color = if resp.hovered() { t.text } else { t.text_dim };
    let icon_box = Rect::from_center_size(egui::pos2(rect.left() + 20.0, rect.center().y), egui::vec2(14.0, 14.0));
    crate::icons::paint(ui, icon_box, icon_name, 14.0, color);
    ui.painter().text(egui::pos2(rect.left() + 34.0, rect.center().y), egui::Align2::LEFT_CENTER, label, crate::theme::medium(12.0), color);
    if resp.clicked() {
        crate::links::open(app, ui.ctx(), url);
    }
}

fn render_start_content(app: &mut PhotocraftApp, ui: &mut egui::Ui, recent: &[String], content_w: f32, data: &crate::home_recent_calendar::CalendarData) {
    // The search, format filter and directory picker live in the fixed toolbar above; content
    // starts directly with the recent row and the continuous month feed.
    if recent.is_empty() && data.folder.is_none() {
        render_first_run_content(app, ui, content_w);
    } else {
        crate::home_recent_ui::show_home_recent(app, ui, recent, content_w, data);
    }

    ui.add_space(24.0);
}

/// Home toolbar: title/date/format search, format filter, and the directory that feeds the
/// calendar. It stays pinned while the month feed scrolls underneath.
fn render_home_toolbar(app: &mut PhotocraftApp, ui: &mut egui::Ui, width: f32) {
    let folder_w = (width * 0.28).clamp(120.0, 160.0);
    let format_w = (width * 0.20).clamp(88.0, 120.0);
    let gap = 8.0;
    let search_w = (width - folder_w - format_w - gap * 2.0).clamp(120.0, 560.0);
    let spacer = (width - search_w - folder_w - format_w - gap * 2.0).max(0.0);

    ui.horizontal(|ui| {
        render_home_search(app, ui, search_w);
        if spacer > 0.0 {
            ui.add_space(spacer);
        }
        ui.add_space(gap);
        render_format_filter(app, ui, format_w);
        ui.add_space(gap);
        crate::home_recent_calendar::folder_source(app, ui, folder_w);
    });
}

fn render_home_search(app: &mut PhotocraftApp, ui: &mut egui::Ui, width: f32) {
    let t = crate::theme::Tokens::get(ui.ctx());
    let (rect, field_resp) = ui.allocate_exact_size(egui::vec2(width, 30.0), Sense::click());
    let hovered = field_resp.hovered();
    ui.painter().rect_filled(rect, 4.0, if hovered { t.hover } else { t.field });
    ui.painter().rect_stroke(rect, 4.0, egui::Stroke::new(1.0, t.field_border), egui::StrokeKind::Inside);

    let icon_box = Rect::from_center_size(egui::pos2(rect.left() + 17.0, rect.center().y), egui::vec2(16.0, 16.0));
    crate::icons::paint(ui, icon_box, "search", 14.0, t.text_dim);

    let has_query = !app.home_calendar.query.is_empty();
    let clear_w = if has_query { 24.0 } else { 8.0 };
    let text_rect = Rect::from_min_max(egui::pos2(rect.left() + 32.0, rect.top() + 4.0), egui::pos2(rect.right() - clear_w, rect.bottom() - 4.0));
    let mut text_ui = ui.new_child(egui::UiBuilder::new().max_rect(text_rect));
    let text_resp = text_ui.add(
        egui::TextEdit::singleline(&mut app.home_calendar.query)
            .frame(egui::Frame::NONE)
            .desired_width(text_rect.width().max(40.0))
            .hint_text(tl!("Search title, date or format"))
            .font(egui::FontId::proportional(12.5))
            .text_color(t.text),
    );
    if field_resp.clicked() {
        text_resp.request_focus();
    }

    if has_query {
        let clear_rect = Rect::from_center_size(egui::pos2(rect.right() - 15.0, rect.center().y), egui::vec2(20.0, 20.0));
        let clear_resp = ui.interact(clear_rect, field_resp.id.with("clear_home_search"), Sense::click());
        let color = crate::icons::button_chrome(ui, clear_rect, false, clear_resp.hovered());
        crate::icons::paint(ui, clear_rect, "x", 11.0, color);
        if clear_resp.clicked() {
            app.home_calendar.query.clear();
            text_resp.request_focus();
        }
    }
}

fn render_format_filter(app: &mut PhotocraftApp, ui: &mut egui::Ui, width: f32) {
    let selected = app.home_calendar.format.clone();
    let label = selected.clone().unwrap_or_else(|| tl!("All formats").to_owned());
    egui::ComboBox::from_id_salt("home_format_filter").width(width).selected_text(label).show_ui(ui, |ui| {
        ui.set_min_width(width.max(120.0));
        if ui.selectable_label(selected.is_none(), tl!("All formats")).clicked() {
            app.home_calendar.format = None;
            ui.close();
        }
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            for (name, extensions) in crate::home_recent_ui::supported_formats() {
                let is_selected = selected.as_deref().is_some_and(|value| value.eq_ignore_ascii_case(name));
                if ui.selectable_label(is_selected, format!("{name}   ·   {extensions}")).clicked() {
                    app.home_calendar.format = Some(name.to_owned());
                    ui.close();
                }
            }
        });
    });
}

fn render_first_run_content(app: &mut PhotocraftApp, ui: &mut egui::Ui, content_w: f32) {
    let t = crate::theme::Tokens::get(ui.ctx());

    let drop_w = 540.0f32.min(content_w - 24.0);
    let drop_h = 200.0;

    // Center vertically in available content area
    let avail_h = ui.available_height();
    let top_space = ((avail_h - drop_h) / 2.0 - 50.0).max(40.0);
    ui.add_space(top_space);

    // Center horizontally across content_w
    let pad_x = ((content_w - drop_w) / 2.0).max(0.0);
    ui.horizontal(|ui| {
        ui.add_space(pad_x);

        let (drop_r, drop_resp) = ui.allocate_exact_size(egui::vec2(drop_w, drop_h), Sense::click());
        let drop_resp = drop_resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tl!("Open…"));
        let is_hov = drop_resp.hovered();

        let border_color = if is_hov { t.text_dim } else { t.separator };
        let bg_color = if is_hov { t.hover } else { egui::Color32::TRANSPARENT };
        ui.painter().rect_filled(drop_r, 8.0, bg_color);
        ui.painter().rect_stroke(drop_r, 8.0, egui::Stroke::new(1.0, border_color), egui::StrokeKind::Inside);

        // Centered icon & message
        let icon_box = Rect::from_center_size(egui::pos2(drop_r.center().x, drop_r.center().y - 18.0), egui::vec2(40.0, 40.0));
        crate::icons::paint(ui, icon_box, "image", 34.0, if is_hov { t.text } else { t.text_dim });

        let drop_msg = start_screen_drop_hint(app);
        ui.painter().text(
            egui::pos2(drop_r.center().x, drop_r.center().y + 20.0),
            egui::Align2::CENTER_CENTER,
            drop_msg,
            crate::theme::medium(14.0),
            if is_hov { t.text } else { t.text_faint },
        );

        if drop_resp.clicked() {
            let _ = app.open_dialog_file();
        }
    });
}

/// Hint displayed on the start screen for opening files.
pub(crate) fn start_screen_drop_hint(_app: &PhotocraftApp) -> std::borrow::Cow<'static, str> {
    tl!("Drop an image or PSD anywhere to open it.").into()
}

/// Recent files listed on the Home screen.
const HOME_RECENT: usize = 11;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_toolbar_exposes_search_format_and_directory_without_a_view_toggle() {
        use egui_kittest::kittest::Queryable;
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.push_recent("/tmp/photocraft-home-toolbar/示例作品.png");

        let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1100.0, 760.0)).build_ui_state(
            |ui, (app, ready): &mut (PhotocraftApp, bool)| {
                if *ready {
                    start_screen(app, ui);
                }
            },
            (app, false),
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
        h.state_mut().1 = true;
        h.run_steps(3);

        assert!(h.query_by_label("Choose directory").is_some(), "the directory picker sits in the toolbar");
        assert!(h.query_by_label("Calendar view").is_none(), "the grid/list toggle is gone");
        assert!(h.query_by_label("List view").is_none(), "the grid/list toggle is gone");
    }

    #[test]
    #[ignore = "writes a screenshot for visual inspection"]
    fn render_home_toolbar_for_visual_inspection() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.push_recent("/tmp/photocraft-home-toolbar/晨雾中的山脊.png");
        app.push_recent("/tmp/photocraft-home-toolbar/潮汐线稿.tif");

        let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1280.0, 820.0)).build_ui_state(
            |ui, (app, ready): &mut (PhotocraftApp, bool)| {
                if *ready {
                    start_screen(app, ui);
                }
            },
            (app, false),
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
        h.state_mut().1 = true;
        h.run_steps(8);
        let image = h.render().expect("render Home");
        let out = std::env::temp_dir().join("photocraft-home-toolbar-visual.png");
        image.save(&out).expect("save the Home screenshot");
        eprintln!("home screenshot: {}", out.display());
    }
}
