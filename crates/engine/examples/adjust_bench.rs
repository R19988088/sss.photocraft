//! Benchmark + golden snapshot tool for Image › Adjustments filters.
//! Usage: adjust_bench [w h reps] | adjust_bench golden [out-file]
use photocraft_color::{ColorMode, PixelFormat, SampleType};
use photocraft_doc::{Document, Layer, LayerContent, Size};
use photocraft_engine::Session;
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use serde_json::{json, Value};
use std::io::Write;
use std::time::Instant;

fn photo_depth(w: u32, h: u32, depth: SampleType) -> Document {
    let mut doc = Document::new("bench", Size::new(w, h), ColorMode::Rgb, depth);
    let fmt = doc.pixel_format();
    let mut px = Surface::with_default(fmt, &[0.72, 0.45, 0.31, 1.0]);
    let bw = w / 8;
    let bh = h / 6;
    for i in 0..8u32 {
        for j in 0..6u32 {
            let r = 0.08 + 0.11 * i as f32;
            let g = 0.1 + 0.15 * j as f32;
            let b = 0.15 + 0.07 * ((i + j) % 8) as f32;
            px.fill_rect(
                Rect::new((i * bw) as i32, (j * bh) as i32, ((i + 1) * bw) as i32, ((j + 1) * bh) as i32),
                &[r, g, b, 1.0],
            );
        }
    }
    // A few transparent / out-of-range patches.
    px.fill_rect(Rect::new(0, 0, (w / 16) as i32, (h / 16) as i32), &[0.0, 0.0, 0.0, 0.0]);
    px.fill_rect(Rect::new((w / 16) as i32, 0, (w / 8) as i32, (h / 16) as i32), &[1.0, 1.0, 1.0, 1.0]);
    doc.layers.push(Layer::new("image", LayerContent::Raster(px)));
    doc
}

fn photo(w: u32, h: u32) -> Document {
    photo_depth(w, h, SampleType::U8)
}

fn cases(w: u32, h: u32) -> Vec<(&'static str, &'static str, Value)> {
    vec![
        ("invert", "image.adjustments.invert", json!({})),
        ("brightnessContrast", "image.adjustments.brightnessContrast", json!({"brightness": 20, "contrast": -10})),
        ("brightnessContrast-legacy", "image.adjustments.brightnessContrast", json!({"brightness": -23, "contrast": 26, "legacy": true})),
        ("levels", "image.adjustments.levels", json!({"inBlack": 10, "inWhite": 240, "gamma": 1.2})),
        ("curves", "image.adjustments.curves", json!({"points": [[0, 0], [128, 150], [255, 255]]})),
        ("exposure", "image.adjustments.exposure", json!({"exposure": 1.5, "offset": 0.1, "gamma": 1.4})),
        ("vibrance", "image.adjustments.vibrance", json!({"vibrance": 30, "saturation": -20})),
        ("hueSaturation", "image.adjustments.hueSaturation", json!({"hue": 25, "saturation": -20, "lightness": 10})),
        ("hueSaturation-ranges", "image.adjustments.hueSaturation", json!({"hue": 10, "saturation": 15, "lightness": -5, "reds": {"hue": 10, "saturation": -30, "lightness": 5, "range": [300, 340, 20, 50]}})),
        ("hueSaturation-colorize", "image.adjustments.hueSaturation", json!({"colorize": true, "hue": 210, "saturation": 40, "lightness": 5})),
        ("colorBalance", "image.adjustments.colorBalance", json!({"shadows": [10, -5, 0], "midtones": [0, 20, -30], "highlights": [5, 5, 5]})),
        ("colorBalance-noluma", "image.adjustments.colorBalance", json!({"shadows": [10, -5, 0], "midtones": [0, 20, -30], "highlights": [5, 5, 5], "preserveLuminosity": false})),
        ("blackWhite", "image.adjustments.blackWhite", json!({"reds": 120, "blues": -40})),
        ("blackWhite-tint", "image.adjustments.blackWhite", json!({"tint": true, "tintColor": "#d0a070"})),
        ("photoFilter", "image.adjustments.photoFilter", json!({"color": "#3366cc", "density": 40})),
        ("photoFilter-noluma", "image.adjustments.photoFilter", json!({"color": "#3366cc", "density": 40, "preserveLuminosity": false})),
        ("channelMixer", "image.adjustments.channelMixer", json!({"red": [80, 30, -10, 5], "blue": [0, 10, 90, 0]})),
        ("channelMixer-mono", "image.adjustments.channelMixer", json!({"monochrome": true, "gray": [40, 40, 20, 0]})),
        ("gradientMap", "image.adjustments.gradientMap", json!({"stops": [[0, "#000000"], [0.5, "#ff0000"], [1, [1, 1, 1]]], "dither": true})),
        ("gradientMap-rev", "image.adjustments.gradientMap", json!({"stops": [[0, "#000000"], [0.5, "#ff0000"], [1, [1, 1, 1]]], "reverse": true})),
        ("selectiveColor", "image.adjustments.selectiveColor", json!({"method": "absolute", "reds": [10, 0, -20, 5]})),
        ("selectiveColor-rel", "image.adjustments.selectiveColor", json!({"reds": [10, 0, -20, 5], "blues": [-10, 15, 5, 0], "whites": [0, -5, 5, 0]})),
        ("posterize", "image.adjustments.posterize", json!({"levels": 7})),
        ("threshold", "image.adjustments.threshold", json!({"level": 100})),
        ("colorLookup", "image.adjustments.colorLookup", json!({"lut": "warm"})),
        ("colorLookup-teal", "image.adjustments.colorLookup", json!({"lut": "tealOrange", "interpolation": "tetrahedral", "dither": true})),
        ("shadowsHighlights", "image.adjustments.shadowsHighlights", json!({"shadowAmount": 50, "highlightAmount": 20, "color": 30, "midtone": 10, "blackClip": 0.05, "whiteClip": 0.05})),
        ("replaceColor", "image.adjustments.replaceColor", json!({"color": "#3366cc", "fuzziness": 60, "hue": 30, "saturation": 20, "lightness": 5})),
        ("replaceColor-multi", "image.adjustments.replaceColor", json!({"points": [[100, 100], [w / 2, h / 2]], "subtractPoints": [[w / 4, h / 4]], "fuzziness": 60, "hue": 30, "saturation": 20, "lightness": 5})),
        ("replaceColor-localized", "image.adjustments.replaceColor", json!({"localized": true, "points": [[w / 2, h / 2]], "color": "#3366cc", "range": 30, "fuzziness": 40, "hue": 20, "lightness": 10})),
        ("replaceColor-lab", "image.adjustments.replaceColor", json!({"labMinimum": [20, -30, -30], "labMaximum": [90, 40, 40], "fuzziness": 30, "hue": 20, "saturation": 10, "lightness": 5})),
        ("matchColor", "image.adjustments.matchColor", json!({"neutralize": true, "intensity": 140, "luminance": 110})),
        ("hdrToning", "image.adjustments.hdrToning", json!({"radius": 8, "strength": 0.7, "gamma": 0.9, "exposure": 0.5, "detail": 40, "shadow": 20, "highlight": -20, "vibrance": 25, "saturation": 10})),
        ("cmykScreenPrint", "image.adjustments.cmykScreenPrint", json!({"dotSize": 12, "cyan": 20})),
        ("chromaticAberration", "image.adjustments.chromaticAberration", json!({"strength": 30})),
        ("lineArt", "image.adjustments.lineArt", json!({})),
        ("details", "image.adjustments.details", json!({})),
        ("halftone", "image.adjustments.halftone", json!({"size": 6})),
    ]
}

fn selection(w: u32, h: u32) -> Surface {
    let mut sel = Surface::new(PixelFormat::GRAY8);
    sel.fill_rect(Rect::new(0, 0, (w * 2 / 3) as i32, (h * 3 / 4) as i32), &[0.6]);
    sel.fill_rect(Rect::new((w / 6) as i32, (h / 8) as i32, (w / 2) as i32, (h / 2) as i32), &[1.0]);
    sel.fill_rect(Rect::new((w * 3 / 4) as i32, (h / 2) as i32, w as i32, h as i32), &[0.0]);
    sel
}

fn fnv(px: &[[f32; 4]]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for p in px {
        for v in p {
            for b in v.to_bits().to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x100000001b3);
            }
        }
    }
    h
}

fn golden(out: Option<String>) {
    let (w, h) = (1200u32, 800u32);
    let mut lines = Vec::new();
    let t = Instant::now();
    for depth in [SampleType::U8, SampleType::U16, SampleType::F32] {
        for sel in [false, true] {
            for (name, cmd, params) in cases(w, h) {
                let mut doc = photo_depth(w, h, depth);
                if sel {
                    doc.selection = Some(selection(w, h));
                }
                let mut s = Session::new();
                s.add_document(doc, None);
                match s.execute(cmd, params) {
                    Ok(_) => {
                        let buf = photocraft_compose::flatten(&s.active().unwrap().doc);
                        let line = format!("{depth:?}|sel={sel}|{name}|{:016x}", fnv(&buf.px));
                        lines.push(line);
                    }
                    Err(e) => lines.push(format!("{depth:?}|sel={sel}|{name}|ERR {e}")),
                }
            }
        }
    }
    eprintln!("golden run: {:.1}s, {} lines", t.elapsed().as_secs_f64(), lines.len());
    if let Some(path) = out {
        std::fs::File::create(&path).unwrap().write_all(lines.join("\n").as_bytes()).unwrap();
        eprintln!("wrote {path}");
    } else {
        for l in &lines {
            println!("{l}");
        }
    }
}

fn dump_case(depth: &str, sel: bool, name: &str, out: &str) {
    let (w, h) = (1200u32, 800u32);
    let depth = match depth {
        "8" => SampleType::U8,
        "16" => SampleType::U16,
        "32" => SampleType::F32,
        other => panic!("bad depth {other}"),
    };
    let (_, cmd, params) = cases(w, h).into_iter().find(|c| c.0 == name).expect("case");
    let mut doc = photo_depth(w, h, depth);
    if sel {
        doc.selection = Some(selection(w, h));
    }
    let mut s = Session::new();
    s.add_document(doc, None);
    s.execute(cmd, params).expect("execute");
    let buf = photocraft_compose::flatten(&s.active().unwrap().doc);
    let mut bytes = Vec::with_capacity(buf.px.len() * 16);
    for p in &buf.px {
        for v in p {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
    }
    std::fs::write(out, bytes).unwrap();
    eprintln!("dumped {name} depth={depth:?} sel={sel} px={} hash={:016x}", buf.px.len(), fnv(&buf.px));
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("golden") {
        golden(std::env::args().nth(2));
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("dump") {
        let a: Vec<String> = std::env::args().collect();
        dump_case(&a[2], &a[3] == "1", &a[4], &a[5]);
        return;
    }
    let w: u32 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(6000);
    let h: u32 = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(4000);
    let reps: usize = std::env::args().nth(3).and_then(|s| s.parse().ok()).unwrap_or(3);
    println!("photo {w}x{h} ({} MP), reps {reps}", (w as u64 * h as u64) as f64 / 1e6);

    for (name, cmd, params) in cases(w, h).iter().filter(|(n, _, _)| !n.contains("-legacy") && !n.contains("-noluma") && !n.contains("-ranges") && !n.contains("-colorize") && !n.contains("-tint") && !n.contains("-mono") && !n.contains("-rev") && !n.contains("-teal") && !n.contains("-multi") && !n.contains("-localized") && !n.contains("-lab")) {
        let mut times = Vec::new();
        for rep in 0..=reps {
            let mut s = Session::new();
            s.add_document(photo(w, h), None);
            let t = Instant::now();
            match s.execute(cmd, params.clone()) {
                Ok(_) => {
                    let ms = t.elapsed().as_secs_f64() * 1000.0;
                    if rep > 0 {
                        times.push(ms);
                    }
                }
                Err(e) => {
                    println!("{name:24} ERROR: {e}");
                    times.clear();
                    break;
                }
            }
        }
        if !times.is_empty() {
            times.sort_by(f64::total_cmp);
            println!("{name:24} {:8.1} ms (median of {})", times[times.len() / 2], times.len());
        }
    }
    // Extra replaceColor variants in the timing run.
    for (name, params) in [
        ("replaceColor-multi", json!({"points": [[100, 100], [w / 2, h / 2]], "fuzziness": 60, "hue": 30, "saturation": 20, "lightness": 5})),
        ("replaceColor-localized", json!({"localized": true, "points": [[w / 2, h / 2]], "color": "#3366cc", "range": 30, "fuzziness": 40, "hue": 20, "lightness": 10})),
        ("replaceColor-lab", json!({"labMinimum": [20, -30, -30], "labMaximum": [90, 40, 40], "fuzziness": 30, "hue": 20, "saturation": 10, "lightness": 5})),
    ] {
        let mut times = Vec::new();
        for rep in 0..=reps {
            let mut s = Session::new();
            s.add_document(photo(w, h), None);
            let t = Instant::now();
            match s.execute("image.adjustments.replaceColor", params.clone()) {
                Ok(_) => {
                    let ms = t.elapsed().as_secs_f64() * 1000.0;
                    if rep > 0 {
                        times.push(ms);
                    }
                }
                Err(e) => {
                    println!("{name:24} ERROR: {e}");
                    times.clear();
                    break;
                }
            }
        }
        if !times.is_empty() {
            times.sort_by(f64::total_cmp);
            println!("{name:24} {:8.1} ms (median of {})", times[times.len() / 2], times.len());
        }
    }
}