//! Small font-menu samples, rendered by the same font database as document text.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, PoisonError};

use egui::{ColorImage, Rect, TextureHandle, TextureOptions, pos2, vec2};
use photocraft_color::{ColorMode, PixelFormat, SampleType};
use photocraft_doc::TextLayer;
use photocraft_engine::prefs::FontPreview;
use photocraft_geom::Affine;

/// Alef, lam, meem and ain: a face lacking any of them is not treated as an Arabic face.
const ARABIC_CORE: [char; 4] = ['\u{627}', '\u{644}', '\u{645}', '\u{639}'];
/// Short, recognisable, and joins letters, so it shows the face's shaping.
const ARABIC_SAMPLE: &str = "أبجد هوز";
/// The localized sample width and the sample height at the menu's medium (18 pt).
const WIDTH: f32 = 140.0;
const ARABIC_WIDTH: f32 = 72.0;
const GAP: f32 = 6.0;
const HEIGHT: f32 = 24.0;
/// The medium point size the widths above are measured at.
const MEDIUM: f32 = 18.0;
const CACHE_LIMIT: usize = 128;
const CACHE_ID: &str = "font-menu-previews";

/// A width or height measured at 18 pt, scaled to the sample's point size.
fn scaled(v: f32, size: f32) -> f32 {
    (v * size / MEDIUM).round()
}

/// The sample's `[width, height]` box for a point size: [`WIDTH`]×[`HEIGHT`] at 18 pt (the
/// menu's medium), proportional otherwise.
fn box_for(size: f32) -> [f32; 2] {
    [scaled(WIDTH, size), scaled(HEIGHT, size)]
}

/// The font menu's sample geometry for Preferences ▸ Type ▸ Font Preview Size: the sample's point
/// size and its sample box; `None` when the preview is off.
pub(crate) fn sample(preview: FontPreview) -> Option<(f32, [f32; 2])> {
    let size = match preview {
        FontPreview::Off => return None,
        FontPreview::Small => 14.0,
        FontPreview::Medium => MEDIUM,
        FontPreview::Large => 24.0,
        FontPreview::ExtraLarge => 32.0,
        FontPreview::Huge => 40.0,
    };
    Some((size, box_for(size)))
}

/// Family, display scale, the shared font database's generation (so a family installed or
/// fetched (served fonts) after its first miss gets a sample once it is available), the point
/// size and the sample phrase (the localized default or the user's committed custom text). Not the served catalog's generation:
/// a listed family has no sample until its fonts are registered, which moves the database's
/// generation, and keying on the catalog re-rendered every sample whenever it changed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Sample {
    Default(&'static str),
    Custom(Arc<str>),
}

impl Sample {
    fn text(&self) -> &str {
        match self {
            Sample::Default(s) => s,
            Sample::Custom(s) => s,
        }
    }
}

fn custom_sample_id() -> egui::Id {
    egui::Id::unique("font-menu-preview-sample-text")
}

/// The committed custom sample text from the preview banner, if any (an [`Arc`] so reading it
/// each frame is cheap; the rows' texture cache is keyed on it).
pub(crate) fn custom_sample(ctx: &egui::Context) -> Option<Arc<str>> {
    ctx.data(|d| d.get_temp(custom_sample_id()))
}

/// Commit the preview banner's custom sample text: blank restores the localized/English default.
/// Called only when the user confirms the edit (Enter), so the font rows re-render once instead
/// of on every keystroke; the old sample textures are dropped here.
pub(crate) fn set_custom_sample(ctx: &egui::Context, text: &str) {
    let text = text.trim();
    ctx.data_mut(|d| {
        if text.is_empty() {
            d.remove::<Arc<str>>(custom_sample_id());
        } else {
            d.insert_temp(custom_sample_id(), Arc::<str>::from(text));
        }
        d.remove::<Cache>(egui::Id::unique(CACHE_ID));
    });
}

fn effective_sample(ctx: &egui::Context, family: &str) -> Sample {
    match custom_sample(ctx) {
        Some(custom) => Sample::Custom(custom),
        None => Sample::Default(sample_for_family(family)),
    }
}

type Key = (String, u32, u64, u32, Sample);
#[derive(Clone)]
struct Samples {
    sample: TextureHandle,
    arabic: Option<TextureHandle>,
}
#[derive(Clone, Default)]
struct Cache(VecDeque<(Key, Option<Samples>)>);

struct SampleImages {
    sample: ColorImage,
    arabic: Option<ColorImage>,
}

fn in_arabic_script(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF)
}

/// The localized sample text, and the Arabic one for a face that covers Arabic as well. `chars`
/// is the face's ascending charmap. The sample is kept even when the face lacks some of its
/// glyphs: the layout renders those through the fallback stack (Microsoft YaHei on Windows).
/// An Arabic-language UI already shows Arabic text, so it gets no second Arabic sample.
fn sample_texts(sample: &str, chars: &[char]) -> (String, Option<&'static str>) {
    if sample.is_empty() {
        return (String::new(), None);
    }
    let has = |c: char| chars.binary_search(&c).is_ok();
    let arabic = !sample.chars().any(in_arabic_script)
        && ARABIC_CORE.into_iter().chain(ARABIC_SAMPLE.chars().filter(|c| !c.is_whitespace())).all(has);
    (sample.into(), arabic.then_some(ARABIC_SAMPLE))
}

/// Chinese characters (including a simplified-only character) a face must cover to be treated as
/// a Chinese face for the menu sample: its own localized preview text stays Chinese, while other
/// faces preview English characters instead of borrowing Microsoft YaHei's Chinese glyphs.
const CHINESE_PROBE: [char; 5] = ['多', '画', '速', '写', '这'];

fn is_chinese_charmap(chars: &[char]) -> bool {
    let has = |c: char| chars.binary_search(&c).is_ok();
    CHINESE_PROBE.into_iter().all(has)
}

fn is_chinese_family(family: &str) -> bool {
    type Cached = Option<(u64, HashMap<String, bool>)>;
    static CACHE: std::sync::Mutex<Cached> = std::sync::Mutex::new(None);
    let generation = photocraft_text::fonts::shared_generation();
    {
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.as_ref().is_none_or(|(g, _)| *g != generation) {
            *cache = Some((generation, HashMap::new()));
        }
        if let Some(value) = cache.as_ref().and_then(|(_, map)| map.get(family)).copied() {
            return value;
        }
    }
    let chinese = photocraft_text::try_shared().is_some_and(|engine| {
        let chars = engine.lock().unwrap_or_else(PoisonError::into_inner).fonts.charmap(family, 400, false);
        is_chinese_charmap(&chars)
    });
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if cache.as_ref().is_none_or(|(g, _)| *g != generation) {
        *cache = Some((generation, HashMap::new()));
    }
    if let Some((_, map)) = cache.as_mut() {
        map.insert(family.to_owned(), chinese);
    }
    chinese
}

/// The sample a family previews: Chinese faces use the UI language's localized phrase (中文下的
/// 「多画速写」等), every other face uses the English phrase instead of falling back to Chinese
/// glyphs from a system font.
pub(crate) fn sample_for_family(family: &str) -> &'static str {
    if is_chinese_family(family) { crate::i18n::font_sample() } else { crate::i18n::font_sample_for("en") }
}

/// Family a preview sample is shaped in: the listed family when its own charmap covers every
/// visible character of `text`, else Windows's default Chinese face Microsoft YaHei (when
/// installed) so localized samples on Latin-only fonts do not turn into missing glyphs; other
/// platforms leave the choice to the engine's system fallback stack.
fn preview_family(engine: &mut photocraft_text::TextEngine, family: &str, text: &str, chars: &[char]) -> String {
    let has = |c: char| c.is_whitespace() || chars.binary_search(&c).is_ok();
    if text.chars().all(has) {
        return family.to_owned();
    }
    #[cfg(target_os = "windows")]
    if engine.fonts.has_family("Microsoft YaHei") {
        return "Microsoft YaHei".to_owned();
    }
    family.to_owned()
}

fn render(engine: &mut photocraft_text::TextEngine, family: &str, text: &str, slot: f32, scale: u32, size: f32, right_align: bool) -> Option<ColorImage> {
    if text.is_empty() {
        return None;
    }
    let layer = TextLayer { text: text.into(), font_family: family.into(), size_pt: size * scale as f32, ..Default::default() };
    let layout = engine.layout(&layer, 72.0);
    let bounds = layout.bounds()?;
    let width = (slot as u32 * scale) as usize;
    let height = (scaled(HEIGHT, size) as u32 * scale) as usize;
    let x = if right_align { f64::from(width as f32 - bounds[2]) } else { f64::from(-bounds[0]) };
    let transform = Affine::translate(x, f64::from((height as f32 - (bounds[3] - bounds[1])) / 2.0 - bounds[1]));
    // Reject oversized ink before the rasterizer allocates a surface (malformed installed fonts).
    let ink = photocraft_text::render::ink_rect(&layout, &transform);
    if ink.is_empty() || ink.width() > width as u32 * 4 || ink.height() > height as u32 * 4 {
        return None;
    }
    let rendered = photocraft_text::render::rasterize(&layout, &transform, PixelFormat::new(ColorMode::Rgb, SampleType::U8, true), layer.antialias);
    let mut rgba = vec![[0u8; 4]; width * height];
    rendered.surface.read_rgba8_into(photocraft_geom::Rect::new(0, 0, width as i32, height as i32), &mut rgba);
    Some(ColorImage::from_rgba_unmultiplied([width, height], &rgba.into_iter().flat_map(|p| [255, 255, 255, p[3]]).collect::<Vec<_>>()))
}

fn images(engine: &mut photocraft_text::TextEngine, family: &str, sample: &str, scale: u32, size: f32) -> Option<SampleImages> {
    // Unknown/unreadable families keep their plain menu label, rather than a misleading fallback.
    if !engine.fonts.has_family(family) {
        return None;
    }
    let chars = engine.fonts.charmap(family, 400, false);
    let (text, arabic) = sample_texts(sample, &chars);
    let shown = preview_family(engine, family, &text, &chars);
    let latin = render(engine, &shown, &text, scaled(WIDTH, size), scale, size, true)?;
    let arabic = arabic.and_then(|t| {
        let fallback = preview_family(engine, family, t, &chars);
        render(engine, &fallback, t, scaled(ARABIC_WIDTH, size), scale, size, true)
    });
    Some(SampleImages { sample: latin, arabic })
}

fn key(ctx: &egui::Context, family: &str, size: f32, sample: &Sample) -> Key {
    let scale = ctx.pixels_per_point().ceil().clamp(1.0, 4.0) as u32;
    (family.to_owned(), scale, photocraft_text::fonts::shared_generation(), size as u32, sample.clone())
}

/// Width a row reserves for its samples: wider once a painted row showed the family covers
/// Arabic, so the label truncates before the samples. Never renders, so rows scrolled out of
/// view cost nothing.
pub(crate) fn slot_width(ctx: &egui::Context, family: &str, size: f32) -> f32 {
    let sample = effective_sample(ctx, family);
    let key = key(ctx, family, size, &sample);
    let arabic = ctx.data_mut(|d| {
        let cache = d.get_temp_mut_or_default::<Cache>(egui::Id::unique(CACHE_ID));
        cache.0.iter().any(|(k, samples)| k == &key && samples.as_ref().is_some_and(|s| s.arabic.is_some()))
    });
    if arabic { scaled(WIDTH, size) + GAP + scaled(ARABIC_WIDTH, size) } else { scaled(WIDTH, size) }
}

pub(crate) fn paint(ui: &egui::Ui, family: &str, row: Rect, size: f32) {
    let ctx = ui.ctx();
    let scale = ctx.pixels_per_point().ceil().clamp(1.0, 4.0) as u32;
    let sample = effective_sample(ctx, family);
    let key = key(ctx, family, size, &sample);
    let id = egui::Id::unique(CACHE_ID);
    let cached = ctx.data_mut(|d| {
        let cache = d.get_temp_mut_or_default::<Cache>(id);
        let index = cache.0.iter().position(|(k, _)| k == &key)?;
        let entry = cache.0.remove(index)?;
        let samples = entry.1.clone();
        cache.0.push_back(entry);
        Some(samples)
    });
    let samples = cached.unwrap_or_else(|| {
        let samples = images(&mut photocraft_text::shared().lock().unwrap_or_else(PoisonError::into_inner), family, sample.text(), scale, size).map(|img| {
            let load = |image| ctx.load_texture(format!("font-sample-{family}"), image, TextureOptions::LINEAR);
            Samples { sample: load(img.sample), arabic: img.arabic.map(load) }
        });
        if samples.as_ref().is_some_and(|s| s.arabic.is_some()) {
            // The row reserved only the sample width until now.
            ctx.request_repaint();
        }
        ctx.data_mut(|d| {
            let cache = d.get_temp_mut_or_default::<Cache>(id);
            if cache.0.len() >= CACHE_LIMIT {
                cache.0.pop_front();
            }
            cache.0.push_back((key, samples.clone()));
        });
        samples
    });
    if let Some(samples) = samples {
        let tint = crate::theme::Tokens::get(ctx).text;
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let [w, h] = box_for(size);
        let latin = Rect::from_min_size(pos2(row.right() - w - 8.0, row.center().y - h / 2.0), vec2(w, h));
        ui.painter().image(samples.sample.id(), latin, uv, tint);
        if let Some(arabic) = samples.arabic {
            let aw = scaled(ARABIC_WIDTH, size);
            let rect = Rect::from_min_size(pos2(latin.left() - GAP - aw, latin.top()), vec2(aw, h));
            ui.painter().image(arabic.id(), rect, uv, tint);
        }
    }
}

/// The few lines of the user's own text the font menu's preview keeps rendered: family, text,
/// display scale, font generation, point size and width.
type TextKey = (String, String, u32, u64, u32, u32, bool);
#[derive(Clone, Default)]
struct TextCache(VecDeque<(TextKey, Option<TextureHandle>)>);
const TEXT_CACHE_LIMIT: usize = 16;

/// `text` set in `family` at `size`, vertically centred; left aligned for the document preview,
/// right aligned for the menu's editable sample. What doesn't fit is cut at the other side.
fn paint_text_in(ui: &egui::Ui, family: &str, text: &str, rect: Rect, size: f32, right_align: bool) {
    let ctx = ui.ctx();
    let scale = ctx.pixels_per_point().ceil().clamp(1.0, 4.0) as u32;
    let slot = rect.width().clamp(1.0, 4096.0);
    let key: TextKey = (family.to_owned(), text.to_owned(), scale, photocraft_text::fonts::shared_generation(), size as u32, slot as u32, right_align);
    let id = egui::Id::unique("font-menu-text-previews");
    let cached = ctx.data_mut(|d| d.get_temp_mut_or_default::<TextCache>(id).0.iter().find(|(k, _)| *k == key).map(|(_, t)| t.clone()));
    let texture = cached.unwrap_or_else(|| {
        let mut engine = photocraft_text::shared().lock().unwrap_or_else(PoisonError::into_inner);
        let image = engine.fonts.has_family(family).then(|| render(&mut engine, family, text, slot, scale, size, right_align)).flatten();
        drop(engine);
        let texture = image.map(|image| ctx.load_texture(format!("font-text-{family}"), image, TextureOptions::LINEAR));
        ctx.data_mut(|d| {
            let cache = d.get_temp_mut_or_default::<TextCache>(id);
            if cache.0.len() >= TEXT_CACHE_LIMIT {
                cache.0.pop_front();
            }
            cache.0.push_back((key, texture.clone()));
        });
        texture
    });
    if let Some(texture) = texture {
        let h = scaled(HEIGHT, size);
        let at = Rect::from_min_size(pos2(rect.left(), rect.center().y - h / 2.0), vec2(slot, h));
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        ui.painter().image(texture.id(), at, uv, crate::theme::Tokens::get(ctx).text);
    }
}

/// `text` set in `family` at `size`, from the left of `rect` and vertically centred; what doesn't
/// fit is cut at the right. The font menu's preview of the user's own text.
pub(crate) fn paint_text(ui: &egui::Ui, family: &str, text: &str, rect: Rect, size: f32) {
    paint_text_in(ui, family, text, rect, size, false);
}

/// Right-aligned variant for the font menu's manually entered sample text.
pub(crate) fn paint_text_right(ui: &egui::Ui, family: &str, text: &str, rect: Rect, size: f32) {
    paint_text_in(ui, family, text, rect, size, true);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_EN: &str = "Sketch more";

    fn image(engine: &mut photocraft_text::TextEngine, family: &str, scale: u32) -> Option<ColorImage> {
        images(engine, family, SAMPLE_EN, scale, MEDIUM).map(|i| i.sample)
    }

    fn charmap(text: &str) -> Vec<char> {
        let mut chars: Vec<char> = text.chars().collect();
        chars.sort_unstable();
        chars
    }

    #[test]
    fn previews_use_the_requested_face_and_scale() {
        let mut engine = photocraft_text::TextEngine::new();
        let sans = image(&mut engine, "Inter", 1).expect("bundled sans");
        let mono = image(&mut engine, "JetBrains Mono", 1).expect("bundled mono");
        assert_eq!(sans.size, [140, 24]);
        assert!(sans.pixels.iter().any(|p| p.a() > 0));
        assert_ne!(sans.pixels, mono.pixels, "samples use different font outlines");
        assert_eq!(image(&mut engine, "Inter", 2).unwrap().size, [280, 48]);
        assert!(image(&mut engine, "Missing font", 1).is_none());
    }

    /// Preferences ▸ Type ▸ Font Preview Size: Small…Huge scale the sample, Off removes it.
    #[test]
    fn the_preview_size_preference_scales_the_sample() {
        assert_eq!(sample(FontPreview::Off), None);
        assert_eq!(sample(FontPreview::Medium), Some((18.0, [140.0, 24.0])));
        let Some((_, [w, h])) = sample(FontPreview::Huge) else { panic!("Huge previews") };
        assert!(w > 140.0 && h > 24.0, "Huge is bigger than Medium: {w}×{h}");
        assert!(sample(FontPreview::Small).unwrap().1[0] < sample(FontPreview::ExtraLarge).unwrap().1[0], "sizes are ordered");
        let mut engine = photocraft_text::TextEngine::new();
        let big = images(&mut engine, "Inter", SAMPLE_EN, 1, 32.0).unwrap().sample;
        assert_eq!(big.size, [249, 43], "the box follows the size");
    }

    #[test]
    fn every_ui_language_has_a_localized_sample() {
        assert_eq!(crate::i18n::font_sample_for("zh-hans"), "多画速写");
        for lang in crate::i18n::Lang::all() {
            let text = crate::i18n::font_sample_for(lang.code());
            assert!(!text.trim().is_empty(), "{}", lang.code());
            if lang.code() != "en" {
                assert_ne!(text, SAMPLE_EN, "{} needs its own translation", lang.code());
            }
        }
    }

    #[test]
    fn latin_only_families_get_no_arabic_sample() {
        let mut engine = photocraft_text::TextEngine::new();
        for family in ["Inter", "JetBrains Mono"] {
            assert!(images(&mut engine, family, SAMPLE_EN, 1, MEDIUM).expect("bundled").arabic.is_none(), "{family}");
        }
        assert!(images(&mut engine, "", SAMPLE_EN, 1, MEDIUM).is_none());
        assert!(images(&mut engine, "Missing font", SAMPLE_EN, 1, MEDIUM).is_none());
    }

    #[test]
    fn only_faces_with_both_scripts_get_the_arabic_sample() {
        let latin = format!("{SAMPLE_EN} ");
        let arabic = format!("{ARABIC_SAMPLE}{}", ARABIC_CORE.iter().collect::<String>());
        let (text, second) = sample_texts(SAMPLE_EN, &charmap(&format!("{latin}{arabic}")));
        assert_eq!((text.as_str(), second), (SAMPLE_EN, Some(ARABIC_SAMPLE)));
        assert_eq!(sample_texts(SAMPLE_EN, &charmap(&latin)), (SAMPLE_EN.into(), None));
        // A localized sample is kept even when the face lacks its glyphs (layout falls back),
        // and an Arabic-only face gets the Arabic sample only, not a duplicate Arabic script.
        assert_eq!(sample_texts(SAMPLE_EN, &charmap(&arabic)), (SAMPLE_EN.into(), Some(ARABIC_SAMPLE)));
        assert_eq!(sample_texts("ارسم المزيد", &charmap(&arabic)).1, None);
        assert_eq!(sample_texts(SAMPLE_EN, &[]), (SAMPLE_EN.into(), None));
        for missing in ARABIC_CORE.into_iter().chain(ARABIC_SAMPLE.chars().filter(|c| !c.is_whitespace())) {
            let partial: String = format!("{latin}{arabic}").chars().filter(|&c| c != missing).collect();
            assert_eq!(sample_texts(SAMPLE_EN, &charmap(&partial)).1, None, "without U+{:04X}", missing as u32);
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_preview_fallback_uses_microsoft_yahei_when_available() {
        let mut engine = photocraft_text::TextEngine::new();
        engine.fonts.load_system_fonts();
        if !engine.fonts.has_family("Microsoft YaHei") {
            return;
        }
        let chars = engine.fonts.charmap("Inter", 400, false);
        assert_eq!(preview_family(&mut engine, "Inter", "多画速写", &chars), "Microsoft YaHei");
        let yahei_chars = engine.fonts.charmap("Microsoft YaHei", 400, false);
        assert_eq!(preview_family(&mut engine, "Microsoft YaHei", "多画速写", &yahei_chars), "Microsoft YaHei");
    }

    #[test]
    fn committed_custom_sample_is_trimmed_and_blank_restores_default() {
        let ctx = egui::Context::default();
        assert!(custom_sample(&ctx).is_none());
        set_custom_sample(&ctx, " 今天吃啥 ");
        assert_eq!(custom_sample(&ctx).as_deref(), Some("今天吃啥"));
        set_custom_sample(&ctx, "   ");
        assert!(custom_sample(&ctx).is_none());
    }

    #[test]
    fn chinese_faces_are_told_apart_for_the_sample() {
        let chinese = charmap("多画速写这");
        assert!(is_chinese_charmap(&chinese));
        // A Latin face (even one with a few CJK characters) is not a Chinese face.
        assert!(!is_chinese_charmap(&charmap("Sketch more")));
        assert!(!is_chinese_charmap(&charmap("多画速写")));
        assert_eq!(sample_for_family("Missing font"), "Sketch more");
    }

    #[test]
    fn a_system_arabic_face_renders_both_samples() {
        let mut engine = photocraft_text::TextEngine::new();
        engine.fonts.load_system_fonts();
        let candidates: Vec<String> = engine
            .fonts
            .families()
            .into_iter()
            .filter(|f| sample_texts(SAMPLE_EN, &engine.fonts.charmap(f, 400, false)).1.is_some())
            .collect();
        // A face can map the Arabic characters to blank glyphs (#5259): `render` then rightly gives
        // no sample, so every candidate is rendered and the first one with an Arabic sample is checked.
        let mut rendered = None;
        for family in &candidates {
            if let Some(arabic) = images(&mut engine, family, SAMPLE_EN, 1, MEDIUM).and_then(|i| i.arabic) {
                rendered.get_or_insert((family.clone(), arabic));
            }
        }
        let Some((family, arabic)) = rendered else {
            eprintln!("skipped: no installed family renders both Latin and Arabic ({} claim both)", candidates.len());
            return;
        };
        assert_eq!(arabic.size, [ARABIC_WIDTH as usize, HEIGHT as usize], "{family}");
        assert!(arabic.pixels.iter().any(|p| p.a() > 0), "{family}");
    }
}
