//! Photoshop's alerts when a painting tool can't paint (#11898): a press on a hidden target
//! layer, on a layer with Lock All, or with a group active (its pixels, not its mask) opens a
//! modal alert with OK instead of a status-bar message, and paints nothing. Only the tools whose
//! wording was measured have a name here ([`tool_name`]); the others keep today's status bar.

use serde_json::json;

use crate::PhotocraftApp;
use crate::state::{DialogKind, Tool};

/// The alerts; `{tool}` is [`tool_name`].
pub const HIDDEN: &str = "Could not use the {tool} because the target layer is hidden.";
pub const LOCKED: &str = "Could not use the {tool} because the layer is locked.";
pub const GROUP: &str = "Could not use the {tool} because the pixels in a group cannot be edited without merging the group.";

/// The tool's name in the alerts, for every tool that paints on or moves the target layer.
/// Selection, navigation and vector tools return `None`: they never prompt about the target
/// layer being hidden, locked or a group's pixels.
pub fn tool_name(tool: Tool) -> Option<&'static str> {
    Some(match tool {
        Tool::Brush => tl!("brush tool"),
        Tool::Pencil => tl!("pencil tool"),
        Tool::MixerBrush => tl!("mixer brush tool"),
        Tool::ColorReplacement => tl!("color replacement tool"),
        Tool::Eraser => tl!("eraser tool"),
        Tool::BackgroundEraser => tl!("background eraser tool"),
        Tool::MagicEraser => tl!("magic eraser tool"),
        Tool::Remove => tl!("remove tool"),
        Tool::SpotHealing => tl!("spot healing brush tool"),
        Tool::Healing => tl!("healing brush tool"),
        Tool::CloneStamp => tl!("clone stamp tool"),
        Tool::PatternStamp => tl!("pattern stamp tool"),
        Tool::HistoryBrush => tl!("history brush tool"),
        Tool::ArtHistoryBrush => tl!("art history brush tool"),
        Tool::Blur => tl!("blur tool"),
        Tool::Sharpen => tl!("sharpen tool"),
        Tool::Smudge => tl!("smudge tool"),
        Tool::Dodge => tl!("dodge tool"),
        Tool::Burn => tl!("burn tool"),
        Tool::Sponge => tl!("sponge tool"),
        Tool::PaintBucket => tl!("paint bucket tool"),
        Tool::Gradient => tl!("gradient tool"),
        Tool::LassoFill => tl!("lasso fill tool"),
        Tool::EncloseFill => tl!("enclose fill tool"),
        Tool::Move => tl!("move tool"),
        Tool::Liquify => tl!("liquify tool"),
        _ => return None,
    })
}

/// Whether `tool` edits the target layer's pixels (so a group's pixels and Lock All refuse it).
/// The Move tool only needs a shown, movable layer.
fn paints_pixels(tool: Tool) -> bool {
    tool.is_brushlike() || matches!(tool, Tool::PaintBucket | Tool::Gradient | Tool::MagicEraser | Tool::LassoFill | Tool::EncloseFill)
}

/// The alert a press with `tool` gets, if any. `hidden` is the press-time hidden-target refusal
/// (`canvas::tool_input`), which this only words; the lock and the group are checked here. Lock
/// transparent pixels is no refusal, and a group's targeted mask paints.
pub fn alert(app: &PhotocraftApp, tool: Tool, hidden: bool) -> Option<String> {
    let name = tool_name(tool)?;
    let template = if hidden {
        tl!(HIDDEN)
    } else if !paints_pixels(tool) {
        return None;
    } else {
        let st = app.session.active()?;
        let layer = st.active_layer.and_then(|id| st.doc.layer(id))?;
        if crate::canvas::paint_target(app) != json!("pixels") {
            return None;
        }
        if layer.is_group() {
            tl!(GROUP)
        } else if st.doc.effective_locks(layer.id).all {
            tl!(LOCKED)
        } else {
            return None;
        }
    };
    Some(crate::i18n::fmt(template, &[("tool", name)]))
}

/// The alert for Free Transform (⌘T) starting on a hidden layer, with the tool's own name.
pub const TRANSFORM_TOOL: &str = "transform tool";

pub fn transform_hidden_alert() -> String {
    crate::i18n::fmt(tl!(HIDDEN), &[("tool", tl!(TRANSFORM_TOOL))])
}

/// Opens the alert: ordinary dialog state, listed by `ui.inspect` and closed by `ui.dialog.confirm`.
pub fn prompt(app: &mut PhotocraftApp, message: &str) {
    app.ui.open_dialog(DialogKind::Error, json!({ "message": message }).as_object().cloned().unwrap_or_default());
}

#[cfg(test)]
#[path = "../brush_refusal_alert_tests.rs"]
mod brush_refusal_alert_tests;
