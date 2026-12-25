//! Which on-screen surfaces own the pointer while a canvas lies underneath.
//!
//! A canvas widget covers its whole rectangle, and egui keeps reporting it as hovered (and, while
//! a drag is active, as the dragged widget) even when the pointer is over a panel drawn above it.
//! Canvas tool cursors must not be set there: over any panel the pointer is the system arrow again
//! (or whatever cursor a panel widget asks for). This module is the single answer to "is this
//! screen point on a panel?":
//!
//! - **Areas** (`egui::Window`, menus, popups, dialogs, the document tab strip, the status bar,
//!   craft-ui floating panel frames, task bars…) register their own rect in egui's area table and
//!   are found with [`egui::Context::layer_id_at`]. A modal dialog's backdrop layer covers the whole
//!   viewport, so that layer is ignored here and dialogs mark their content rects instead — the free
//!   canvas under a dialog keeps its pan/zoom cursor.
//! - **Same-layer panels** (the floating tool-options/rail palettes and panel cards, dialogs, the
//!   rulers and scrollbars inside the canvas panel) draw with `new_child`/painters in the canvas's
//!   own layer, where there is no Area to find. They call [`mark`] with their screen rect while
//!   drawing; `layer_id_at` and the mark table both keep one pass of history, matching egui's own
//!   hit test (a panel that pops up under a stationary pointer is seen by the end-of-pass guard).

use std::collections::HashMap;

use egui::{Context, Id, LayerId, Order, Pos2, Rect, ViewportId};

/// How many passes a marked rect stays valid. egui's own hit test uses the previous pass; keeping
/// two lets a discard pass (or a repaint that skips the panel host) not expose the canvas for a
/// frame, without keeping stale rects after a panel closes for good.
const KEEP_PASSES: u64 = 2;

#[derive(Clone, Default)]
struct PanelRects {
    /// Panel rects of each viewport, each stamped with that viewport's pass number.
    viewports: HashMap<ViewportId, Vec<(Rect, u64)>>,
}

fn key() -> Id {
    Id::unique("photocraft-pointer-guard-panels")
}

/// Record a panel's screen rect for this pass. Call while drawing the panel, in global coordinates.
pub(crate) fn mark(ctx: &Context, rect: Rect) {
    if !(rect.is_finite() && rect.is_positive()) {
        return;
    }
    let viewport = ctx.viewport_id();
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let all = d.get_temp_mut_or_default::<PanelRects>(key());
        let rects = all.viewports.entry(viewport).or_default();
        rects.retain(|(_, stamp)| *stamp + KEEP_PASSES >= pass);
        if let Some((_, stamp)) = rects.iter_mut().find(|(r, _)| *r == rect) {
            *stamp = pass;
        } else {
            rects.push((rect, pass));
        }
    });
}

/// Whether `pos` (global screen coordinates) is on a panel surface of the current viewport.
pub(crate) fn over_panel(ctx: &Context, pos: Pos2) -> bool {
    if over_area_panel(ctx, pos) {
        return true;
    }
    let viewport = ctx.viewport_id();
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| {
        d.get_temp::<PanelRects>(key()).is_some_and(|all| {
            all.viewports.get(&viewport).is_some_and(|rects| rects.iter().any(|(rect, stamp)| *stamp + KEEP_PASSES >= pass && rect.contains(pos)))
        })
    })
}

/// Whether the current pointer position is on a panel surface.
pub(crate) fn pointer_over_panel(ctx: &Context) -> bool {
    ctx.input(|i| i.pointer.hover_pos()).is_some_and(|p| over_panel(ctx, p))
}

fn over_area_panel(ctx: &Context, pos: Pos2) -> bool {
    let Some(layer) = ctx.layer_id_at(pos) else { return false };
    // The root background layer is the canvas's own layer; it spans the whole viewport and is
    // always registered, so it only means "not over any area".
    if layer == LayerId::background() {
        return false;
    }
    // Tooltips and debug overlays never own the pointer. Our painted tool cursors
    // (`icons::cursor`, turn arrows, handle cursors) are non-interactive Tooltip areas.
    if !matches!(layer.order, Order::Background | Order::Middle | Order::Foreground) {
        return false;
    }
    // A modal dialog's backdrop layer covers the whole viewport. Its content rects are marked in
    // `dialogs::show`, so the free canvas around the dialog keeps its pan/zoom/eyedropper cursor.
    if ctx.memory(|m| m.top_modal_layer()) == Some(layer) {
        return false;
    }
    true
}
