//! Fill ink type for Paint Bucket, Enclose & Fill and Lasso Fill: a click popup that switches
//! between a solid colour (单色/纯色) and a halftone screen (网点).
//!
//! In halftone mode the popup lists every brush preset whose Halftone section is enabled; the
//! fill reads only that brush's halftone parameters (no brush size, tip, opacity, texture…), and
//! ignores the halftone Strength — the fill prints the full screen, with the tool's own Opacity
//! acting as the screen tone (dot size), exactly like a halftone brush's opacity.

use egui::{Color32, Rect, Sense, Stroke, StrokeKind, Ui, vec2};

use crate::PhotocraftApp;
use crate::state::Tool;
use crate::theme::Tokens;
use photocraft_paint::Halftone;

/// ToolOptions fill ink values: `"solid"` or `"halftone"`.
pub(crate) const SOLID: &str = "solid";
pub(crate) const HALFTONE: &str = "halftone";
/// Selection key for the live current brush when it is not one of the saved presets.
const CURRENT_KEY: &str = "\u{0}current-brush";

fn mode_get(o: &crate::state::ToolOptions, tool: Tool) -> &str {
    match tool {
        Tool::PaintBucket => &o.bucket_fill_ink,
        Tool::EncloseFill => &o.enclose_fill_ink,
        Tool::LassoFill => &o.lasso_fill_ink,
        _ => SOLID,
    }
}

fn mode_mut(o: &mut crate::state::ToolOptions, tool: Tool) -> Option<&mut String> {
    match tool {
        Tool::PaintBucket => Some(&mut o.bucket_fill_ink),
        Tool::EncloseFill => Some(&mut o.enclose_fill_ink),
        Tool::LassoFill => Some(&mut o.lasso_fill_ink),
        _ => None,
    }
}

fn preset_get(o: &crate::state::ToolOptions, tool: Tool) -> &str {
    match tool {
        Tool::PaintBucket => &o.bucket_halftone,
        Tool::EncloseFill => &o.enclose_halftone,
        Tool::LassoFill => &o.lasso_halftone,
        _ => "",
    }
}

fn preset_mut(o: &mut crate::state::ToolOptions, tool: Tool) -> Option<&mut String> {
    match tool {
        Tool::PaintBucket => Some(&mut o.bucket_halftone),
        Tool::EncloseFill => Some(&mut o.enclose_halftone),
        Tool::LassoFill => Some(&mut o.lasso_halftone),
        _ => None,
    }
}

/// A brush available to a halftone fill: its Halftone settings are all the fill reads.
struct Choice {
    key: String,
    label: String,
}

/// Halftone settings of brush preset `key` (or the live current brush), only when enabled.
fn halftone_for(app: &PhotocraftApp, key: &str) -> Option<Halftone> {
    let tools = &app.session.tools;
    let live = tools.brush.halftone.enabled;
    if let Some(p) = tools.presets.iter().find(|p| p.name == key) {
        let h = if live && tools.current_preset.as_deref() == Some(key) { &tools.brush.halftone } else { &p.brush.halftone };
        return h.enabled.then(|| h.clone());
    }
    if live && (key == CURRENT_KEY || tools.current_preset.as_deref() == Some(key)) {
        return Some(tools.brush.halftone.clone());
    }
    None
}

/// Every brush with Halftone enabled: the saved presets, plus the live current brush if it is not
/// saved (or its unsaved edits turned Halftone on).
fn halftone_choices(app: &PhotocraftApp) -> Vec<Choice> {
    let tools = &app.session.tools;
    let mut out: Vec<Choice> = Vec::new();
    for p in &tools.presets {
        let live = tools.brush.halftone.enabled && tools.current_preset.as_deref() == Some(p.name.as_str());
        let h = if live { &tools.brush.halftone } else { &p.brush.halftone };
        if !h.enabled || out.iter().any(|c| c.key == p.name) {
            continue;
        }
        out.push(Choice { key: p.name.clone(), label: p.name.clone() });
    }
    if tools.brush.halftone.enabled {
        let (key, label) = match &tools.current_preset {
            Some(name) => (name.clone(), name.clone()),
            None => (CURRENT_KEY.to_string(), tl!("Current Brush").to_string()),
        };
        if !out.iter().any(|c| c.key == key) {
            out.insert(0, Choice { key, label });
        }
    }
    out
}

/// The `halftone` command parameter for `tool`, if the fill is in halftone mode and a halftone
/// brush is chosen. `None` gives the ordinary solid fill.
pub(crate) fn halftone_param(app: &PhotocraftApp, tool: Tool) -> Option<serde_json::Value> {
    if mode_get(&app.ui.tool_options, tool) != HALFTONE {
        return None;
    }
    let h = halftone_for(app, preset_get(&app.ui.tool_options, tool))?;
    serde_json::to_value(&h).ok()
}

/// The options-bar button for `tool`: a click popup showing the current fill type (纯色 + colour
/// swatch, or 网点 + selected brush) and switching between 纯色 and 网点, listing every
/// halftone-enabled brush in 网点 mode. Returns true when the options changed.
pub(crate) fn button(app: &mut PhotocraftApp, ui: &mut Ui, tool: Tool) -> bool {
    let t = Tokens::get(ui.ctx());
    let fg = app.session.tools.foreground;
    let swatch = Color32::from_rgba_unmultiplied(
        (fg[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (fg[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (fg[2].clamp(0.0, 1.0) * 255.0).round() as u8,
        (fg[3].clamp(0.0, 1.0) * 255.0).round() as u8,
    );
    let halftone_mode = mode_get(&app.ui.tool_options, tool) == HALFTONE;
    let choices = if halftone_mode { halftone_choices(app) } else { Vec::new() };
    let selected_key = preset_get(&app.ui.tool_options, tool).to_string();
    let selected_label = choices.iter().find(|c| c.key == selected_key).map(|c| c.label.clone());

    const WIDTH: f32 = 148.0;
    let height = ui.spacing().interact_size.y.max(24.0);
    let id = ui.make_persistent_id(("fill-ink", tool.label()));
    let (rect, _) = ui.allocate_exact_size(vec2(WIDTH, height), Sense::hover());
    let response = ui.interact(rect, id, Sense::click());
    let popup = egui::Popup::menu(&response).id(id.with("popup")).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    let open = popup.is_open();
    let visuals = if open { &ui.visuals().widgets.open } else { ui.style().interact(&response) };
    let ink = visuals.text_color();
    ui.painter().rect(rect, t.radius_sm, visuals.weak_bg_fill, visuals.bg_stroke, StrokeKind::Inside);
    ui.painter().rect_stroke(rect, t.radius_sm, Stroke::new(1.0, t.field_border), StrokeKind::Inside);

    // Chevron at the right edge.
    let icon_size = vec2(10.0, 10.0);
    let chevron_rect = Rect::from_center_size(egui::pos2(rect.right() - 12.0, rect.center().y), icon_size);
    crate::icons::paint(ui, chevron_rect, "chevron-down", 10.0, ink.gamma_multiply(0.8));

    // Left: the mode label, then either the current colour swatch (solid) or the halftone brush.
    let font = egui::TextStyle::Button.resolve(ui.style());
    let left = rect.left() + 9.0;
    let toggles_width = rect.right() - 22.0;
    let mut x = left;
    let label = if halftone_mode { tl!("Halftone") } else { tl!("Solid Color") };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font.clone(), ink);
    let label_w = galley.size().x;
    ui.painter().galley(egui::pos2(x, rect.center().y - galley.size().y / 2.0), galley, ink);
    x += label_w + 7.0;
    if halftone_mode {
        let name = selected_label.clone().unwrap_or_else(|| "—".to_string());
        let room = (toggles_width - x).max(0.0);
        if room > 4.0 {
            let g = egui::WidgetText::from(name).into_galley(ui, Some(egui::TextWrapMode::Truncate), room, egui::TextStyle::Button);
            ui.painter().galley(egui::pos2(x, rect.center().y - g.size().y / 2.0), g, t.text_dim);
        }
    } else {
        let sw = Rect::from_min_size(egui::pos2(x, rect.center().y - 7.0), vec2(24.0, 14.0));
        ui.painter().rect_filled(sw, 2.0, Color32::from_gray(250));
        ui.painter().rect_filled(sw.shrink(1.0), 1.5, swatch);
        ui.painter().rect_stroke(sw, 2.0, Stroke::new(1.0, t.field_border), StrokeKind::Inside);
    }
    let spoken = if halftone_mode {
        format!("{}: {} {}", tl!("Fill Type"), tl!("Halftone"), selected_label.as_deref().unwrap_or("—"))
    } else {
        format!("{}: {}", tl!("Fill Type"), tl!("Solid Color"))
    };
    response.widget_info(|| {
        let mut info = egui::WidgetInfo::new(egui::Role::ComboBox);
        info.current_text_value = Some(spoken.clone());
        info
    });

    let mut changed = false;
    popup.show(|ui| {
        ui.set_min_width(220.0);
        let mut mode = mode_get(&app.ui.tool_options, tool).to_string();
        if ui.selectable_label(mode != HALFTONE, tl!("Solid Color")).clicked() {
            if let Some(m) = mode_mut(&mut app.ui.tool_options, tool) {
                *m = SOLID.to_string();
                changed = true;
                mode = SOLID.to_string();
            }
        }
        if ui.selectable_label(mode == HALFTONE, tl!("Halftone")).clicked() {
            if let Some(m) = mode_mut(&mut app.ui.tool_options, tool) {
                *m = HALFTONE.to_string();
                changed = true;
                mode = HALFTONE.to_string();
            }
            // Pick the first halftone brush when the stored one is missing, so 网点 works at once.
            let current = preset_get(&app.ui.tool_options, tool).to_string();
            let available = halftone_choices(app);
            if !available.iter().any(|c| c.key == current) {
                let first = available.first().map(|c| c.key.clone()).unwrap_or_default();
                if let Some(p) = preset_mut(&mut app.ui.tool_options, tool) {
                    *p = first;
                }
            }
        }
        if mode == HALFTONE {
            ui.separator();
            ui.label(egui::RichText::new(tl!("Halftone Brushes")).color(t.text_dim));
            if choices.is_empty() {
                ui.label(egui::RichText::new(tl!("No brushes have Halftone enabled")).color(t.text_faint));
            } else {
                let chosen = preset_get(&app.ui.tool_options, tool).to_string();
                let mut picked: Option<String> = None;
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    for c in &choices {
                        if ui.selectable_label(c.key == chosen, &c.label).clicked() {
                            picked = Some(c.key.clone());
                        }
                    }
                });
                if let Some(key) = picked {
                    if let Some(p) = preset_mut(&mut app.ui.tool_options, tool) {
                        *p = key;
                    }
                    changed = true;
                    ui.close();
                }
            }
        }
    });
    response.on_hover_text(tl!("Fill Type"));
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};
    use serde_json::json;

    fn app(tool: Tool) -> PhotocraftApp {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 64, "height": 64})).unwrap();
        app.ui.tool = tool;
        let mut enabled = 0;
        for p in &mut app.session.tools.presets {
            if !p.name.is_empty() && enabled < 2 {
                p.brush.halftone.enabled = true;
                p.brush.halftone.size = 8.0 + enabled as f32;
                enabled += 1;
            }
        }
        assert_eq!(enabled, 2, "built-in presets exist to enable Halftone on");
        app
    }

    fn bar(app: PhotocraftApp) -> Harness<'static, PhotocraftApp> {
        let mut h = Harness::builder().with_size(egui::vec2(1600.0, 800.0)).build_ui_state(|ui, app| crate::panels::options_bar(app, ui), app);
        PhotocraftApp::setup_context(&h.ctx, Default::default());
        h.run_steps(4);
        h
    }

    fn ink_combo<'a>(h: &'a Harness<'_, PhotocraftApp>) -> egui_kittest::Node<'a> {
        h.query_all_by_role(Role::ComboBox)
            .find(|n| n.accesskit_node().value().is_some_and(|v| v.starts_with("Fill Type")))
            .expect("the fill type popup button")
    }

    fn mode_of(app: &PhotocraftApp, tool: Tool) -> &str {
        mode_get(&app.ui.tool_options, tool)
    }

    #[test]
    fn popup_switches_solid_and_halftone_for_bucket_enclose_and_lasso() {
        for tool in [Tool::PaintBucket, Tool::EncloseFill, Tool::LassoFill] {
            let a = app(tool);
            let (first, second) = {
                let mut names = a.session.tools.presets.iter().filter(|p| p.brush.halftone.enabled).map(|p| p.name.clone());
                (names.next().unwrap(), names.next().unwrap())
            };
            let other = a.session.tools.presets.iter().find(|p| !p.brush.halftone.enabled).map(|p| p.name.clone());
            let mut h = bar(a);
            assert_eq!(mode_of(h.state(), tool), SOLID);
            assert_eq!(ink_combo(&h).accesskit_node().value().as_deref(), Some("Fill Type: Solid Color"));
            assert!(halftone_param(h.state(), tool).is_none());

            ink_combo(&h).click();
            h.run_steps(3);
            h.get_by_label("Halftone").click();
            h.run_steps(3);
            assert_eq!(mode_of(h.state(), tool), HALFTONE);
            assert_eq!(preset_get(&h.state().ui.tool_options, tool), first, "switching to 网点 picks the first halftone brush");
            let param = halftone_param(h.state(), tool).expect("halftone command parameter");
            assert_eq!(param["enabled"], json!(true));
            assert_eq!(param["size"], json!(8.0), "only the halftone object is sent");

            // Only brushes whose Halftone section is on are listed.
            assert!(h.query_by_label(&first).is_some() && h.query_by_label(&second).is_some());
            if let Some(other) = other {
                assert!(h.query_by_label(&other).is_none(), "a brush without a halftone screen is not offered");
            }
            h.get_by_label(&second).click();
            h.run_steps(3);
            assert_eq!(preset_get(&h.state().ui.tool_options, tool), second);
            assert_eq!(halftone_param(h.state(), tool).unwrap()["size"], json!(9.0));

            ink_combo(&h).click();
            h.run_steps(3);
            h.get_by_label("Solid Color").click();
            h.run_steps(3);
            assert_eq!(mode_of(h.state(), tool), SOLID);
            assert!(halftone_param(h.state(), tool).is_none());
        }
    }

    #[test]
    fn halftone_mode_forces_the_screen_strength_off_but_sends_the_other_halftone_settings() {
        let mut a = app(Tool::PaintBucket);
        let p = &mut a.session.tools.presets[0];
        p.brush.halftone.enabled = true;
        p.brush.halftone.strength = 12.0;
        p.brush.halftone.shape = photocraft_paint::HalftoneShape::Diamond;
        p.brush.halftone.density = 70.0;
        let name = p.name.clone();
        a.ui.tool_options.bucket_fill_ink = HALFTONE.to_string();
        a.ui.tool_options.bucket_halftone = name;
        let v = halftone_param(&a, Tool::PaintBucket).unwrap();
        assert_eq!(v["shape"], json!("diamond"));
        assert_eq!(v["density"], json!(70.0));
        assert!(v.get("size").is_some() && v.get("angle").is_some(), "the screen geometry is sent");
        assert!(v.get("opacity").is_none() && v.get("tip").is_none() && v.get("texture").is_none(), "no non-halftone brush parameter is sent");
        // The engine drops Strength itself: the fill prints the full screen.
        let mut s = photocraft_engine::Session::new();
        s.execute("file.new", json!({"width": 48, "height": 48, "background": "transparent"})).unwrap();
        s.execute("paint.bucket", json!({"x": 24, "y": 24, "color": "#ff0000", "opacity": 50, "antiAlias": false, "tolerance": 0, "halftone": v})).unwrap();
        let st = s.active().unwrap();
        let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
        let (mut lo, mut hi) = (1.0_f32, 0.0_f32);
        for y in 4..44 {
            for x in 4..44 {
                let a = surf.rgba(x, y)[3];
                lo = lo.min(a);
                hi = hi.max(a);
            }
        }
        assert!(lo < 0.05 && hi > 0.9, "Strength 12% is ignored by the fill: {lo}..{hi}");
    }
}
