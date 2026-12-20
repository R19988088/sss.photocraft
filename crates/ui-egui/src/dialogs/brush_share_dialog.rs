//! The Brushes panel's ☰ checklist dialogs: Share (export selected presets of the shown group as a
//! `.pcpresets` preset pack) and Import (pick a brush file, then import the selected presets of the
//! whole file into the brush library). Both list every preset of the group, all checked by default,
//! with one wide button that exports/imports all selected presets.
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::{PhotocraftApp, state::DialogKind, theme::Tokens, widgets};

const MARK: &str = "__brushPack";
const LIST_H: f32 = 260.0;
/// Width of the group picker in Share Brushes' title band.
const TITLE_SELECTOR_W: f32 = 174.0;

/// Every brush group the Share dialog can export, in Brushes-panel order with each preset's name.
fn export_groups(app: &PhotocraftApp) -> Vec<(String, Vec<String>)> {
    let presets = &app.session.tools.presets;
    crate::brush_panel::grouped_presets(presets)
        .into_iter()
        .map(|(label, indices)| (label, indices.into_iter().map(|i| presets[i].name.clone()).collect()))
        .collect()
}

/// "<group> · <n> presets", using the shared plural for the count half.
fn group_count_label(label: &str, n: usize) -> String {
    let count = crate::i18n::fmt(
        &crate::i18n::trn(crate::i18n::current(), n as u64, "{n} preset", "{n} presets"),
        &[("n", &n.to_string())],
    );
    format!("{label} · {count}")
}

/// Where Share Brushes' group picker sits in the dialog title band: at the right, left of the
/// close box.
pub fn title_selector_rect(fields: &Map<String, Value>, max_right: f32, close_rect: Option<egui::Rect>, centre_y: f32) -> Option<egui::Rect> {
    if !owns(fields) || mode(fields) != "export" {
        return None;
    }
    let right = close_rect.map_or(max_right, |close| close.left() - 8.0);
    Some(egui::Rect::from_min_size(egui::pos2(right - TITLE_SELECTOR_W, centre_y - 12.0), egui::vec2(TITLE_SELECTOR_W, 24.0)))
}

/// The Share dialog's title-band group picker: a dropdown showing "<group> · <n> presets" that
/// switches the checklist and the exported pack to any brush group in the library.
pub fn title_selector(app: &PhotocraftApp, ui: &mut egui::Ui, rect: egui::Rect, fields: &mut Map<String, Value>) {
    let groups = export_groups(app);
    let current = fields.get("groupLabel").and_then(Value::as_str).unwrap_or_default().to_string();
    let n = strings(fields, "names").len();
    let label = group_count_label(&current, n);
    let mut chosen: Option<(String, Vec<String>)> = None;
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
    let parent_layer = child.layer_id();
    let combo = crate::widgets::combo_list(&mut child, "brush-share-group", label, TITLE_SELECTOR_W, egui::PopupCloseBehavior::CloseOnClick, |ui| {
        crate::press_menu::above_parent_ui(parent_layer, ui);
        for (group, names) in &groups {
            let row = group_count_label(group, names.len());
            if ui.selectable_label(*group == current, row).clicked() {
                chosen = Some((group.clone(), names.clone()));
            }
        }
    });
    let _ = combo.response.accessible_name(tl!("Brush group"));
    if let Some((group, names)) = chosen {
        let count = names.len();
        fields.insert("groupLabel".into(), json!(group));
        fields.insert("names".into(), json!(names));
        fields.insert("checked".into(), json!(vec![true; count]));
    }
}

pub fn owns(fields: &Map<String, Value>) -> bool {
    fields.contains_key(MARK)
}

fn mode(f: &Map<String, Value>) -> &str {
    f.get("mode").and_then(Value::as_str).unwrap_or("export")
}

fn strings(f: &Map<String, Value>, key: &str) -> Vec<String> {
    f.get(key).and_then(Value::as_array).map(|a| a.iter().map(|v| v.as_str().unwrap_or_default().to_string()).collect()).unwrap_or_default()
}

fn checks(f: &Map<String, Value>, n: usize) -> Vec<bool> {
    let stored = f.get("checked").and_then(Value::as_array);
    (0..n).map(|i| stored.and_then(|a| a.get(i)).and_then(Value::as_bool).unwrap_or(true)).collect()
}

/// The group the Brushes panel is showing: its label and every preset name in it (in panel order).
fn shown_group(app: &PhotocraftApp) -> Option<(String, Vec<String>)> {
    let presets = &app.session.tools.presets;
    let groups = crate::brush_panel::grouped_presets(presets);
    let remembered = app.ui.brushes_panel.group.as_str();
    let current = app.session.tools.current_preset.as_deref();
    let index = groups
        .iter()
        .position(|(g, _)| g == remembered)
        .or_else(|| {
            current.and_then(|name| groups.iter().position(|(_, items)| items.iter().any(|&i| presets[i].name.eq_ignore_ascii_case(name))))
        })
        .or_else(|| if groups.is_empty() { None } else { Some(0) })?;
    let (label, items) = &groups[index];
    Some((label.clone(), items.iter().map(|&i| presets[i].name.clone()).collect()))
}

/// Brushes panel ☰ › Share: list every preset of the group the panel shows, all checked.
pub fn open_export(app: &mut PhotocraftApp) {
    let Some((label, names)) = shown_group(app) else {
        app.ui.status_error = true;
        app.ui.status = tl!("No brush presets to share").to_string();
        return;
    };
    let mut fields = Map::new();
    fields.insert(MARK.into(), json!(true));
    fields.insert("mode".into(), json!("export"));
    fields.insert("__label".into(), json!("Share Brushes"));
    fields.insert("groupLabel".into(), json!(label));
    fields.insert("names".into(), json!(names));
    fields.insert("checked".into(), json!(vec![true; names_len(&fields)]));
    app.ui.open_dialog(DialogKind::Command, fields);
}

fn names_len(f: &Map<String, Value>) -> usize {
    f.get("names").and_then(Value::as_array).map(Vec::len).unwrap_or(0)
}

/// Brushes panel ☰ › Import: pick a brush file, read its presets, then list them for import.
pub fn open_import(app: &mut PhotocraftApp) {
    let exts: Vec<&str> = std::iter::once("pcpresets")
        .chain(std::iter::once("abr"))
        .chain(crate::preset_files_ui::BRUSH_FILE_EXTS.iter().copied())
        .chain(crate::preset_files_ui::BRUSH_IMAGE_EXTS.iter().copied())
        .collect();
    let result = app.pick_file_bytes_filtered(&exts, |app, name, bytes| {
        let file_name = Path::new(&name).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| name.clone());
        let stem = Path::new(&name)
            .file_stem()
            .map(|s| s.to_string_lossy().trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| tl!("Imported").to_string());
        let mut source = crate::preset_files_ui::source(&name, &bytes);
        source["fileName"] = json!(file_name);
        source["group"] = json!(stem);
        let ext = crate::preset_files_ui::ext(&name);
        if crate::preset_files_ui::BRUSH_IMAGE_EXTS.contains(&ext.as_str()) {
            let mut fields = Map::new();
            fields.insert(MARK.into(), json!(true));
            fields.insert("mode".into(), json!("image"));
            fields.insert("__label".into(), json!("Import Brushes"));
            fields.insert("source".into(), source);
            let preset_name = Path::new(&name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| stem.clone());
            fields.insert("names".into(), json!([preset_name]));
            fields.insert("checked".into(), json!([true]));
            app.ui.open_dialog(DialogKind::Command, fields);
            return Ok(Value::Null);
        }
        let inspected = app.run("brush.presets.inspectFile", source.clone())?;
        let presets = inspected.get("presets").and_then(Value::as_array).cloned().unwrap_or_default();
        if presets.is_empty() {
            return Err(tl!("No brush presets were found in this file").to_string());
        }
        let names: Vec<String> = presets.iter().map(|p| p.get("name").and_then(Value::as_str).unwrap_or_default().to_string()).collect();
        let folders: Vec<String> = presets
            .iter()
            .map(|p| {
                p.get("folder")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("/"))
                    .unwrap_or_default()
            })
            .collect();
        let mut fields = Map::new();
        fields.insert(MARK.into(), json!(true));
        fields.insert("mode".into(), json!("import"));
        fields.insert("__label".into(), json!("Import Brushes"));
        fields.insert("source".into(), source);
        fields.insert("format".into(), inspected.get("format").cloned().unwrap_or(json!("")));
        fields.insert("group".into(), inspected.get("group").cloned().unwrap_or(json!(stem)));
        fields.insert("names".into(), json!(names));
        fields.insert("folders".into(), json!(folders));
        fields.insert("checked".into(), json!(vec![true; names.len()]));
        app.ui.open_dialog(DialogKind::Command, fields);
        Ok(Value::Null)
    });
    if let Err(error) = result
        && error != crate::file_dialog::CANCELLED
    {
        app.ui.status = error;
        app.ui.status_error = true;
    }
}

/// The dialog body: header, scrollable checklist of every preset, and one wide action button.
pub fn body(_app: &PhotocraftApp, ui: &mut egui::Ui, f: &mut Map<String, Value>, interactive: bool) -> Option<bool> {
    let t = Tokens::get(ui.ctx());
    ui.set_min_width(360.0);
    let names = strings(f, "names");
    let folders = strings(f, "folders");
    let mut checked = checks(f, names.len());
    let mode = mode(f).to_string();
    let n = names.len();
    // Share shows the group in the title band's picker instead of a second header line.
    let header = match mode.as_str() {
        "export" => None,
        "image" => Some(tl!("Image tip as a new brush preset").to_string()),
        _ => {
            let format = f.get("format").and_then(Value::as_str).unwrap_or_default().to_string();
            let group = f.get("group").and_then(Value::as_str).unwrap_or_default().to_string();
            let line = crate::i18n::fmt(tl!("Format: {format} · {n} presets"), &[("format", &format), ("n", &n.to_string())]);
            if group.is_empty() { Some(line) } else { Some(format!("{line}  ·  {}", crate::i18n::fmt(tl!("Group: {group}"), &[("group", &group)]))) }
        }
    };
    if let Some(header) = header {
        ui.label(egui::RichText::new(header).color(t.text_dim).size(12.0));
        ui.add_space(6.0);
    }
    egui::ScrollArea::vertical().max_height(LIST_H).auto_shrink([false, true]).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 5.0;
        for (i, name) in names.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.checkbox(&mut checked[i], egui::RichText::new(name).color(t.text).size(12.5));
                if let Some(folder) = folders.get(i).filter(|s| !s.is_empty()) {
                    ui.label(egui::RichText::new(folder).color(t.text_dim).size(11.0));
                }
            });
        }
    });
    ui.add_space(6.0);
    widgets::hairline(ui);
    ui.add_space(8.0);
    let selected = checked.iter().filter(|c| **c).count();
    let all = n > 0 && selected == n;
    let count = selected.to_string();
    let label = match mode.as_str() {
        "export" if all => tl!("Export All").to_string(),
        "export" => crate::i18n::fmt(tl!("Export ({n})"), &[("n", &count)]),
        _ if all => tl!("Import All").to_string(),
        _ => crate::i18n::fmt(tl!("Import ({n})"), &[("n", &count)]),
    };
    let mut outcome = None;
    if ui.add_enabled_ui(selected > 0, |ui| widgets::primary_button(ui, &label, ui.available_width())).inner.clicked() {
        outcome = Some(true);
    }
    f.insert("checked".into(), json!(checked));
    if outcome.is_none() && interactive && selected > 0 && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        outcome = Some(true);
    }
    outcome
}

fn selected_names(f: &Map<String, Value>) -> Vec<String> {
    let names = strings(f, "names");
    let checked = checks(f, names.len());
    names.into_iter().zip(checked).filter(|(_, on)| *on).map(|(n, _)| n).collect()
}

fn selected_indices(f: &Map<String, Value>, n: usize) -> Vec<usize> {
    let checked = checks(f, n);
    checked.iter().enumerate().filter(|(_, on)| **on).map(|(i, _)| i).collect()
}

fn safe_stem(text: &str) -> String {
    let cleaned: String = text.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) || c.is_control() { '_' } else { c }).collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    if trimmed.is_empty() { "Brushes".into() } else { trimmed.to_string() }
}

/// Confirm: export the checked presets to a `.pcpresets` file, or import the checked presets.
pub fn confirm(app: &mut PhotocraftApp, f: &Map<String, Value>) -> Result<Value, String> {
    match mode(f) {
        "export" => {
            let names = selected_names(f);
            if names.is_empty() {
                return Err(tl!("Select at least one preset to export").to_string());
            }
            let count = names.len() as u64;
            let r = app.run(
                "edit.presets.exportImportPresets",
                json!({"action": "export", "kinds": ["brushes"], "includeBuiltins": true, "names": names, "container": true}),
            )?;
            // The `.pcpresets` pack is a ZIP (presets.json + images/*.png), passed back as base64.
            let bytes = r
                .get("bytes")
                .and_then(Value::as_str)
                .and_then(photocraft_engine::paint::tile::b64_decode)
                .ok_or_else(|| tl!("Could not encode the brush preset pack").to_string())?;
            let label = f.get("groupLabel").and_then(Value::as_str).unwrap_or("Brushes");
            let suggested = format!("{}.pcpresets", safe_stem(label));
            app.pick_save(&suggested, move |app, path| {
                std::fs::write(&path, &bytes).map_err(|e| format!("{path}: {e}"))?;
                let one = "Exported {n} brush to {file}";
                let other = "Exported {n} brushes to {file}";
                let message = crate::i18n::fmt(&crate::i18n::trn(crate::i18n::current(), count, one, other), &[("file", &path)]);
                app.ui.status_error = false;
                app.ui.status = message;
                Ok(json!({"path": path, "count": count}))
            })
        }
        "image" => {
            let mut p = f.get("source").cloned().unwrap_or(json!({}));
            p["select"] = json!(true);
            let r = app.run("brush.presets.importImage", p)?;
            let preset = r.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
            let file = f.get("source").and_then(|s| s.get("fileName")).and_then(Value::as_str).unwrap_or("image").to_string();
            app.ui.status_error = false;
            app.ui.status = crate::i18n::fmt(tl!("Imported brush {preset} from {file}"), &[("preset", &preset), ("file", &file)]);
            app.ui.panels.brush_settings = true;
            app.ui.brush_tab = 1;
            Ok(r)
        }
        _ => {
            let n = strings(f, "names").len();
            let selected = selected_indices(f, n);
            if selected.is_empty() {
                return Err(tl!("Select at least one preset to import").to_string());
            }
            let mut p = f.get("source").cloned().unwrap_or(json!({}));
            p["selected"] = json!(selected);
            p["select"] = json!(true);
            let r = app.run("brush.presets.importSelection", p)?;
            let count = r.get("count").and_then(Value::as_u64).unwrap_or(selected.len() as u64);
            let group = r.get("group").and_then(Value::as_str).unwrap_or_default().to_string();
            let one = "Imported {n} brush from {group}";
            let other = "Imported {n} brushes from {group}";
            app.ui.status_error = false;
            app.ui.status = crate::i18n::fmt(&crate::i18n::trn(crate::i18n::current(), count, one, other), &[("group", &group)]);
            app.ui.brushes_panel.group = group;
            Ok(r)
        }
    }
}