//! 细节 (details) properties: chroma-only micro sharpening, clarity, dehaze, structure, the
//! centre-weighted clarity term and 浮雕 (emboss). C3 keeps this as its own adjustment kind
//! (`details`).

use super::basic::sliders;
use super::{Edit, EditorCx, Value};

pub(super) fn details(ui: &mut egui::Ui, v: &mut Value, _cx: &EditorCx) -> Edit {
    sliders(
        ui,
        v,
        &[
            // "Sharpen" (not the line art panel's "Sharpness" → 锐度) so the Chinese label is 锐化.
            ("sharpness", "Sharpen", -100.0, 100.0, 0.0, "%", None),
            ("clarity", "Clarity", -100.0, 100.0, 15.0, "%", None),
            ("dehaze", "Dehaze", -100.0, 100.0, 0.0, "%", None),
            ("structure", "Structure", -100.0, 100.0, 10.0, "%", None),
            ("center", "Center Weight", -100.0, 100.0, 0.0, "%", None),
            ("emboss", "Emboss", -100.0, 100.0, 0.0, "%", None),
        ],
    )
}
