use super::{PhotocraftApp, Tokens, vec2, widgets};

// ----------------------------------------------------------------------------- status bar

/// The status bar's height and the height of the controls in it (zoom field, Fit), which leaves
/// them an even margin above and below inside the bar (#2823).
pub fn status_bar_heights(t: &Tokens) -> (f32, f32) {
    if t.pro { (24.0, 18.0) } else { (30.0, 22.0) }
}

/// The view controls floating over the bottom-end corner of the canvas, as Photoshop's document
/// window has them: Fit, job progress, the render path, and error messages. The information group
/// at the reading start is gone (its zoom moved to the title bar). It reserves no layout space,
/// sits just above the canvas's scrollbars, and keeps a see-through chrome so the document shows
/// behind it.
pub fn status_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let ctx = ui.ctx().clone();
    // The canvas panel's rect: the bar floats over it and takes nothing from it.
    let rect = ui.max_rect();
    let (height, control_h) = status_bar_heights(&t);
    let margin = ((height - control_h) / 2.0) as i8;
    // Just above the canvas's scrollbars, with the air the document window leaves them.
    let bottom = rect.bottom() - 6.0 - if app.ui.view.shows_scrollbars() { crate::scrollbars::THICKNESS } else { 0.0 };
    let rtl = crate::direction::is_rtl();
    let frame = egui::Frame::NONE.fill(t.chrome.gamma_multiply(0.78)).corner_radius(t.radius_sm).inner_margin(egui::Margin::symmetric(6, margin));
    let width = (rect.width() - 20.0).max(1.0);
    // Only what the bar would actually draw brings it up: an open document alone is not content,
    // and an empty frame in the corner reads as a stray grey chip over the canvas (owner's note).
    // Fit is the one action here that is not a message, and only Studio has it.
    let has_actions = (!t.pro && app.session.active().is_some())
        || app.session.has_jobs()
        || app.session.active().is_some_and(|st| app.redraws.contains_key(&st.doc.id))
        || crate::chrome_ui::render_path_label(app).is_some()
        // A normal status line ("opened …") is no longer shown: the owner removed the bottom
        // information bar. Errors still surface here rather than vanishing silently.
        || (app.ui.status_error && !app.ui.status.is_empty());
    // Separate areas leave the space between the readout and controls available to the canvas.
    if has_actions {
        egui::Area::new(egui::Id::new("status_bar_actions"))
            .layout(crate::direction::trailing())
            .order(egui::Order::Foreground)
            .pivot(if rtl { egui::Align2::LEFT_BOTTOM } else { egui::Align2::RIGHT_BOTTOM })
            .fixed_pos(egui::pos2(if rtl { rect.left() + 10.0 } else { rect.right() - 10.0 }, bottom))
            .default_size(vec2(0.0, height))
            .movable(false)
            .enabled(ui.is_enabled())
            .show(&ctx, |ui| {
                ui.set_max_width(width);
                frame.show(ui, |ui| {
                    ui.with_layout(crate::direction::trailing(), |ui| {
                        ui.set_min_height(control_h);
                        if !t.pro
                            && app.session.active().is_some()
                            && widgets::compact_button(ui, tl!("Fit"), control_h).clicked()
                            && let Some(i) = app.session.active_index()
                        {
                            if let Some(view) = app.command_view_mut(i) {
                                view.fit_pending = true;
                            }
                        }
                        // Background job progress with Cancel (#210).
                        if app.session.has_jobs() {
                            ui.add_space(6.0);
                            crate::jobs_ui::status_progress(app, ui);
                        }
                        crate::background_redraw::status(app, ui);
                        crate::chrome_ui::render_path_status(app, ui);
                        if app.ui.status_error && !app.ui.status.is_empty() {
                            crate::chrome_ui::status_message_label(app, ui, &t);
                        }
                    });
                });
            });
    }
}
