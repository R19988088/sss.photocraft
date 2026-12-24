//! The user-facing prompts that every complete language must translate.
//!
//! These are the dialog questions, tool refusals and alerts a user runs into while working
//! (rasterize prompts, painting-tool refusals, SSSP layer notice, alert and status messages). They
//! are often produced through variables, constants or format templates, so `cargo xtask
//! i18n-coverage` cannot see all of them from the source text alone; this list is the single
//! source of truth for both the `--strict` coverage check and the
//! `prompt_keys_are_translated_in_every_complete_language` guard test.
//!
//! Adding a prompt here means adding its translation to every `complete_menus` catalog (all 33
//! languages; `hi` is the deliberately incomplete catalog). Keep the strings byte-for-byte equal
//! to the English source keys used in code (`tl!("…")`) and in the `*.tsv` catalogs.

/// English source keys of the prompts every `complete_menus` language must carry.
pub const PROMPT_KEYS: &[&str] = &[
    // Rasterize prompts — `dialogs/rasterize_prompt.rs` (`Kind::message`).
    "This type layer must be rasterized before proceeding. Its text will no longer be editable. Rasterize the type?",
    "This shape layer must be rasterized before proceeding. It will no longer be editable as a shape. Rasterize the shape?",
    "This smart object must be rasterized before proceeding. Edit Contents will no longer be available. Rasterize the smart object?",
    "This fill layer must be rasterized before proceeding. Its fill content will no longer be editable. Rasterize the layer?",
    // Painting-tool refusals — `tools/brush_refusal.rs` (`HIDDEN`, `LOCKED`, `GROUP`).
    "Could not use the {tool} because the target layer is hidden.",
    "Could not use the {tool} because the layer is locked.",
    "Could not use the {tool} because the pixels in a group cannot be edited without merging the group.",
    // SSSP layer retained on PSD export — `panels/layer_row_ui.rs`.
    "Only an SSSP project keeps this layer: PSD has no 网点 adjustment",
    // Alerts and status messages.
    "No pixels are selected.",
    "Nothing to paste: the clipboard holds no image",
    "This adjustment ({key}) is kept as imported and can't be edited yet.",
    "No custom shape \"{name}\": pick one in the options bar or Window › Shapes",
    "Could not straighten the layer because the target layer is hidden.",
    "Could not encode the brush preset pack",
];

#[cfg(test)]
mod tests {
    use super::PROMPT_KEYS;

    /// The list is what `cargo xtask i18n-coverage --strict` reads from the source text: every
    /// entry must be a single-line literal (no embedded newlines or tabs that would need escaping
    /// in a TSV row) and unique.
    #[test]
    fn prompt_keys_are_unique_single_line_literals() {
        let mut seen = std::collections::HashSet::new();
        for key in PROMPT_KEYS {
            assert!(!key.is_empty(), "empty prompt key");
            assert!(!key.contains('\n') && !key.contains('\r') && !key.contains('\t'), "not single-line: {key:?}");
            assert!(seen.insert(*key), "duplicate prompt key: {key:?}");
        }
    }
}