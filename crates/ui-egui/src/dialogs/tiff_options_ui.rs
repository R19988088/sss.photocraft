//! TIFF save answers: Image Compression (None, LZW, ZIP), Save Image Pyramid, Save Transparency
//! and whether the document's layers are kept (#8827).
//!
//! TIFF Options no longer opens on save: File › Save, Save As and Save a Copy write a TIFF
//! straight away with LZW compression and the document's full layer stack, adjustment and fill
//! layers included ([`TiffChoice::automatic`]). Scripts can still pass `tiffCompression`,
//! `tiffTransparency`, `tiffPyramid` or `tiffLayers` to choose other answers.

use photocraft_codecs::TiffCompression;
use serde_json::Value;

use crate::ExportSettings;

/// A TIFF answer, from a command's params or the automatic save default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TiffChoice {
    pub compression: TiffCompression,
    /// Save Transparency; `None` for the default (see [`ExportSettings::tiff_transparency`]).
    pub transparency: Option<bool>,
    /// Save Image Pyramid.
    pub pyramid: bool,
    /// `Some(false)`: "Discard Layers and Save a Copy". `None` keeps what the save would do.
    pub layers: Option<bool>,
}

impl TiffChoice {
    /// The answer a TIFF save takes without asking: LZW compression, with the document's full
    /// layers kept (adjustment and fill layers included).
    pub fn automatic() -> Self {
        TiffChoice { compression: TiffCompression::Lzw, layers: Some(true), ..Default::default() }
    }

    /// `settings` writing this choice.
    pub fn apply(self, settings: ExportSettings) -> ExportSettings {
        ExportSettings {
            tiff_compression: self.compression,
            tiff_transparency: self.transparency,
            tiff_pyramid: self.pyramid,
            tiff_layers: self.layers.unwrap_or(settings.tiff_layers),
            ..settings
        }
    }

    /// Adds `tiffCompression`, and `tiffTransparency` and `tiffPyramid` when set, to a recorded
    /// save step, so replaying it writes the same TIFF. `tiffLayers` is recorded by the save itself.
    pub fn record(self, step: &mut Value) {
        step["tiffCompression"] = compression_name(self.compression).into();
        if let Some(t) = self.transparency {
            step["tiffTransparency"] = t.into();
        }
        if self.pyramid {
            step["tiffPyramid"] = true.into();
        }
    }
}

/// The `tiffCompression` name of `c` (PackBits, which a script can't choose, as none).
pub fn compression_name(c: TiffCompression) -> &'static str {
    match c {
        TiffCompression::Lzw => "lzw",
        TiffCompression::Deflate => "zip",
        TiffCompression::None | TiffCompression::PackBits => "none",
    }
}

/// The TIFF answers a command or control call gives (`tiffCompression`, `tiffTransparency`,
/// `tiffPyramid`, `tiffLayers`), which override the automatic default. None given: `None`. A bad
/// value is an error, as in the engine's saves.
pub fn choice_param(params: &Value, cmd: &str) -> Result<Option<TiffChoice>, String> {
    use photocraft_engine::file_cmds::{tiff_bool_param, tiff_compression_param};
    let compression = tiff_compression_param(params, cmd).map_err(|e| e.to_string())?;
    let transparency = tiff_bool_param(params, "tiffTransparency", cmd).map_err(|e| e.to_string())?;
    let pyramid = tiff_bool_param(params, "tiffPyramid", cmd).map_err(|e| e.to_string())?;
    let layers = match params.get("tiffLayers") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(v) => return Err(format!("{cmd}: `tiffLayers` must be true or false, got {v}")),
    };
    let any = compression.is_some() || transparency.is_some() || pyramid.is_some() || layers.is_some();
    Ok(any.then(|| TiffChoice { compression: compression.unwrap_or_default(), transparency, pyramid: pyramid.unwrap_or(false), layers }))
}

/// `true` when `path` is a TIFF name (`.tif` / `.tiff`).
pub fn is_tiff_path(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.rsplit_once('.').is_some_and(|(stem, ext)| !stem.is_empty() && (ext.eq_ignore_ascii_case("tif") || ext.eq_ignore_ascii_case("tiff")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tiff_names() {
        assert!(is_tiff_path("a.tif"));
        assert!(is_tiff_path("dir/sub/a.TIFF"));
        assert!(is_tiff_path("C:\\x\\y.tiff"));
        assert!(!is_tiff_path("a.tif.psd"));
        assert!(!is_tiff_path(".tif"));
        assert!(!is_tiff_path("tif"));
        assert!(!is_tiff_path("a.png"));
    }

    #[test]
    fn choice_params() {
        assert_eq!(choice_param(&json!({}), "file.saveAs"), Ok(None));
        assert_eq!(choice_param(&json!({"tiffCompression": null, "tiffPyramid": null}), "file.saveAs"), Ok(None));
        assert_eq!(
            choice_param(&json!({"tiffCompression": "lzw"}), "file.saveAs"),
            Ok(Some(TiffChoice { compression: TiffCompression::Lzw, ..Default::default() }))
        );
        assert_eq!(
            choice_param(&json!({"tiffTransparency": false, "tiffPyramid": true, "tiffLayers": false}), "file.saveAs"),
            Ok(Some(TiffChoice { compression: TiffCompression::None, transparency: Some(false), pyramid: true, layers: Some(false) }))
        );
        for bad in [
            json!({"tiffCompression": "jpeg"}),
            json!({"tiffCompression": 1}),
            json!({"tiffTransparency": "yes"}),
            json!({"tiffTransparency": 1}),
            json!({"tiffPyramid": [true]}),
            json!({"tiffLayers": "false"}),
        ] {
            assert!(choice_param(&bad, "file.saveAs").is_err(), "{bad}");
        }
    }

    #[test]
    fn recorded_steps_replay_the_same_answer() {
        for choice in [
            TiffChoice::default(),
            TiffChoice { compression: TiffCompression::Deflate, transparency: Some(true), pyramid: true, layers: None },
            TiffChoice { compression: TiffCompression::Lzw, transparency: Some(false), pyramid: false, layers: None },
        ] {
            let mut step = json!({"path": "a.tif"});
            choice.record(&mut step);
            assert_eq!(choice_param(&step, "file.saveAs"), Ok(Some(choice)), "{step}");
        }
    }

    #[test]
    fn apply_sets_the_export_settings() {
        let base = ExportSettings::default();
        let s = TiffChoice { compression: TiffCompression::Deflate, transparency: Some(false), pyramid: true, layers: Some(false) }.apply(base.clone());
        assert_eq!((s.tiff_compression, s.tiff_transparency, s.tiff_pyramid, s.tiff_layers), (TiffCompression::Deflate, Some(false), true, false));
        let io = s.io_options();
        assert_eq!(
            (io.encode.tiff_compression, io.tiff_transparency, io.encode.tiff_pyramid, io.tiff_layers),
            (TiffCompression::Deflate, Some(false), true, false)
        );
        // No layers answer keeps what the save would do.
        assert!(TiffChoice::default().apply(base).tiff_layers);
    }

    #[test]
    fn automatic_choice_is_lzw_with_layers_kept() {
        let c = TiffChoice::automatic();
        assert_eq!(c, TiffChoice { compression: TiffCompression::Lzw, transparency: None, pyramid: false, layers: Some(true) });
        let s = c.apply(ExportSettings::default());
        assert_eq!((s.tiff_compression, s.tiff_layers, s.tiff_pyramid, s.tiff_transparency), (TiffCompression::Lzw, true, false, None));
        let mut step = json!({"path": "a.tif"});
        c.record(&mut step);
        assert_eq!(step, json!({"path": "a.tif", "tiffCompression": "lzw"}));
    }
}