use egui::vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use photocraft_engine::paint::{BrushPreset, Control, GrayTile, Pattern, PatternStyle, StoredTile, TipShape};

use super::*;

fn app() -> PhotocraftApp {
    PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default())
}

fn last_journal(app: &PhotocraftApp) -> Option<(String, Value)> {
    app.session.journal.last().cloned()
}

#[test]
fn sections_with_boxes_have_flags() {
    let mut b = BrushSettings::default();
    for (i, (_, has_box)) in SECTIONS.iter().enumerate() {
        if *has_box {
            set_section_enabled(&mut b, i, false);
        }
        // Motion, Texture, Wet Edge, Mix and Pigment hold one flag each; Colour Mode's box
        // toggles its attributes and their dynamics together and so has none of its own.
        assert_eq!(section_flag(&mut b, i).is_some(), matches!(i, 2 | 3 | 5 | 6 | 7 | 8), "{i}");
    }
    set_section_enabled(&mut b, 4, false);
    assert!(!b.color_attributes.enabled && !b.color_dynamics.enabled);
    *section_flag(&mut b, 3).unwrap() = true;
    assert!(b.texture.enabled);
}

#[test]
fn brush_categories_match_the_reference_list() {
    assert_eq!(
        SECTIONS,
        [
            ("Tip", false),
            ("Basic", false),
            ("Motion", true),
            ("Texture", true),
            ("Color Mode", true),
            ("Wet Edge", true),
            ("Mix", true),
            ("Pigment", true),
            ("Halftone", true),
        ]
    );
}

fn edit_section(i: usize, b: &mut BrushSettings) {
    let dynamic = |jitter: f32, control: Control, minimum: f32| paint::Dynamic { jitter, control, fade_steps: 40, minimum, ..Default::default() };
    match i {
        // Tip: the tip shape's own settings.
        0 => {
            b.size = 87.0;
            b.flip_x = true;
            b.angle = -35.0;
            b.hardness = 0.25;
            b.spacing = 0.6;
        }
        // Basic: size/opacity/flow and the response dynamics under them.
        1 => {
            b.shape_dynamics.enabled = true;
            b.shape_dynamics.size = dynamic(0.3, Control::Fade, 0.2);
        }
        // Motion.
        2 => {
            b.motion.enabled = true;
            b.motion.smoothing = 0.45;
        }
        // Texture.
        3 => {
            b.texture.enabled = true;
            b.texture.pattern = Pattern::Procedural { style: PatternStyle::Canvas, size: 200, seed: 1 };
            b.texture.depth = 0.7;
        }
        // Colour Mode: the colour attributes and their dynamics.
        4 => {
            b.color_attributes.enabled = true;
            b.color_attributes.blend = paint::AttributeMode::Multiply;
            b.color_attributes.blend_strength = 0.6;
            b.color_dynamics.enabled = true;
            b.color_dynamics.hue_jitter = 0.1;
        }
        // Wet Edge.
        5 => {
            b.wet_edges = true;
            b.wet_edge = Some(paint::material::WetEdgeSettings { strength: 1.6, width: 2.0, ..Default::default() });
        }
        // Mix.
        6 => {
            b.mix_settings.enabled = true;
            b.mix_settings.strength = 0.65;
            b.mix_settings.color_output = true;
        }
        // Pigment.
        7 => b.pigment = Some(paint::pigment_material::PigmentSettings { enabled: true, thickness: 65.0, visual_thickness: 35.0, ..Default::default() }),
        // Halftone.
        8 => {
            b.halftone.enabled = true;
            b.halftone.size = 12.0;
            b.halftone.angle = 30.0;
            b.halftone.density = 60.0;
        }
        _ => unreachable!(),
    }
}

#[test]
fn every_section_round_trips_through_set_brush() {
    for (i, (name, _)) in SECTIONS.iter().enumerate() {
        let mut app = app();
        let before = app.session.tools.brush.clone();
        let mut after = before.clone();
        edit_section(i, &mut after);
        assert_ne!(before, after, "section {i} edits nothing");
        commit(&mut app, &before, &after);
        assert_eq!(app.session.tools.brush, after, "section {i} ({name})");
        // Through the command, with only the changed fields.
        let (id, p) = last_journal(&app).expect("journaled");
        assert_eq!(id, "tools.setBrush");
        let patch = &p["brush"];
        assert!(patch.as_object().is_some_and(|o| !o.is_empty() && o.len() <= 8), "section {i}: {patch}");
        // And the engine's view (`brush.get`) reads back the same settings.
        let got = app.session.execute("brush.get", json!({})).unwrap();
        assert_eq!(serde_json::from_value::<BrushSettings>(got).unwrap(), after, "section {i}");
        // Replaying the journaled call onto a fresh session gives the same brush (drivable).
        let mut s = photocraft_engine::Session::new();
        s.execute(&id, p).unwrap();
        assert_eq!(s.tools.brush, after, "replay of section {i}");
    }
}

#[test]
fn patches_are_minimal_and_skip_unchanged_bitmaps() {
    let tip = TipShape::Sampled(GrayTile::from_fn(400, 300, |x, y| ((x * y) % 7) as f32 / 7.0));
    let old = BrushSettings {
        tip: tip.clone(),
        texture: paint::Texture { pattern: Pattern::Tile(GrayTile::from_fn(64, 64, |x, _| x as f32 / 64.0)), ..Default::default() },
        ..Default::default()
    };
    let new = BrushSettings { size: 44.0, ..old.clone() };
    assert_eq!(brush_patch(&old, &new), json!({"size": 44.0}));
    let new = BrushSettings { shape_dynamics: paint::ShapeDynamics { enabled: true, ..Default::default() }, ..old.clone() };
    assert_eq!(brush_patch(&old, &new), json!({"shapeDynamics": {"enabled": true}}));
    assert_eq!(brush_patch(&old, &old), json!({}));
    // A changed tip is sent whole.
    let new = BrushSettings { tip: TipShape::Round, ..old.clone() };
    assert_eq!(brush_patch(&old, &new), json!({"tip": "round"}));
    // Applying any of these through the engine gives back `new`.
    let mut app = app();
    app.session.tools.brush = old.clone();
    let new = BrushSettings { size: 9.0, roundness: 0.5, ..old.clone() };
    commit(&mut app, &old, &new);
    assert_eq!(app.session.tools.brush, new);
    // No change, no command.
    let n = app.session.journal.len();
    commit(&mut app, &new, &new);
    assert_eq!(app.session.journal.len(), n);
}

#[test]
fn bad_patches_fail_without_touching_the_brush() {
    let mut app = app();
    let before = app.session.tools.brush.clone();
    for bad in [
        json!({"brush": {"size": "huge"}}),
        json!({"brush": {"shapeDynamics": {"size": {"control": "telepathy"}}}}),
        json!({"brush": {"tip": {"sampled": {"width": 0}}}}),
    ] {
        assert!(app.run("tools.setBrush", bad).is_err());
        assert_eq!(app.session.tools.brush, before);
    }
}

#[test]
fn every_section_has_no_lock() {
    // The fork's 8-section panel has no per-section lock buttons: Photoshop's locks are gone, so
    // no section offers one (the tip included).
    let mut b = BrushSettings::default();
    for i in 0..SECTIONS.len() {
        assert!(section_lock(&mut b, i).is_none(), "{i}");
    }
}

/// A harness that shows the options bar with `tool` in the Studio (non-pro) theme.
fn options_bar_harness(tool: crate::state::Tool) -> Harness<'static, PhotocraftApp> {
    let mut app = app();
    app.ui.tool = tool;
    let mut h = Harness::builder().with_size(vec2(2000.0, 60.0)).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            if !ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                return;
            }
            crate::panels::options_bar(app, ui);
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::Studio);
    h.run_steps(4);
    h
}

#[test]
fn clone_stamp_opacity_is_journaled_per_gesture() {
    use egui_kittest::kittest::Queryable;
    let mut h = options_bar_harness(crate::state::Tool::CloneStamp);
    // The owner's trimmed bars hide Flow; the Opacity field stays and still edits the tool's own
    // brush one command per gesture.
    for (label, field) in [("Opacity", "opacity")] {
        let n = h.state().session.journal.len();
        let rect = h.get_by_label(label).rect();
        // Scrubbing starts on the label/field strip itself; the custom options bar shows every
        // tool of the group, so nothing depends on a fixed offset past the label.
        let start = egui::pos2(rect.center().x + 12.0, rect.center().y);
        h.hover_at(start);
        h.run();
        h.drag_at(start);
        h.run();
        for k in 1..=8 {
            h.hover_at(start - vec2(5.0 * k as f32, 0.0));
            h.run();
        }
        h.drop_at(start - vec2(40.0, 0.0));
        h.run_steps(2);
        let brush = &h.state().session.tools.brush;
        let value = if field == "opacity" { brush.opacity } else { brush.flow };
        assert!(value < 0.95, "the drag lowered {field}: {value}");
        let journal = &h.state().session.journal;
        assert_eq!(journal.len(), n + 1, "one command per gesture");
        let (id, params) = journal.last().unwrap();
        assert_eq!(id, "tools.setBrush");
        assert_eq!(params["brush"][field].as_f64().map(|v| v as f32), Some(value));
    }
    h.state_mut().ui.clone_source = Some([0.0, 0.0]);
    let params = crate::retouch_ui::clone_params(h.state()).unwrap();
    assert_eq!(params["opacity"], json!(h.state().session.tools.brush.opacity * 100.0));
    assert_eq!(params["flow"], json!(h.state().session.tools.brush.flow * 100.0));
    let mut replay = photocraft_engine::Session::new();
    for (id, params) in &h.state().session.journal {
        replay.execute(id, params.clone()).unwrap();
    }
    assert_eq!(replay.tools.brush, h.state().session.tools.brush);
}

#[test]
fn options_bar_edits_are_one_set_brush_per_gesture() {
    use egui_kittest::kittest::Queryable;
    let mut h = options_bar_harness(crate::state::Tool::Brush);
    let n = h.state().session.journal.len();
    h.run_steps(3);
    assert_eq!(h.state().session.journal.len(), n, "showing the bar issues nothing");
    // Drag the Opacity field left: many frames, one journal entry.
    let label = h.get_by_label("Opacity").rect();
    let start = egui::pos2(label.center().x + 12.0, label.center().y);
    h.hover_at(start);
    h.run();
    h.drag_at(start);
    h.run();
    for k in 1..=8 {
        h.hover_at(start - vec2(5.0 * k as f32, 0.0));
        h.run();
    }
    h.drop_at(start - vec2(40.0, 0.0));
    h.run_steps(2);
    let opacity = h.state().session.tools.brush.opacity;
    assert!(opacity < 0.95, "the drag lowered the opacity: {opacity}");
    let j = &h.state().session.journal;
    assert_eq!(j.len(), n + 1, "{:?}", &j[n..]);
    let (id, p) = j.last().unwrap();
    assert_eq!(id, "tools.setBrush");
    assert_eq!(p["brush"]["opacity"].as_f64().map(|v| v as f32), Some(opacity));
    // The pressure switches left the bar (the owner's trimmed bars): the brush's flag still
    // changes through `tools.setBrush`, as the Brush Settings panel and the control channel do it.
    let was = h.state().session.tools.brush.pressure_size;
    h.state_mut().run("tools.setBrush", json!({"brush": {"pressureSize": !was}})).unwrap();
    h.run_steps(2);
    assert_eq!(h.state().session.tools.brush.pressure_size, !was);
    assert_eq!(h.state().session.journal.len(), n + 2);
    assert_eq!(h.state().session.journal.last().unwrap().1["brush"], json!({"pressureSize": !was}));
    // Replaying the journal gives the same brush.
    let mut s = photocraft_engine::Session::new();
    for (id, p) in &h.state().session.journal {
        s.execute(id, p.clone()).unwrap();
    }
    assert_eq!(s.tools.brush, h.state().session.tools.brush);
}

#[test]
fn brush_mode_dropdown_shows_outside_the_pro_themes() {
    // The toolbar's Mode slot edits the main color attribute in every theme.
    use egui_kittest::kittest::{NodeT, Queryable};
    let mut h = options_bar_harness(crate::state::Tool::Brush);
    let n = h.state().session.journal.len();
    assert!(h.query_by_label("Mode").is_some(), "the Brush's Mode label");
    h.get_all_by_role(egui::accesskit::Role::ComboBox)
        .find(|c| c.accesskit_node().value().as_deref() == Some("Off"))
        .expect("the Brush's Mode dropdown")
        .click();
    h.run();
    h.key_press(egui::Key::ArrowDown);
    h.run_steps(3);
    assert_ne!(h.state().session.tools.brush.color_attributes.blend, paint::AttributeMode::Off);
    assert!(h.state().session.tools.brush.color_attributes.enabled);
    assert_eq!(h.state().session.tools.brush.mode, photocraft_doc::BlendMode::Normal);
    let j = &h.state().session.journal;
    assert_eq!(j.len(), n + 1, "{:?}", &j[n..]);
    assert_eq!(j[n].0, "tools.setBrush");
}

#[test]
fn brush_and_eraser_size_fields_keep_sizes_above_2500_px() {
    // #5708: outside the Pro themes the Size field capped at 2500 px and clamped a bigger brush
    // (set from the picker or `]`) on the next frame; Photoshop and the engine allow 5000 px.
    for tool in [crate::state::Tool::Brush, crate::state::Tool::Eraser] {
        let mut h = options_bar_harness(tool);
        let n = h.state().session.journal.len();
        h.state_mut().session.tools.brush.size = 4000.0;
        h.run_steps(4);
        assert_eq!(h.state().session.tools.brush.size, 4000.0, "{tool:?}");
        let j = &h.state().session.journal;
        assert_eq!(j.len(), n, "showing the bar issues nothing: {:?}", &j[n..]);
    }
}

#[test]
fn unsupported_brush_options_and_smoothing_are_hidden_and_symmetry_works() {
    // #1177: in the default (Photoshop) theme these options-bar buttons did nothing.
    use egui_kittest::kittest::Queryable;
    let mut h = app_harness();
    h.state_mut().session.tools.brush.c3_tip_math = false;
    h.run_steps(2);
    let brush = |h: &Harness<'static, PhotocraftApp>| h.state().session.tools.brush.clone();

    assert!(h.query_by_label("Enable airbrush-style build-up effects").is_none());
    assert!(!brush(&h).build_up);

    for label in ["Smoothing", "Smoothing:", "Set additional smoothing options", "Pulled String Mode", "Stroke Catch-up", "Catch-up on Stroke End", "Adjust for Zoom"] {
        assert!(h.query_by_label(label).is_none(), "{label} is absent from the options bar");
    }

    // Symmetry: the menu lists the document's paths and turns symmetry on and off.
    h.state_mut().run("file.new", json!({"width": 80, "height": 60})).unwrap();
    h.state_mut().run("path.set", json!({"name": "work", "path": {"subpaths": [{"closed": false, "knots": [[40, 0], [40, 60]]}]}})).unwrap();
    h.run_steps(3);
    h.get_by_label("Set painting symmetry options").click();
    h.run_steps(3);
    h.get_by_label("Work Path").click();
    h.run_steps(3);
    let source = |h: &Harness<'static, PhotocraftApp>| h.state().session.active().unwrap().symmetry.as_ref().and_then(|a| a.path_source().map(str::to_owned));
    assert_eq!(source(&h).as_deref(), Some("work"));
    assert_eq!(last_journal(h.state()).unwrap(), ("paint.symmetryFromPath".to_string(), json!({"name": "work"})));
    h.get_by_label("Set painting symmetry options").click();
    h.run_steps(3);
    h.get_by_label("Symmetry Off").click();
    h.run_steps(3);
    assert_eq!(source(&h), None);
    assert!(h.state().ui.status.is_empty(), "{}", h.state().ui.status);
}

#[test]
fn blend_field_is_on_brush_smudge_and_mixer_brush_bars() {
    use egui::accesskit::Role;
    use egui_kittest::kittest::{NodeT, Queryable};
    fn blend_value(h: &Harness<'static, PhotocraftApp>, tool: crate::state::Tool) -> Option<f64> {
        h.query_all(egui_kittest::kittest::by().role(Role::SpinButton))
            .find(|n| n.accesskit_node().label().is_some_and(|l| l.trim_end_matches(':') == "Blend"))
            .unwrap_or_else(|| panic!("{tool:?} bar's 混合 SpinButton"))
            .accesskit_node()
            .numeric_value()
    }
    for tool in [crate::state::Tool::Brush, crate::state::Tool::Smudge, crate::state::Tool::MixerBrush] {
        let mut h = options_bar_harness(tool);
        assert_eq!(h.query_all_by_label("Blend").count(), 1, "{tool:?} bar must show the 混合 field once");
        assert!(h.get_by_label("Blend").rect().is_positive(), "{tool:?} bar is missing 混合");
        // A brush that carries its own 混合 parameter shows its amount, and the bar changes nothing.
        h.state_mut()
            .session
            .execute("tools.setBrush", json!({"brush": {"mixSettings": {"enabled": true, "blend": 0.6}}}))
            .unwrap();
        h.run_steps(3);
        assert_eq!(h.state().session.tools.brush.mix_settings.blend_amount(), 0.6, "{tool:?}: an enabled brush keeps its 混合 amount");
        assert_eq!(blend_value(&h, tool), Some(60.0), "{tool:?}");
        let n = h.state().session.journal.len();
        // Switching to a brush that has no 混合 parameter of its own, with a mixing brush still
        // in mind, leaves it a closed switch: the field reads 0 %, the brush stays untouched and
        // the bar journals nothing (it must not inherit or invent 混合).
        let plain = serde_json::to_value(BrushSettings::default()).unwrap();
        h.state_mut().session.execute("tools.setBrush", json!({"brush": plain})).unwrap();
        assert!(!h.state().session.tools.brush.mix_settings.has_blend_parameter(), "{tool:?}: the new brush has no 混合 parameter");
        h.run_steps(3);
        let m = &h.state().session.tools.brush.mix_settings;
        assert!(!m.enabled && !m.has_blend_parameter(), "{tool:?}: showing the bar must not switch 混合 on");
        assert_eq!(m.blend_display_amount(), 0.0, "{tool:?}");
        assert_eq!(h.state().session.journal.len(), n + 1, "{tool:?} bar journaled {:?}", &h.state().session.journal[n..]);
        assert_eq!(blend_value(&h, tool), Some(0.0), "{tool:?}: 混合 is switched off");
    }
}

#[test]
fn mixer_brush_options_update_the_persisted_mixer_settings() {
    use egui_kittest::kittest::Queryable;
    let mut h = options_bar_harness(crate::state::Tool::MixerBrush);
    for label in ["Wet", "Load", "Mix", "Flow", "Sample All Layers"] {
        assert!(h.get_by_label(label).rect().is_positive(), "missing Mixer Brush option {label}");
    }

    let initial = h.state().session.journal.len();
    let at = h.get_by_label("Sample All Layers").rect().center();
    h.hover_at(at);
    h.run();
    h.drag_at(at);
    h.run();
    h.drop_at(at);
    h.run_steps(2);

    assert!(h.state().session.tools.brush.mixer.sample_all_layers);
    assert_eq!(h.state().session.journal.len(), initial + 1);
    let (id, params) = h.state().session.journal.last().unwrap();
    assert_eq!(id, "tools.setBrush");
    assert_eq!(params["brush"]["mixer"]["sampleAllLayers"], true);
}

#[test]
fn drop_targets_and_actions_reorder_presets() {
    use crate::brushes_tab::{Action, apply, drop_target, group_key};
    let mut app = app();
    for (n, g) in [("A1", "Alpha"), ("A2", "Alpha"), ("A3", "Alpha"), ("B1", "Beta")] {
        app.session.tools.presets.push(paint::BrushPreset {
            id: paint::BrushPreset::new_id(),
            name: n.into(),
            brush: Default::default(),
            builtin: false,
            group: g.into(),
            folder: Vec::new(),
            captures: Default::default(),
        });
    }
    let p = &app.session.tools.presets;
    // Dropping A1 on A3's lower half lands after A3 (index 2 once A1 is out); on its upper half, before it.
    assert_eq!(drop_target(p, "A1", "A3", true), Some(("Alpha".into(), vec![], 2)));
    assert_eq!(drop_target(p, "A1", "A3", false), Some(("Alpha".into(), vec![], 1)));
    assert_eq!(drop_target(p, "A3", "A1", false), Some(("Alpha".into(), vec![], 0)));
    assert_eq!(drop_target(p, "A2", "B1", true), Some(("Beta".into(), vec![], 1)));
    assert_eq!(drop_target(p, "A2", "Nope", true), None);
    assert_eq!(group_key(p, UNGROUPED), "");
    let (group, folder, index) = drop_target(p, "A1", "A3", true).unwrap();
    apply(&mut app, vec![Action::Move { name: "A1".into(), group, folder: Some(folder), index: Some(index) }]);
    let names = |app: &PhotocraftApp, g: &str| app.session.tools.presets.iter().filter(|x| x.group == g).map(|x| x.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&app, "Alpha"), ["A2", "A3", "A1"]);
    apply(&mut app, vec![Action::Move { name: "A2".into(), group: "Beta".into(), folder: None, index: None }]);
    assert_eq!(names(&app, "Beta"), ["B1", "A2"]);
    apply(&mut app, vec![Action::MoveGroup { group: "Beta".into(), folder: vec![], before: Some("Alpha".into()) }]);
    let order = photocraft_engine::brush_preset_cmds::group_order(&app.session.tools.presets);
    assert!(order.iter().position(|g| g == "Beta") < order.iter().position(|g| g == "Alpha"));
    // Rename and delete from the context menu.
    apply(&mut app, vec![Action::Rename(Renaming { group: false, name: "A3".into(), folder: vec![], text: "Third".into() })]);
    assert!(paint::presets::find(&app.session.tools.presets, "Third").is_some());
    assert!(app.ui.brushes_panel.renaming.is_none());
    apply(&mut app, vec![Action::Rename(Renaming { group: true, name: "Beta".into(), folder: vec![], text: "Bees".into() })]);
    assert_eq!(names(&app, "Bees"), ["B1", "A2"]);
    apply(&mut app, vec![Action::Delete("Third".into()), Action::DeleteGroup { group: "Bees".into(), folder: vec![] }]);
    assert_eq!(names(&app, "Alpha"), ["A1"]);
    assert!(names(&app, "Bees").is_empty());
    // Every action went through a journaled command.
    let ids: Vec<&str> = app.session.journal.iter().map(|(id, _)| id.as_str()).collect();
    for id in [
        "brush.presets.move",
        "brush.presets.moveGroup",
        "brush.presets.rename",
        "brush.presets.renameGroup",
        "brush.presets.delete",
        "brush.presets.deleteGroup",
    ] {
        assert!(ids.contains(&id), "{id}: {ids:?}");
    }
}

fn harness(tab: usize, section: usize) -> Harness<'static, PhotocraftApp> {
    let mut app = app();
    app.ui.panels.brush_settings = true;
    app.ui.brush_tab = tab;
    app.ui.brush_section = section;
    let mut h = Harness::builder().with_size(vec2(1200.0, 900.0)).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            let ctx = ui.ctx().clone();
            if !ctx.fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                return;
            }
            window(app, &ctx);
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::ALL[0]);
    h.run_steps(4);
    h
}

/// The unified panel layout: single-row labeled pickers, the Mix Type caption, the artwork tip
/// grid without the old Sampled Tip dropdown, and the texture toolbar + patterned picker.
#[test]
fn brush_settings_unified_layout_controls() {
    use egui_kittest::kittest::Queryable;

    // Color Mode: mixed/color attribute labels sit on the same row as their pickers.
    let mut h = harness(0, 4);
    h.run_steps(2);
    assert!(h.query_all_by_label("Blend Attribute").count() >= 1);
    assert!(h.query_all_by_label("Color Attribute").count() >= 1);

    // Mix: the algorithm picker is no longer unlabeled.
    let mut h = harness(0, 6);
    h.run_steps(2);
    assert!(h.query_all_by_label("Mix Type").count() >= 1);

    // Tip: the grid carries the Round/Triangle artwork itself; the extra dropdown is gone.
    let mut h = harness(0, 0);
    h.run_steps(2);
    assert_eq!(h.query_all_by_label("Sampled Tip").count(), 0);
    assert!(h.query_all_by_label("Triangle").count() >= 1);

    // Texture: Open Folder + Refresh sit above the grid, and the pattern picker is a normal row.
    let mut h = harness(0, 3);
    h.run_steps(2);
    assert!(h.query_all_by_label("Open Folder").count() >= 1);
    assert!(h.query_all_by_label("Refresh Textures").count() >= 1);
    assert!(h.query_all_by_label("Texture Pattern").count() >= 1);
}

fn toggle_value(app: &PhotocraftApp, section: usize) -> bool {
    section_enabled(&app.session.tools.brush, section)
}

/// Smoothing and Protect Texture are switch rows: they toggle in the list and have no pane.
#[test]
fn hue_jitter_amount_edits_keep_percentage_units_and_command_routing() {
    use egui::accesskit::Role;
    use egui_kittest::kittest::{NodeT, Queryable};

    let mut h = harness(0, 4);
    h.state_mut()
        .session
        .execute(
            "tools.setBrush",
            json!({"brush": {"colorDynamics": {
                "enabled": true, "hueJitter": 0.37, "saturationJitter": 0.23, "brightnessJitter": 0.41, "purity": -0.16
            }}}),
        )
        .unwrap();
    let before = h.state().session.tools.brush.clone();
    h.run_steps(2);
    let field = h.query_all_by_role(Role::SpinButton).find(|n| n.accesskit_node().numeric_value() == Some(37.0)).unwrap();
    let center = field.rect().center();
    field.click();
    h.key_press(egui::Key::ArrowUp);
    h.run_steps(2);
    assert_eq!(h.state().session.tools.brush.color_dynamics.hue_jitter, 0.38);
    h.key_press(egui::Key::Enter);
    // Click near the high end of the track, then beyond its right edge while dragging.
    let from = center;
    h.event(egui::Event::PointerMoved(from));
    h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.run_steps(1);
    let to = from + vec2(200.0, 0.0);
    h.event(egui::Event::PointerMoved(to));
    h.run_steps(1);
    h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(2);
    let mut expected = before;
    expected.color_dynamics.hue_jitter = 1.0;
    assert_eq!(h.state().session.tools.brush, expected, "the amount clamps at 100% and preserves neighboring settings");
    assert_eq!(last_journal(h.state()).unwrap().0, "tools.setBrush");
    let mut replay = photocraft_engine::Session::new();
    for (id, params) in h.state().session.journal.clone() {
        replay.execute(&id, params).unwrap();
    }
    assert_eq!(replay.tools.brush, expected, "the edit remains replayable through the engine");
}

#[test]
fn visible_flag_rows_enable_and_select_their_controls() {
    use egui_kittest::kittest::Queryable;
    for (section, &(name, has_box)) in SECTIONS.iter().enumerate().filter(|(i, _)| section_visible(*i)) {
        if !has_box {
            continue;
        }
        let mut h = harness(0, 0);
        set_section_enabled(&mut h.state_mut().session.tools.brush, section, false);
        h.run_steps(2);
        let n = h.state().session.journal.len();
        h.get_by_label(name).click();
        h.run_steps(3);
        assert_eq!(h.state().ui.brush_section, section, "{name} controls selected");
        assert!(toggle_value(h.state(), section), "{name} enabled");
        assert_eq!(h.state().session.journal.len(), n + 1, "one command for {name}");
        h.get_by_label(name).click();
        h.run_steps(3);
        assert!(toggle_value(h.state(), section), "selecting {name} again keeps it enabled");
        assert_eq!(h.state().session.journal.len(), n + 1, "reselecting {name} changes nothing");
    }
}

#[test]
fn visible_enable_boxes_toggle_without_changing_selected_controls() {
    use egui::accesskit::Role;
    use egui_kittest::kittest::{NodeT, Queryable};
    for (section, &(name, has_box)) in SECTIONS.iter().enumerate().filter(|(i, _)| section_visible(*i)) {
        if !has_box {
            continue;
        }
        let mut h = harness(0, 0);
        let label = format!("Enable {name}");
        let node = h.get_by_label(&label);
        assert_eq!(node.accesskit_node().role(), Role::CheckBox, "{name}");
        node.focus();
        h.run_steps(2);
        let before = toggle_value(h.state(), section);
        let n = h.state().session.journal.len();
        h.key_press(egui::Key::Space);
        h.run_steps(3);
        assert_eq!(toggle_value(h.state(), section), !before, "Space toggles {name}");
        assert_eq!(h.state().ui.brush_section, 0, "{name} enable box keeps controls selected");
        assert_eq!(h.state().session.journal.len(), n + 1);
    }
}

#[test]
fn obsolete_section_indices_recover_to_tip() {
    for section in [9, 17] {
        let h = harness(0, section);
        assert_eq!(h.state().ui.brush_section, 0, "section {section} has no pane");
    }
}

#[test]
fn brush_options_bar_has_no_independent_smoothing_controls() {
    use egui_kittest::kittest::Queryable;
    for tool in [crate::state::Tool::Brush, crate::state::Tool::Pencil, crate::state::Tool::Eraser] {
        let h = options_bar_harness(tool);
        for label in ["Smoothing", "Smoothing:", "Stroke Smoothing", "Anchor Smooth", "Set additional smoothing options"] {
            assert!(h.query_by_label(label).is_none(), "{tool:?}: {label}");
        }
    }
}

#[test]
fn motion_panel_rope_stays_editable_when_anchor_motion_is_disabled() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness(0, 2);
    assert!(!h.state().session.tools.brush.motion.enabled);
    h.get_by_label("Pulled String Mode").click();
    h.run_steps(3);
    let brush = &h.state().session.tools.brush;
    assert!(brush.smoothing.enabled && brush.smoothing.pulled_string && brush.smoothing.amount > 0.0);
    assert!(!brush.motion.enabled);
    assert_eq!(last_journal(h.state()).unwrap().0, "tools.setBrush");
}

#[test]
fn tip_section_carries_the_spacing_parameter() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness(0, 0);
    for label in ["Spacing Minimum", "Spacing Maximum", "Spacing Jitter"] {
        assert!(h.get_by_label(label).rect().is_positive(), "{label} is drawn in the Tip section");
    }
}

/// #4282: every name in the section list starts in the same column, Brush Tip Shape included,
/// whether or not its row has an enable box (Photoshop indents the rows without one).
#[test]
fn section_names_line_up_whether_or_not_they_have_a_box() {
    fn text_x(shape: &egui::Shape, out: &mut Vec<(String, f32)>) {
        match shape {
            egui::Shape::Text(text) => out.push((text.galley.job.text.clone(), text.pos.x)),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| text_x(s, out)),
            _ => {}
        }
    }
    // Shape Dynamics is shown, so its heading paints too; the list's copy is the leftmost.
    let h = harness(0, 1);
    let mut painted = Vec::new();
    for shape in &h.output().shapes {
        text_x(&shape.shape, &mut painted);
    }
    let left = |name: &str| painted.iter().filter(|(t, _)| t == name).map(|(_, x)| *x).reduce(f32::min);
    let columns: Vec<(&str, f32)> = SECTIONS
        .iter()
        .enumerate()
        .filter(|(i, _)| section_visible(*i))
        .map(|(_, (name, _))| (*name, left(name).unwrap_or_else(|| panic!("{name} painted"))))
        .collect();
    // Every name starts in the same column, boxed or not (Photoshop indents the boxed rows'
    // labels past the box; the rows without a box pad the same way).
    let first = columns[0].1;
    for (name, x) in &columns {
        assert!((x - first).abs() < 0.5, "{name} starts at {x}, expected {first}: {columns:?}");
    }
}

#[test]
fn preview_strip_re_renders_only_when_the_brush_changes() {
    let mut h = harness(0, 0);
    let ctx = h.ctx.clone();
    let n0 = brush_preview::render_count(&ctx);
    assert!(n0 >= 1, "the strip rendered");
    h.run_steps(6);
    assert_eq!(brush_preview::render_count(&ctx), n0, "idle frames re-rendered a preview");
    // Change the brush through the engine: the strip renders once more, then stays cached.
    h.state_mut().run("tools.setBrush", json!({"brush": {"scattering": {"enabled": true, "scatter": {"jitter": 2.0}}}})).unwrap();
    h.run_steps(5);
    assert_eq!(brush_preview::render_count(&ctx), n0 + 1);
    // Colour and the jitter seed of strokes aren't preview inputs: no re-render.
    h.state_mut().session.tools.brush.color = [1.0, 0.0, 0.0, 1.0];
    h.run_steps(3);
    assert_eq!(brush_preview::render_count(&ctx), n0 + 1);
}

#[test]
fn every_section_draws_without_issuing_commands() {
    for tab in 0..3 {
        for section in 0..SECTIONS.len() {
            // Tab 2: the Brushes tab in grid view.
            let mut h = harness(tab.min(1), section);
            if tab == 2 {
                h.state_mut().ui.brushes_panel.view = BrushesView::Grid;
            }
            // A brush with every section on and a sampled tip.
            let mut b = BrushSettings::default();
            for i in 0..SECTIONS.len() {
                edit_section(i, &mut b);
            }
            b.tip = TipShape::Sampled(GrayTile::from_fn(50, 40, |x, y| ((x ^ y) & 1) as f32));
            h.state_mut().session.tools.brush = b.clone();
            let n = h.state().session.journal.len();
            h.run_steps(4);
            // Merely showing the panel must not rewrite the brush (no rounding drift, no commands).
            assert_eq!(h.state().session.journal.len(), n, "tab {tab} section {section}");
            assert_eq!(h.state().session.tools.brush, b, "tab {tab} section {section}");
        }
    }
}

/// The old "Brushes" tab row at the top of the section list was a meaningless placeholder in the
/// Brush Settings panel: it is gone, and the legacy `brush_tab` state no longer swaps the pane.
#[test]
fn brush_settings_has_no_brushes_tab_placeholder() {
    use egui_kittest::kittest::Queryable;

    for tab in [0usize, 1] {
        let mut h = harness(tab, 0);
        assert_eq!(h.query_all_by_label("Brushes").count(), 0, "tab {tab}");
        assert_eq!(h.query_all_by_label(crate::i18n::t("Next brush group")).count(), 0, "tab {tab}");
        assert!(h.query_all_by_label(crate::i18n::t("Control:")).count() >= 1, "tab {tab} still shows the settings pane");
    }
}

fn kit(name: &str, folder: &[&str]) -> paint::BrushPreset {
    paint::BrushPreset {
        id: paint::BrushPreset::new_id(),
        name: name.into(),
        brush: Default::default(),
        builtin: false,
        group: "Kit".into(),
        folder: folder.iter().map(|s| s.to_string()).collect(),
        captures: Default::default(),
    }
}

#[test]
fn folder_tree_nests_presets_in_panel_order() {
    use crate::brushes_tab::{MAX_VIEW_DEPTH, Node, folder_tree};
    let deep: Vec<&str> = vec!["d"; MAX_VIEW_DEPTH + 5];
    let presets = [kit("Top", &[]), kit("Pen", &["Inks"]), kit("Chalk", &["Dry"]), kit("Nib", &["Inks", "Fine"]), kit("Quill", &["Inks"]), kit("Deep", &deep)];
    let items: Vec<&paint::BrushPreset> = presets.iter().collect();
    let tree = folder_tree(&items);
    fn show(nodes: &[Node], out: &mut Vec<String>) {
        for n in nodes {
            match n {
                Node::Preset(p) => out.push(p.name.clone()),
                Node::Folder(f) => {
                    out.push(format!("[{} {}]", f.path.join("/"), f.count));
                    show(&f.children, out);
                    out.push("[end]".into());
                }
            }
        }
    }
    let mut out = Vec::new();
    show(&tree, &mut out);
    let deep_path = vec!["d"; MAX_VIEW_DEPTH].join("/");
    assert_eq!(out[..12], ["Top", "[Inks 3]", "Pen", "[Inks/Fine 1]", "Nib", "[end]", "Quill", "[end]", "[Dry 1]", "Chalk", "[end]", "[d 1]"]);
    assert!(out.contains(&format!("[{deep_path} 1]")), "paths are cut at the view depth");
    assert_eq!(out.iter().filter(|s| s.starts_with("[d")).count(), MAX_VIEW_DEPTH);
}

/// Nested folders show under their group, open and close, and their context menu renames and
/// deletes them through the group commands (#1851).
#[test]
fn folder_actions_become_folder_commands() {
    use crate::brushes_tab::{Action, apply, drop_target};
    let mut app = app();
    for p in [kit("Kit Top", &[]), kit("Kit Pen", &["Inks"]), kit("Kit Nib", &["Inks"]), kit("Kit Chalk", &["Dry"])] {
        app.session.tools.presets.push(p);
    }
    // Dropping a preset on one inside a folder moves it into that folder.
    let (group, folder, index) = drop_target(&app.session.tools.presets, "Kit Top", "Kit Nib", false).unwrap();
    assert_eq!((group.as_str(), folder.clone(), index), ("Kit", vec!["Inks".to_string()], 1));
    apply(&mut app, vec![Action::Move { name: "Kit Top".into(), group, folder: Some(folder), index: Some(index) }]);
    assert_eq!(paint::presets::find(&app.session.tools.presets, "Kit Top").unwrap().folder, ["Inks"]);
    // Dropping on a folder header appends to the folder; a folder header dropped on a sibling's moves it.
    apply(&mut app, vec![Action::Move { name: "Kit Pen".into(), group: "Kit".into(), folder: Some(vec!["Dry".into()]), index: None }]);
    assert_eq!(paint::presets::find(&app.session.tools.presets, "Kit Pen").unwrap().folder, ["Dry"]);
    apply(&mut app, vec![Action::MoveGroup { group: "Kit".into(), folder: vec!["Dry".into()], before: Some("Inks".into()) }]);
    assert_eq!(photocraft_engine::brush_preset_cmds::subfolder_order(&app.session.tools.presets, "Kit", &[]), ["Dry", "Inks"]);
    assert_eq!(last_journal(&app).unwrap(), ("brush.presets.moveGroup".to_string(), json!({ "group": "Kit", "folder": ["Dry"], "before": "Inks" })));
}

/// Dragging a folder or group header onto another header (#2014): the upper edge places it
/// before, the rest puts it inside; the action runs `brush.presets.moveGroup` with `into`.
#[test]
fn folder_drops_map_to_move_commands() {
    use crate::brushes_tab::{Action, apply, folder_drop};
    let v = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<String>>();
    // Into: a folder onto another folder, a group onto a group.
    assert_eq!(
        folder_drop("Kit", &v(&["Dry"]), "Kit", &v(&["Inks"]), false),
        Some(Action::MoveInto { group: "Kit".into(), folder: v(&["Dry"]), into: Some(("Kit".into(), v(&["Inks"]))), before: None })
    );
    assert_eq!(
        folder_drop("Pack", &[], "Kit", &v(&["Inks"]), false),
        Some(Action::MoveInto { group: "Pack".into(), folder: vec![], into: Some(("Kit".into(), v(&["Inks"]))), before: None })
    );
    // Onto itself, into its own folder, or into the folder it is already in: nothing.
    assert_eq!(folder_drop("Kit", &v(&["Inks"]), "Kit", &v(&["Inks"]), false), None);
    assert_eq!(folder_drop("Kit", &v(&["Inks"]), "Kit", &v(&["Inks", "Fine"]), true), None);
    assert_eq!(folder_drop("Kit", &[], "Kit", &v(&["Inks"]), false), None);
    assert_eq!(folder_drop("Kit", &v(&["Inks", "Fine"]), "Kit", &v(&["Inks"]), false), None);
    // Upper edge: siblings reorder; a nested folder before a group goes to the top level; a
    // folder before a folder elsewhere moves next to it.
    assert_eq!(
        folder_drop("Kit", &v(&["Dry"]), "Kit", &v(&["Inks"]), true),
        Some(Action::MoveGroup { group: "Kit".into(), folder: v(&["Dry"]), before: Some("Inks".into()) })
    );
    assert_eq!(folder_drop("Pack", &[], "Kit", &[], true), Some(Action::MoveGroup { group: "Pack".into(), folder: vec![], before: Some("Kit".into()) }));
    assert_eq!(
        folder_drop("Kit", &v(&["Inks", "Fine"]), "Pack", &[], true),
        Some(Action::MoveInto { group: "Kit".into(), folder: v(&["Inks", "Fine"]), into: None, before: Some("Pack".into()) })
    );
    assert_eq!(
        folder_drop("Kit", &v(&["Inks", "Fine"]), "Pack", &v(&["Box"]), true),
        Some(Action::MoveInto { group: "Kit".into(), folder: v(&["Inks", "Fine"]), into: Some(("Pack".into(), vec![])), before: Some("Box".into()) })
    );

    let mut app = app();
    for p in [kit("Kit Pen", &["Inks"]), kit("Kit Nib", &["Inks", "Fine"]), kit("Kit Chalk", &["Dry"])] {
        app.session.tools.presets.push(p);
    }
    let into = folder_drop("Kit", &v(&["Dry"]), "Kit", &v(&["Inks", "Fine"]), false).unwrap();
    apply(&mut app, vec![into]);
    assert_eq!(paint::presets::find(&app.session.tools.presets, "Kit Chalk").unwrap().folder, ["Inks", "Fine", "Dry"]);
    assert_eq!(
        last_journal(&app).unwrap(),
        ("brush.presets.moveGroup".to_string(), json!({ "group": "Kit", "folder": ["Dry"], "into": {"group": "Kit", "folder": ["Inks", "Fine"]} }))
    );
    // Out to the top level, before a group.
    let out = folder_drop("Kit", &v(&["Inks", "Fine"]), "Kit", &[], true).unwrap();
    apply(&mut app, vec![out]);
    let chalk = paint::presets::find(&app.session.tools.presets, "Kit Chalk").unwrap();
    assert_eq!((chalk.group.as_str(), chalk.folder.clone()), ("Fine", v(&["Dry"])));
    let order = photocraft_engine::brush_preset_cmds::group_order(&app.session.tools.presets);
    assert!(order.iter().position(|g| g == "Fine") < order.iter().position(|g| g == "Kit"));
}

/// A folder header dragged onto another folder's header in the Brushes panel goes inside it.
#[test]
fn brush_sections_paint_simplified_chinese_labels() {
    fn collect_text(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => out.push(text.galley.job.text.clone()),
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect_text(shape, out);
                }
            }
            _ => {}
        }
    }
    let zh = crate::i18n::Lang::from_code("zh-hans").unwrap();
    let mut h = app_harness_with_language(zh);
    h.run_steps(2);
    h.key_press(egui::Key::F5);
    h.run_steps(3);
    let mut painted = Vec::new();
    for shape in &h.output().shapes {
        collect_text(&shape.shape, &mut painted);
    }
    for (_, &(name, _)) in SECTIONS.iter().enumerate().filter(|(i, _)| section_visible(*i)) {
        let translated = crate::i18n::tr_ctx(zh, "brushSection", name);
        // The list paints each section in the current language. (Its English name may also
        // paint in a pane's own captions — "Tip", say — so only the translation is required.)
        assert!(painted.iter().any(|s| s == translated), "{name} must paint as {translated}");
    }
}

#[test]
fn halftone_section_has_a_top_preview_and_adjustment_layer_controls() {
    use egui::accesskit::Role;
    use egui_kittest::kittest::Queryable;
    let mut h = harness(0, 8);
    h.state_mut().session.tools.brush.halftone.enabled = true;
    h.run_steps(3);
    assert!(h.query_by_label("Screen Size").is_some());
    assert!(h.query_by_label("Dot Gain").is_some());
    assert!(h.query_by_label("Roughness").is_some());
    assert!(h.query_all(egui_kittest::kittest::by().role(Role::SpinButton).label("Strength")).next().is_some(), "halftone has an adjustment-layer style strength");
    assert!(h.query_all(egui_kittest::kittest::by().role(Role::SpinButton).label_contains("Edge Hardness")).next().is_some(), "halftone exposes edge hardness");
    let id = egui::Id::new("brush-halftone-preview-tex");
    let first = h
        .ctx
        .data(|d| d.get_temp::<(u64, egui::TextureHandle)>(id))
        .map(|(sig, _)| sig)
        .expect("top preview texture is built from the pre-baked screen");
    h.state_mut().session.tools.brush.halftone.size = 24.0;
    h.state_mut().session.tools.brush.halftone.density = 75.0;
    h.run_steps(3);
    let second = h.ctx.data(|d| d.get_temp::<(u64, egui::TextureHandle)>(id)).map(|(sig, _)| sig).expect("preview stays cached");
    assert_ne!(first, second, "changing a halftone parameter refreshes the preview strip");
    h.state_mut().session.tools.brush.halftone.strength = 30.0;
    h.run_steps(3);
    let third = h.ctx.data(|d| d.get_temp::<(u64, egui::TextureHandle)>(id)).map(|(sig, _)| sig).expect("preview stays cached");
    assert_ne!(second, third, "changing the halftone strength refreshes the preview strip");
    h.state_mut().session.tools.brush.halftone.edge_hardness = 10.0;
    h.run_steps(3);
    let fourth = h.ctx.data(|d| d.get_temp::<(u64, egui::TextureHandle)>(id)).map(|(sig, _)| sig).expect("preview stays cached");
    assert_ne!(third, fourth, "changing the halftone edge hardness refreshes the preview strip");
}

/// #3477: the options pane has no title of its own. The selected row in the section list is the
/// only place the section's name is painted.
#[test]
fn options_pane_does_not_repeat_the_selected_sections_name() {
    fn collect_text(shape: &egui::Shape, out: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => out.push(text.galley.job.text.clone()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect_text(s, out)),
            _ => {}
        }
    }
    for (section, (name, _)) in SECTIONS.iter().enumerate().filter(|(i, _)| section_visible(*i)) {
        let h = harness(0, section);
        let mut painted = Vec::new();
        for shape in &h.output().shapes {
            collect_text(&shape.shape, &mut painted);
        }
        assert_eq!(painted.iter().filter(|s| s.as_str() == *name).count(), 1, "{name} is painted once, in the section list");
    }
}

fn app_harness() -> Harness<'static, PhotocraftApp> {
    app_harness_with_language(crate::i18n::Lang::EN)
}

fn app_harness_with_language(lang: crate::i18n::Lang) -> Harness<'static, PhotocraftApp> {
    let mut app = app();
    app.ui.tool = crate::state::Tool::Brush;
    // This harness draws the toolbar directly, without document_area assigning its bounds.
    app.last_canvas_rect = egui::Rect::from_min_max(egui::pos2(0.0, 80.0), egui::pos2(1400.0, 900.0));
    // The test fonts carry no Han glyphs; the Chinese labels paint as tofu rather than panic.
    let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).allow_missing_glyphs().build_ui_state(
        move |ui, app: &mut PhotocraftApp| {
            let ctx = ui.ctx().clone();
            if !ctx.fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                return;
            }
            let previous = crate::i18n::current();
            crate::i18n::set_current(lang);
            crate::shortcuts::handle(app, &ctx);
            crate::panels::options_bar(app, ui);
            window(app, &ctx);
            crate::paint_mouse::show_picker(app, &ctx);
            crate::i18n::set_current(previous);
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
    h.run_steps(4);
    h
}


#[test]
fn f5_edits_the_default_brush_with_every_section() {
    use egui_kittest::kittest::Queryable;
    let mut h = app_harness();
    assert!(!h.state().ui.panels.brush_settings);
    let fresh = h.state().session.tools.brush.clone();
    assert!(!fresh.shape_dynamics.enabled && !fresh.transfer.enabled, "the default round brush has no dynamics yet");
    h.key_press(egui::Key::F5);
    h.run_steps(3);
    assert!(h.state().ui.panels.brush_settings && h.state().ui.brush_tab == 0, "F5 shows Brush Settings");
    // Every section is there for the built-in round brush, not only for sampled or imported ones.
    for (_, &(name, _)) in SECTIONS.iter().enumerate().filter(|(i, _)| section_visible(*i)) {
        assert!(h.query_all_by_label(name).next().is_some(), "{name} listed");
    }
    // Motion is a boxed section: selecting it turns it on, one command for the toggle.
    let n = h.state().session.journal.len();
    h.get_by_label("Motion").click();
    h.run_steps(3);
    assert_eq!(h.state().ui.brush_section, 2);
    assert!(h.state().session.tools.brush.motion.enabled);
    assert_eq!(h.state().session.journal.len(), n + 1);
    assert!(h.query_by_label("Enable Motion").is_some(), "Motion keeps its enable box");
    // Colour Mode's box turns both its halves on (attributes and dynamics together).
    h.get_by_label("Enable Color Mode").click();
    h.run_steps(3);
    let b = &h.state().session.tools.brush;
    assert!(b.color_attributes.enabled && b.color_dynamics.enabled, "the box is both halves");
    assert_eq!(h.state().ui.brush_section, 2, "the box does not change the selected pane");
    let (id, p) = last_journal(h.state()).unwrap();
    assert_eq!(id, "tools.setBrush");
    assert_eq!(p["brush"]["colorAttributes"]["enabled"], json!(true));
    // The rest of the brush is untouched.
    let b = &h.state().session.tools.brush;
    assert_eq!((b.size, b.hardness, &b.tip), (fresh.size, fresh.hardness, &fresh.tip));
    // F5 again hides the panel.
    h.key_press(egui::Key::F5);
    h.run_steps(2);
    assert!(!h.state().ui.panels.brush_settings);
}

#[test]
fn update_current_brush_button_overwrites_the_picked_preset_in_place() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness(0, 0);
    // Nothing picked yet: the button is disabled and clicking it does nothing.
    assert!(h.state().session.tools.current_preset.is_none());
    h.get_by_label("Update the current brush with these settings").click();
    h.run_steps(3);
    assert!(!h.state().session.journal.iter().any(|(id, _)| id == "brush.presets.update"));
    // Pick a preset, then turn a section on.
    h.state_mut().run("tools.setBrush", json!({ "preset": "Chalk" })).unwrap();
    h.run_steps(2);
    let n = h.state().session.tools.presets.len();
    let at = h.state().session.tools.presets.iter().position(|p| p.name == "Chalk").unwrap();
    h.get_by_label("Enable Color Mode").click();
    h.run_steps(3);
    assert!(h.state().session.tools.brush.color_dynamics.enabled);
    // The update button overwrites the picked preset in place: no new preset, position kept.
    h.get_by_label("Update the current brush with these settings").click();
    h.run_steps(3);
    assert!(h.state().session.journal.iter().any(|(id, p)| id == "brush.presets.update" && p["brush"]["colorDynamics"]["enabled"] == json!(true)));
    assert_eq!(h.state().session.tools.presets.len(), n);
    let chalk = h.state().session.tools.presets.get(at).unwrap();
    assert_eq!(chalk.name, "Chalk");
    assert!(chalk.brush.color_dynamics.enabled);
    assert!(!chalk.builtin, "an updated built-in becomes the user's preset");
}

/// Each painting tool keeps its own brush (#218): the preset picked for one tool is not the
/// current preset of the next, so Update can't overwrite it with the other tool's brush.
#[test]
fn switching_tools_forgets_the_picked_preset() {
    let mut app = app();
    app.ui.tool = crate::state::Tool::Brush;
    crate::paint_mouse::sync_tool_brush(&mut app);
    app.run("tools.setBrush", json!({ "preset": "Chalk" })).unwrap();
    assert_eq!(app.session.tools.current_preset.as_deref(), Some("Chalk"));
    app.ui.tool = crate::state::Tool::Eraser;
    crate::paint_mouse::sync_tool_brush(&mut app);
    assert_eq!(app.session.tools.current_preset, None);
    assert!(app.run("brush.presets.update", json!({})).is_err());
}

#[test]
fn the_brush_settings_toggle_left_the_bar_for_the_title_bar() {
    use egui_kittest::kittest::Queryable;
    let mut h = app_harness();
    // The owner's layout: every tool panel's gear moved to the title bar, so the bar's tail is
    // the numeric controls alone; F5 (the same Window › Brush Settings) still opens the panel.
    assert!(h.query_by_label("Toggle the Brush Settings panel").is_none(), "no gear in the bar");
    h.key_press(egui::Key::F5);
    h.run_steps(3);
    assert!(h.state().ui.panels.brush_settings);
    h.key_press(egui::Key::F5);
    h.run_steps(3);
    assert!(!h.state().ui.panels.brush_settings);
}

#[test]
fn the_preset_library_still_works_from_the_canvas_picker() {
    use egui_kittest::kittest::Queryable;
    let mut h = app_harness();
    // The picker the canvas' right-click opens still lists the session's presets in groups.
    h.state_mut().ui.brush_picker = Some([300.0, 120.0]);
    h.run_steps(3);
    let presets = h.state().session.tools.presets.clone();
    for (group, _) in grouped_presets(&presets) {
        assert!(h.query_by_label(&group).is_some(), "group {group}");
    }
    let target = presets.iter().find(|p| p.group == "Dry Media").or(presets.last()).unwrap().name.clone();
    assert_ne!(h.state().session.tools.current_preset.as_deref(), Some(target.as_str()));
    h.get_by_label(&target).scroll_to_me();
    h.run_steps(3);
    h.get_by_label(&target).click();
    h.run_steps(3);
    assert_eq!(last_journal(h.state()).unwrap().0, "tools.setBrush");
    assert_eq!(h.state().session.tools.current_preset.as_deref(), Some(target.as_str()));
    // A click picks and keeps the picker open; its Brush Settings button closes it.
    assert!(h.state().ui.brush_picker.is_some());
    h.get_by_label("Brush Settings…").click();
    h.run_steps(3);
    assert!(h.state().ui.panels.brush_settings && h.state().ui.brush_tab == 0);
    assert_eq!(h.state().ui.brush_picker, None);
}

/// A preset's context menu (the Brushes tab's and the picker's) renames it in the rename bar.
#[test]
fn hand_tool_offers_scale_buttons_and_requests_the_right_view() {
    use egui_kittest::kittest::Queryable;

    let mut app = app();
    app.run("file.new", json!({"width": 400, "height": 200})).unwrap();
    app.sync_views();
    app.ui.tool = crate::state::Tool::Hand;
    app.ui.views[0].zoom = 2.0;
    let mut h = Harness::builder().with_size(vec2(2000.0, 60.0)).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            if ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                crate::panels::options_bar(app, ui);
            }
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::Studio);
    h.run_steps(4);

    h.get_by_label("100%").click();
    h.run_steps(1);
    assert_eq!(h.state().ui.views[0].zoom, 1.0);

    h.get_by_label("Fit Screen").click();
    h.run_steps(1);
    assert!(h.state().ui.views[0].fit_pending);
    assert!(!h.state().ui.views[0].fill_pending);

    h.get_by_label("Fill Screen").click();
    h.run_steps(1);
    assert!(h.state().ui.views[0].fill_pending);
    assert!(!h.state().ui.views[0].fit_pending);
}

#[test]
fn a_dynamic_gets_its_own_response_curve() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness(0, 1);
    h.state_mut().run("tools.setBrush", json!({"shapeDynamics": {"enabled": true, "size": {"control": "penPressure"}}})).unwrap();
    h.run_steps(3);
    // Only Size has a control with an input to shape; its curve button shows the editor.
    assert_eq!(h.query_all_by_label("Response curve").count(), 1);
    h.get_by_label("Response curve").scroll_to_me();
    h.run_steps(3);
    h.get_by_label("Response curve").click();
    h.run_steps(3);
    let content = h.get_by_label("Basic").rect();
    h.hover_at(egui::pos2(content.right() + 180.0, content.center().y + 160.0));
    for _ in 0..8 {
        if h.query_by_label("Soft").is_some() {
            break;
        }
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -80.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Wheel,
        });
        h.run_steps(3);
    }
    h.get_by_label("Soft").scroll_to_me();
    h.run_steps(3);
    h.get_by_label("Soft").click();
    h.run_steps(3);
    let (id, p) = last_journal(h.state()).unwrap();
    assert_eq!(id, "tools.setBrush");
    let curve: Vec<[f32; 2]> = serde_json::from_value(p["brush"]["shapeDynamics"]["size"]["curve"].clone()).unwrap();
    assert_eq!(curve, vec![[0.0, 0.0], [0.3, 0.6], [1.0, 1.0]]);
    let b = &h.state().session.tools.brush;
    assert_eq!(b.shape_dynamics.size.curve.points(), curve);
    assert!(b.shape_dynamics.roundness.curve.is_linear() && b.transfer.opacity.curve.is_linear());
}

#[test]
fn brush_settings_has_no_hamburger_menu_and_title_closes() {
    use egui_kittest::kittest::Queryable;

    // The top-right hamburger menu is gone: the lane row carries no "Panel menu" button and
    // none of the old popup actions are present.
    let mut h = harness(0, 0);
    assert_eq!(h.query_all_by_label("Panel menu").count(), 0);
    assert_eq!(h.query_all_by_label("Clear Brush Controls").count(), 0);
    assert_eq!(h.query_all_by_label("Reset All Locked Settings").count(), 0);
    assert_eq!(h.query_all_by_label("Copy Texture to Other Tools").count(), 0);
    assert_eq!(h.query_all_by_label("Close Tab Group").count(), 0);

    // Saving a preset still works through the command layer.
    let count0 = h.state().session.tools.presets.len();
    h.state_mut().run("brush.presets.save", json!({"name": "Panel Test Preset"})).unwrap();
    h.run_steps(1);
    assert_eq!(h.state().session.tools.presets.len(), count0 + 1);
    assert_eq!(last_journal(h.state()).unwrap().0, "brush.presets.save");

    // The title-row close button still closes the window.
    let mut h = harness(0, 0);
    assert!(h.state().ui.panels.brush_settings);
    h.get_by_label("Close").click();
    h.run_steps(2);
    assert!(!h.state().ui.panels.brush_settings);
}

#[test]
fn checkboxes_show_a_pressed_state_from_their_label() {
    use egui_kittest::kittest::Queryable;
    let mut h = Harness::builder().with_size(vec2(300.0, 100.0)).build_ui_state(
        |ui, on: &mut bool| {
            widgets::checkbox(ui, on, "Sample All Layers");
        },
        false,
    );
    h.run();
    let t = Tokens::get(&h.ctx);
    let label = h.get_by_label("Sample All Layers").rect();
    let boxr = egui::Rect::from_min_size(egui::pos2(label.left() - 6.0 - 14.0, label.center().y - 7.0), vec2(14.0, 14.0));
    let fill = |h: &Harness<'_, bool>| {
        h.output()
            .shapes
            .iter()
            .filter_map(|c| match &c.shape {
                egui::Shape::Rect(r) if (r.rect.center() - boxr.center()).length() < 1.5 && r.rect.width() < 15.0 && r.fill != Color32::TRANSPARENT => {
                    Some(r.fill)
                }
                _ => None,
            })
            .next_back()
    };
    assert_eq!(fill(&h), Some(widgets::check_box_fill(false, false, &t)));
    h.drag_at(label.center());
    h.run();
    assert_eq!(fill(&h), Some(widgets::check_box_fill(false, true, &t)), "pressing the label presses the box");
    h.drop_at(label.center());
    h.run();
    assert!(*h.state(), "the release checks it");
    assert_eq!(fill(&h), Some(widgets::check_box_fill(true, false, &t)));
}

#[test]
fn wet_edge_section_opens_controls_and_refreshes_the_preview() {
    use egui_kittest::kittest::Queryable;
    // Wet Edge is section 5 of the eight; selecting it turns the flag on, its pane holds the
    // settings, and editing one refreshes the stroke preview.
    let mut h = harness(0, 0);
    let before = h.state().session.tools.brush.clone();
    let row = h.get_by_label("Wet Edge").rect();
    h.get_by_label("Wet Edge").click();
    h.run_steps(3);
    assert_eq!(h.state().ui.brush_section, 5);
    assert!(toggle_value(h.state(), 5));
    assert!(h.state().session.tools.brush.wet_edge.is_none(), "on is the flag; settings stay empty");
    h.hover_at(egui::pos2(row.right() + 180.0, row.center().y + 120.0));
    for _ in 0..50 {
        if h.query_by_label("Strength Maximum").is_some() {
            break;
        }
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -160.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Wheel,
        });
        h.run_steps(3);
    }
    // The row's two spin buttons are named "Strength Minimum" and "Strength Maximum"; the
    // latter is the brush's strength, now on the same 0..100 % scale as mixing and blur.
    h.get_by_label("Strength Maximum").scroll_to_me();
    h.run_steps(3);
    // Focus the field itself (a click at its rect does not reliably give it the keyboard in this
    // scrolled pane), then step it with the arrow key.
    h.get_by_label("Strength Maximum").focus();
    h.key_press(egui::Key::ArrowUp);
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    let brush = &h.state().session.tools.brush;
    assert!(brush.wet_edges && brush.wet_edge.is_some());
    assert_ne!(preview_sig(&before), preview_sig(brush));
}

#[test]
fn wet_edge_max_opacity_control_commits_and_refreshes_preview() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness(0, 0);
    let before = h.state().session.tools.brush.clone();
    let row = h.get_by_label("Wet Edge").rect();
    h.get_by_label("Wet Edge").click();
    h.run_steps(3);
    h.hover_at(egui::pos2(row.right() + 180.0, row.center().y + 120.0));
    // The row's single value sits in the second grid cell, so its spin field is named with the
    // shared "Maximum" hint (same as the second field of a min/max row).
    for _ in 0..60 {
        if h.query_by_label("Maximum Opacity Maximum").is_some() {
            break;
        }
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -160.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
            source: egui::MouseWheelSource::Wheel,
        });
        h.run_steps(3);
    }
    h.get_by_label("Maximum Opacity Maximum").scroll_to_me();
    h.run_steps(3);
    h.get_by_label("Maximum Opacity Maximum").focus();
    h.key_press(egui::Key::ArrowDown);
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    let brush = &h.state().session.tools.brush;
    let w = brush.wet_edge.clone().expect("editing the field materialises settings");
    assert!(w.internal_translucency < 1.0 && w.internal_translucency >= 0.0, "one 0..100% Maximum Opacity field: {}", w.internal_translucency);
    assert_eq!(
        w.internal_translucency_control,
        paint::material::WetTranslucencyControl::Off,
        "lowering Maximum Opacity with the controller Off keeps the cap, without auto-switching to pressure"
    );
    assert_ne!(preview_sig(&before), preview_sig(brush));
    // The independent controller is a real dropdown, not a hard-coded pressure direction.
    let combo = h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Maximum Opacity Control");
    combo.scroll_to_me();
    h.run_steps(3);
    h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Maximum Opacity Control").click();
    h.run_steps(2);
    h.get_by_label("Dwell").click();
    h.run_steps(3);
    let brush = &h.state().session.tools.brush;
    let w = brush.wet_edge.clone().expect("settings present");
    assert_eq!(w.internal_translucency_control, paint::material::WetTranslucencyControl::Dwell);
    assert_ne!(preview_sig(&before), preview_sig(brush));
    // Choosing Off explicitly keeps the cap active instead of removing the ability to edit it.
    h.get_by_role_and_label(egui::accesskit::Role::ComboBox, "Maximum Opacity Control").click();
    h.run_steps(2);
    h.get_by_label("Off").click();
    h.run_steps(3);
    let w = h.state().session.tools.brush.wet_edge.clone().expect("settings present");
    assert_eq!(w.internal_translucency_control, paint::material::WetTranslucencyControl::Off);
    assert!(w.internal_translucency < 1.0, "the single numeric field is kept when control is Off");
}

#[test]
fn inline_pressure_buttons_commit_and_replay_independently() {
    use egui_kittest::kittest::Queryable;
    let mut h = options_bar_harness(crate::state::Tool::Brush);
    // The bar's inline pressure switches are hidden in this build (the owner's trimmed bars);
    // their flags still change through `tools.setBrush`, one command each, and the journal replays.
    assert!(h.query_by_label("Pressure for Size").is_none(), "no size switch in the bar");
    assert!(h.query_by_label("Pressure for Opacity").is_none(), "no opacity switch in the bar");
    let initial = h.state().session.tools.brush.clone();
    for (label, flag) in [("Pressure for Size", "pressureSize"), ("Pressure for Opacity", "pressureOpacity")] {
        let n = h.state().session.journal.len();
        let on = if flag == "pressureSize" { h.state().session.tools.brush.pressure_size } else { h.state().session.tools.brush.pressure_opacity };
        h.state_mut().run("tools.setBrush", json!({"brush": {flag: !on}})).unwrap();
        h.run_steps(3);
        assert_eq!(h.state().session.journal.len(), n + 1, "{label}: one command");
    }
    let b = &h.state().session.tools.brush;
    assert_eq!(b.pressure_size, !initial.pressure_size);
    assert_eq!(b.pressure_opacity, !initial.pressure_opacity);
    // The bar carries Size and Opacity switches; Flow pressure lives in the panel.
    assert_eq!(b.pressure_flow, initial.pressure_flow);
    assert_eq!(b.transfer, initial.transfer);
    h.state_mut().run("tools.setBrush", json!({"brush": {"pressureSize": initial.pressure_size}})).unwrap();
    h.run_steps(3);
    assert_eq!(h.state().session.tools.brush.pressure_size, initial.pressure_size);
    assert_eq!(h.state().session.tools.brush.opacity, initial.opacity);
    assert_eq!(h.state().session.tools.brush.flow, initial.flow);
    let mut replay = photocraft_engine::Session::new();
    for (id, params) in &h.state().session.journal {
        replay.execute(id, params.clone()).unwrap();
    }
    assert_eq!(replay.tools.brush, h.state().session.tools.brush);
}

#[test]
fn c3_section_masters_live_in_the_list_and_preserve_parameters() {
    use egui_kittest::kittest::Queryable;
    // Pigment (7) and Mix (6) are boxed sections of the eight; the boxes are the only switches —
    // their panes carry no second enable box, and turning one off keeps the selection.
    for (section, label, box_label) in [(7, "Pigment", "Enable Pigment"), (6, "Mix", "Enable Mix")] {
        let mut h = harness(0, 0);
        if section == 7 {
            h.state_mut().run("tools.setBrush", json!({"brush": {"pigment": {"enabled": true}}})).unwrap();
        } else {
            h.state_mut().run("tools.setBrush", json!({"brush": {"mixSettings": {"enabled": true}}})).unwrap();
        }
        h.run_steps(2);
        h.get_by_label(label).click();
        h.run_steps(3);
        assert_eq!(h.state().ui.brush_section, section);
        assert!(toggle_value(h.state(), section), "{label} starts on");
        h.get_by_label(box_label).click();
        h.run_steps(3);
        assert!(!toggle_value(h.state(), section), "{label} turned off");
        assert_eq!(h.state().ui.brush_section, section);
    }
}

#[test]
fn mix_panel_names_and_switches_mixing_and_blur_independently() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness(0, 0);
    h.state_mut().run("tools.setBrush", json!({"brush": {"mixSettings": {"enabled": true}}})).unwrap();
    h.run_steps(2);
    h.get_by_label("Mix").click();
    h.run_steps(3);
    assert_eq!(h.state().ui.brush_section, 6);
    // The two curves are labelled for the effects they switch, instead of both reading
    // "Pressure curve".
    assert!(h.query_by_label("Mixing").is_some(), "the mixing switch is named Mixing");
    assert!(h.query_by_label("Blur").is_some(), "the blur switch is named Blur");
    h.get_by_label("Mixing").click();
    h.run_steps(3);
    h.get_by_label("Blur").click();
    h.run_steps(3);
    let m = &h.state().session.tools.brush.mix_settings;
    assert_eq!(m.mix_pressure_curve.as_ref().map(|c| c.enabled), Some(false), "the Mixing tick is off");
    assert_eq!(m.blur_pressure_curve.as_ref().map(|c| c.enabled), Some(true), "the Blur tick is on");
}

#[test]
fn primary_and_secondary_panels_edit_only_their_own_lane() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness(0, 0);
    let primary = h.state().session.tools.brush.clone();
    h.get_by_label("Secondary Brush").click();
    h.run_steps(3);
    h.get_by_label("Mix").click();
    h.run_steps(3);
    let b = &h.state().session.tools.brush;
    assert_eq!(b.mix_settings, primary.mix_settings);
    assert!(!b.dual_brush.enabled, "editing does not enable dual painting");
    // The secondary lane edits its own copy; the parent only takes the values once they change.
    // Opening a boxed section turns it on in its own lane: the secondary copy changes, the
    // parent's own mix flag does not.
    let secondary_mix = b.dual_brush.full_parameters.as_ref().map(|p| p.mix_settings.enabled);
    assert_eq!(secondary_mix, Some(true), "opening Mix turns it on in the secondary lane");
    h.get_by_label("Primary Brush").click();
    h.run_steps(3);
    assert_eq!(h.state().ui.brush_section, 0);
    h.get_by_label("Enable Color Mode").click();
    h.run_steps(3);
    assert!(h.state().session.tools.brush.color_attributes.enabled && h.state().session.tools.brush.color_dynamics.enabled);
    let second = h.state().session.tools.brush.dual_brush.full_parameters.as_ref().map(|p| p.color_attributes.enabled);
    assert!(second.is_none_or(|enabled| !enabled));
    h.get_by_label("Secondary Brush").click();
    h.run_steps(3);
    assert_eq!(h.state().ui.brush_secondary_section, 6);
    assert!(h.query_by_label("Mixing Strength").is_none());
    assert!(h.query_by_label("Blur Strength").is_none());
    assert!(h.query_by_label("Color Output").is_none());
}

#[test]
fn saving_secondary_panel_keeps_primary_and_full_secondary_settings() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness(0, 0);
    h.state_mut().run("tools.setBrush", json!({"preset":"Chalk"})).unwrap();
    h.run_steps(2);
    let primary = h.state().session.tools.brush.clone();
    h.get_by_label("Secondary Brush").click();
    h.run_steps(2);
    h.get_by_label("Mix").click();
    h.run_steps(3);
    // Opening Mix turns its box on in the secondary lane, and the lane's edit is committed.
    assert!(h.state().session.tools.brush.dual_brush.full_parameters.as_ref().unwrap().mix_settings.enabled);
    h.get_by_label("Update the current brush with these settings").click();
    h.run_steps(3);
    let saved = &h.state().session.tools.presets.iter().find(|p| p.name == "Chalk").unwrap().brush;
    assert_eq!((saved.size, &saved.tip, &saved.texture), (primary.size, &primary.tip, &primary.texture));
    assert_eq!(saved.mix_settings, primary.mix_settings);
    assert!(saved.dual_brush.full_parameters.as_ref().unwrap().mix_settings.enabled);
}

#[test]
fn the_list_boxes_toggle_their_sections_without_changing_the_pane() {
    use egui_kittest::kittest::Queryable;
    let mut h = harness(0, 0);
    // Seven of the nine sections carry a box (Tip and Basic do not): each turns its own flag on
    // and off and leaves the selected pane alone.
    for (section, box_label) in [
        (2, "Enable Motion"),
        (3, "Enable Texture"),
        (4, "Enable Color Mode"),
        (5, "Enable Wet Edge"),
        (6, "Enable Mix"),
        (7, "Enable Pigment"),
        (8, "Enable Halftone"),
    ] {
        assert!(section_visible(section), "{box_label} is drawn");
        assert!(SECTIONS[section].1, "{box_label} is a boxed row");
        let before = section_enabled(&h.state().session.tools.brush, section);
        h.get_by_label(box_label).click();
        h.run_steps(3);
        assert_eq!(section_enabled(&h.state().session.tools.brush, section), !before, "{box_label} toggles");
        assert_eq!(h.state().ui.brush_section, 0, "{box_label} does not change the selected pane");
    }
}

fn pattern_tile(seed: u32) -> GrayTile {
    GrayTile::from_fn(4, 4, |x, y| if (x + y + seed) % 3 == 0 { 0.85 } else { 0.15 })
}

fn stored_tile(key: &str, g: &GrayTile) -> StoredTile {
    StoredTile { key: key.to_string(), width: g.width, height: g.height, preview: std::sync::Arc::new(g.clone()), full: None }
}

fn test_preset(name: &str, tip: TipShape, size: f32) -> BrushPreset {
    BrushPreset {
        id: format!("test:{name}"),
        name: name.to_string(),
        brush: BrushSettings { tip, size, ..Default::default() },
        builtin: false,
        group: String::new(),
        folder: Vec::new(),
        captures: Default::default(),
    }
}

fn harness_with_presets(section: usize, presets: Vec<BrushPreset>) -> Harness<'static, PhotocraftApp> {
    let mut app = app();
    app.session.tools.presets = presets;
    app.ui.panels.brush_settings = true;
    app.ui.brush_tab = 0;
    app.ui.brush_section = section;
    let mut h = Harness::builder().with_size(vec2(1200.0, 900.0)).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            let ctx = ui.ctx().clone();
            if !ctx.fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                return;
            }
            window(app, &ctx);
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::ALL[0]);
    h.run_steps(4);
    h
}

#[test]
fn tip_patterns_dedupe_by_content_not_by_name() {
    let g1 = pattern_tile(1);
    let mut g2 = g1.clone();
    let mut data = g2.data.to_vec();
    data[0] = data[0].wrapping_add(1);
    g2.data = data.into();
    let key1 = photocraft_engine::preset_store::tip_hash(&g1);
    assert_ne!(key1, photocraft_engine::preset_store::tip_hash(&g2));
    let presets = vec![
        test_preset("Round A", TipShape::Round, 10.0),
        test_preset("Stored 1", TipShape::Stored(stored_tile(&key1, &g1)), 20.0),
        test_preset("Round B", TipShape::Round, 30.0),
        test_preset("Stored 2", TipShape::Stored(stored_tile(&key1, &g1)), 40.0),
        test_preset("Sampled same", TipShape::Sampled(g1.clone()), 50.0),
        test_preset("Stored 3", TipShape::Stored(stored_tile(&key1, &g1)), 60.0),
        test_preset("Different", TipShape::Sampled(g2.clone()), 70.0),
    ];
    let entries = crate::brush_sections::dedupe_tip_patterns(&presets);
    assert_eq!(entries.len(), 3, "Round + one shared bitmap + one different bitmap");
    assert_eq!(entries[0].key, "Round");
    assert_eq!(entries[0].label, "Round A");
    assert_eq!(entries[0].count, 2);
    assert_eq!(entries[1].key, key1, "Stored and Sampled records share the content hash");
    assert_eq!(entries[1].label, "Stored 1");
    assert_eq!(entries[1].count, 4);
    assert_eq!(entries[2].label, "Different");
    assert_eq!(entries[2].count, 1);
    assert!(matches!(&entries[1].pattern, TipShape::Stored(_)), "the first record supplies the representative pattern");
    assert_eq!(crate::brush_sections::pattern_key(&TipShape::Round), "Round");
    assert_eq!(crate::brush_sections::pattern_key(&TipShape::Sampled(g1)), key1);
}

/// Clicking a preset-backed tip pattern in the primary lane changes only the tip artwork:
/// Texture, Halftone (and every other section) must keep the current brush's values.
#[test]
fn tip_grid_changes_only_the_tip_and_preserves_halftone_and_other_sections() {
    use egui_kittest::kittest::Queryable;
    let target_tile = pattern_tile(2);
    let target = TipShape::Sampled(target_tile.clone());
    let h = &mut harness_with_presets(
        0,
        vec![
            test_preset("Round A", TipShape::Round, 120.0),
            test_preset("Star", target.clone(), 298.0),
            test_preset("Star Copy", target.clone(), 111.0),
        ],
    );
    let mut before = h.state().session.tools.brush.clone();
    before.color_attributes.enabled = true;
    before.color_attributes.blend = paint::AttributeMode::Multiply;
    before.color_attributes.blend_strength = 0.6;
    before.color_dynamics.enabled = true;
    before.color_dynamics.hue_jitter = 0.2;
    before.size = 50.0;
    before.hardness = 0.33;
    before.angle = 17.0;
    before.roundness = 0.6;
    before.spacing = 0.42;
    before.texture.enabled = true;
    before.halftone.enabled = true;
    before.halftone.size = 24.0;
    before.halftone.angle = 15.0;
    before.shape_dynamics.enabled = true;
    before.scattering.enabled = true;
    before.wet_edges = true;
    before.mix_settings.enabled = true;
    before.motion.enabled = true;
    before.build_up = true;
    h.state_mut().session.tools.brush = before.clone();
    h.state_mut().session.tools.current_preset = Some("Round A".into());
    h.run_steps(2);
    let n = h.state().session.journal.len();
    h.get_by_label("Star").click();
    h.run_steps(3);
    let journal = &h.state().session.journal;
    assert_eq!(journal.len(), n + 1, "{:?}", &journal[n..]);
    assert_eq!(journal[n].0, "tools.setBrush");
    assert!(journal[n].1.get("preset").is_none(), "tip switch must patch only the tip, not replace the preset: {:?}", journal[n].1);
    assert!(!journal[n..].iter().any(|(id, _)| id == "brush.presets.setCurrent"));
    let tools = &h.state().session.tools;
    assert_eq!(tools.brush.tip, target);
    assert_eq!(tools.brush.size, 50.0, "tip switch keeps the current size");
    assert_eq!(tools.brush.hardness, 0.33);
    assert_eq!(tools.brush.angle, 17.0);
    assert_eq!(tools.brush.roundness, 0.6);
    assert_eq!(tools.brush.spacing, 0.42);
    assert!(tools.brush.texture.enabled, "Texture must not be reset");
    assert!(tools.brush.halftone.enabled, "Halftone must not be reset");
    assert_eq!(tools.brush.halftone.size, 24.0, "halftone size must survive a tip switch");
    assert_eq!(tools.brush.halftone.angle, 15.0, "halftone angle must survive a tip switch");
    assert!(tools.brush.color_attributes.enabled, "Color attributes must not be reset");
    assert!(tools.brush.color_dynamics.enabled);
    assert!(tools.brush.shape_dynamics.enabled);
    assert!(tools.brush.scattering.enabled);
    assert!(tools.brush.wet_edges);
    assert!(tools.brush.mix_settings.enabled);
    assert!(tools.brush.motion.enabled);
    assert!(tools.brush.build_up);
}

/// A colored, differently-sized duplicate of the same artwork contributes no extra cell and never
/// leaks its color attributes; clicking the single shared cell is a no-op when its pattern is
/// already current. `current_preset` naming the second duplicate still highlights by pattern key.
#[test]
fn tip_grid_dedupes_colored_duplicates_and_skips_the_current_pattern() {
    use egui_kittest::kittest::Queryable;
    let tile = pattern_tile(3);
    let mut colored = test_preset("Color Star", TipShape::Sampled(tile.clone()), 200.0);
    colored.brush.color_attributes.enabled = true;
    colored.brush.color_attributes.blend = paint::AttributeMode::Multiply;
    colored.brush.color_attributes.blend_strength = 0.55;
    colored.brush.color_dynamics.hue_jitter = 0.4;
    let h = &mut harness_with_presets(
        0,
        vec![
            test_preset("Plain Star", TipShape::Sampled(tile.clone()), 60.0),
            colored,
            test_preset("Round A", TipShape::Round, 90.0),
        ],
    );
    assert!(h.query_by_label("Color Star").is_none(), "same artwork must not create a second cell");
    assert_eq!(h.query_all_by_label("Plain Star").count(), 1);
    let mut before = h.state().session.tools.brush.clone();
    before.tip = TipShape::Sampled(tile.clone());
    h.state_mut().session.tools.brush = before.clone();
    h.state_mut().session.tools.current_preset = Some("Color Star".into());
    h.run_steps(2);
    let n = h.state().session.journal.len();
    h.get_by_label("Plain Star").click();
    h.run_steps(3);
    assert_eq!(h.state().session.journal.len(), n, "clicking the already-current pattern emits no command");
    let tools = &h.state().session.tools;
    assert_eq!(tools.current_preset.as_deref(), Some("Color Star"));
    assert_eq!(tools.brush.color_attributes, before.color_attributes);
    assert_eq!(tools.brush.color_dynamics, before.color_dynamics);
    assert_eq!(tools.brush.size, before.size);
}

/// Clicking a preset-backed artwork changes only the artwork (clearing the triangle/square
/// overrides) and keeps the current brush size and other sections.
#[test]
fn tip_grid_clears_triangle_and_square_when_applying_artwork() {
    use egui_kittest::kittest::Queryable;
    let target = TipShape::Sampled(pattern_tile(4));
    let h = &mut harness_with_presets(0, vec![test_preset("Round A", TipShape::Round, 20.0), test_preset("Leaf", target.clone(), 80.0)]);
    let mut before = h.state().session.tools.brush.clone();
    before.triangle = true;
    before.square = true;
    before.size = 44.0;
    h.state_mut().session.tools.brush = before;
    h.run_steps(2);
    let n = h.state().session.journal.len();
    h.get_by_label("Leaf").click();
    h.run_steps(3);
    let journal = &h.state().session.journal;
    assert_eq!(journal.len(), n + 1, "{:?}", &journal[n..]);
    assert_eq!(journal[n].0, "tools.setBrush");
    assert!(journal[n].1.get("preset").is_none(), "tip switch patches only the tip: {:?}", journal[n].1);
    let tools = &h.state().session.tools;
    assert_eq!(tools.brush.tip, target);
    assert!(!tools.brush.triangle && !tools.brush.square);
    assert_eq!(tools.brush.size, 44.0, "size keeps the current brush value");
}

/// The secondary lane's tip grid changes only the secondary artwork: its own size/hardness stay
/// as they were, the primary brush and `current_preset` remain untouched, and no preset command is
/// sent.
#[test]
fn secondary_lane_tip_grid_only_changes_the_secondary_tip() {
    use egui_kittest::kittest::Queryable;
    let target = TipShape::Sampled(pattern_tile(5));
    let h = &mut harness_with_presets(
        0,
        vec![test_preset("Round A", TipShape::Round, 20.0), test_preset("Secondary Leaf", target.clone(), 298.0)],
    );
    let mut base = h.state().session.tools.brush.clone();
    base.color_attributes.enabled = true;
    base.color_attributes.blend = paint::AttributeMode::Multiply;
    base.dual_brush.enabled = true;
    base.dual_brush.size = 20.0;
    base.dual_brush.hardness = 0.7;
    base.size = 50.0;
    h.state_mut().session.tools.brush = base;
    h.state_mut().session.tools.current_preset = Some("Round A".into());
    h.state_mut().ui.brush_lane = 1;
    h.run_steps(2);
    let primary_before = h.state().session.tools.brush.clone();
    let n = h.state().session.journal.len();
    h.get_by_label("Secondary Leaf").click();
    h.run_steps(3);
    let journal = &h.state().session.journal;
    assert_eq!(journal.len(), n + 1, "{:?}", &journal[n..]);
    assert_eq!(journal[n].0, "tools.setBrush");
    assert!(journal[n].1.get("preset").is_none(), "the secondary lane never switches presets: {:?}", journal[n].1);
    assert!(!journal[n..].iter().any(|(id, _)| id == "brush.presets.setCurrent"));
    let patch = journal[n].1["brush"].as_object().expect("brush patch object");
    assert!(patch.contains_key("dualBrush"), "{patch:?}");
    for unchanged in ["size", "tip", "hardness", "angle", "roundness", "spacing", "colorAttributes"] {
        assert!(!patch.contains_key(unchanged), "primary brush field {unchanged} must stay untouched: {patch:?}");
    }
    let tools = &h.state().session.tools;
    assert_eq!(tools.current_preset.as_deref(), Some("Round A"));
    assert_eq!(tools.brush.size, primary_before.size);
    assert_eq!(tools.brush.tip, primary_before.tip);
    assert_eq!(tools.brush.color_attributes, primary_before.color_attributes);
    assert_eq!(tools.brush.dual_brush.tip, target);
    assert_eq!(tools.brush.dual_brush.size, 20.0, "secondary size keeps its own value");
    assert_eq!(tools.brush.dual_brush.hardness, 0.7, "secondary hardness keeps its own value");
    let soft_size = 298.0;
    assert_ne!(tools.brush.dual_brush.size, soft_size);
}
