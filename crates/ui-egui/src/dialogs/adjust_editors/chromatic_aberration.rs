//! 色散 (chromatic aberration) properties: how far the red and blue channels ride apart, how
//! hard edges and the canvas rim push them further, and the blur along the same axis. C3 keeps
//! this as its own adjustment kind, so it is its own layer here too.

use super::basic::sliders;
use super::{Edit, EditorCx, Value};

pub(super) fn chromatic_aberration(ui: &mut egui::Ui, v: &mut Value, _cx: &EditorCx) -> Edit {
    sliders(
        ui,
        v,
        &[
            ("strength", "Strength", 0.0, 100.0, 35.0, "%", None),
            ("edgeSharpen", "Edge Sharpen", 0.0, 100.0, 40.0, "%", None),
            ("angle", "Angle", -180.0, 180.0, 0.0, "°", None),
            ("cornerBoost", "Corner Boost", 0.0, 500.0, 0.0, "", None),
            ("dynamicBlur", "Dynamic Blur", 0.0, 100.0, 0.0, "%", None),
        ],
    )
}
