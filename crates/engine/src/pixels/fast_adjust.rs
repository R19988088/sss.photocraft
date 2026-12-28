//! Fast paths for destructive `Image › Adjustments` commands on RGB documents without a
//! selection: per-channel adjustments go through byte-domain lookup tables built from the same
//! formulas as `compose::adjust::apply_in`, and the point filters evaluate directly on the tile
//! bytes instead of round-tripping each tile through a float RGBA copy of the whole layer.

use std::sync::Arc;

use photocraft_compose::adjust;
use photocraft_color::{ColorMode, PixelFormat, SampleType};
use photocraft_doc::Adjustment;
use photocraft_geom::{Rect, TILE_SIZE, TileCoord};
use photocraft_raster::Tile;

/// Whether [`apply_tiles`] can handle `adj` on `fmt` in RGB documents without a selection.
pub(super) fn supported(adj: &Adjustment, fmt: &PixelFormat, mode: ColorMode) -> bool {
    if fmt.mode != ColorMode::Rgb || mode != ColorMode::Rgb {
        return false;
    }
    let separable = matches!(
        adj,
        Adjustment::Invert
            | Adjustment::Posterize { .. }
            | Adjustment::BrightnessContrast { .. }
            | Adjustment::Exposure { .. }
            | Adjustment::ColorBalance { .. }
            | Adjustment::Levels { space: photocraft_doc::adjust::ToneSpace::Rgb, .. }
            | Adjustment::Curves { space: photocraft_doc::adjust::ToneSpace::Rgb, .. }
    );
    match fmt.sample {
        SampleType::U8 => {
            separable
                || matches!(
                    adj,
                    Adjustment::Threshold { .. }
                        | Adjustment::ChannelMixer { .. }
                        | Adjustment::HueSaturation { .. }
                        | Adjustment::Vibrance { .. }
                        | Adjustment::PhotoFilter { .. }
                        | Adjustment::BlackWhite { .. }
                        | Adjustment::GradientMap { .. }
                        | Adjustment::SelectiveColor { .. }
                        | Adjustment::Halftone { .. }
                        | Adjustment::CmykScreenPrint { .. }
                        | Adjustment::ChromaticAberration { .. }
                        | Adjustment::Details { .. }
                        | Adjustment::LineArt { .. }
                )
                || matches!(
                    adj,
                    Adjustment::ColorLookup { lut: Some(table), size, .. }
                        if photocraft_doc::adjust::lut3d_len(*size).is_some_and(|len| table.len() >= len)
                )
        }
        SampleType::U16 => separable,
        _ => false,
    }
}

/// Applies `adj` to the taken tiles (each clipped to `r`) and returns them.
pub(super) fn apply_tiles(adj: &Adjustment, fmt: &PixelFormat, taken: Vec<(TileCoord, Arc<Tile>)>, r: Rect) -> Vec<(TileCoord, Arc<Tile>)> {
    use rayon::prelude::*;
    let transfer = adjust::Transfer::for_document(fmt.mode, fmt.sample);
    match fmt.sample {
        SampleType::U8 => {
            let mut tables = [Vec::new(), Vec::new(), Vec::new()];
            if adjust::channel_tables(adj, transfer, None, ColorMode::Rgb, 255, &mut tables) {
                let tab: [[u8; 256]; 3] = std::array::from_fn(|c| std::array::from_fn(|i| encode_u8(tables[c][i])));
                let bpp = fmt.bytes_per_pixel();
                return taken
                    .into_par_iter()
                    .map(|(tc, tile)| {
                        let tr = tc.rect().intersect(&r);
                        if tr.is_empty() {
                            return (tc, tile);
                        }
                        let mut tile = Arc::unwrap_or_clone(tile);
                        apply_u8_tables(&mut tile, tc, tr, bpp, fmt.alpha, &tab);
                        (tc, Arc::new(tile))
                    })
                    .collect();
            }
            let bpp = fmt.bytes_per_pixel();
            taken
                .into_par_iter()
                .map(|(tc, tile)| {
                    let tr = tc.rect().intersect(&r);
                    if tr.is_empty() {
                        return (tc, tile);
                    }
                    let mut tile = Arc::unwrap_or_clone(tile);
                    let lx0 = (tr.x0 - tc.tx * TILE_SIZE) as usize;
                    let ly0 = (tr.y0 - tc.ty * TILE_SIZE) as usize;
                    {
                        let mut bytes = tile.bytes_mut();
                        let mut reg = adjust::U8Region {
                            data: &mut bytes,
                            stride: TILE_SIZE as usize,
                            bpp,
                            x0: lx0,
                            y0: ly0,
                            w: tr.width() as usize,
                            h: tr.height() as usize,
                            doc_x: tr.x0,
                            doc_y: tr.y0,
                        };
                        if !adjust::apply_u8(adj, &mut reg, transfer, None, ColorMode::Rgb) {
                            // `supported` promised a fast path; leave the tile untouched if not.
                            debug_assert!(false, "apply_u8 rejected a supported adjustment");
                        }
                    }
                    (tc, Arc::new(tile))
                })
                .collect()
        }
        SampleType::U16 => {
            let depth = match adj {
                Adjustment::Posterize { .. } | Adjustment::Threshold { .. } => Some(SampleType::U16),
                _ => None,
            };
            let mut tables = [Vec::new(), Vec::new(), Vec::new()];
            if !adjust::channel_tables(adj, transfer, depth, ColorMode::Rgb, 65535, &mut tables) {
                debug_assert!(false, "channel_tables rejected a supported adjustment");
                return taken;
            }
            let tab: [Vec<u16>; 3] = std::array::from_fn(|c| tables[c].iter().map(|&v| encode_u16(v)).collect());
            let bpp = fmt.bytes_per_pixel();
            taken
                .into_par_iter()
                .map(|(tc, tile)| {
                    let tr = tc.rect().intersect(&r);
                    if tr.is_empty() {
                        return (tc, tile);
                    }
                    let mut tile = Arc::unwrap_or_clone(tile);
                    apply_u16_tables(&mut tile, tc, tr, bpp, fmt.alpha, &tab);
                    (tc, Arc::new(tile))
                })
                .collect()
        }
        _ => taken,
    }
}

#[inline]
fn encode_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

#[inline]
fn encode_u16(v: f32) -> u16 {
    (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16
}

fn apply_u8_tables(tile: &mut Tile, tc: TileCoord, tr: Rect, bpp: usize, alpha: bool, tab: &[[u8; 256]; 3]) {
    let mut bytes = tile.bytes_mut();
    let ts = TILE_SIZE as usize;
    let lx0 = (tr.x0 - tc.tx * TILE_SIZE) as usize;
    let lx1 = (tr.x1 - tc.tx * TILE_SIZE) as usize;
    let span = (lx1 - lx0) * bpp;
    for y in tr.y0..tr.y1 {
        let ly = (y - tc.ty * TILE_SIZE) as usize;
        let start = (ly * ts + lx0) * bpp;
        let row = &mut bytes[start..start + span];
        if alpha {
            for p in row.chunks_exact_mut(bpp) {
                if p[3] == 0 {
                    continue;
                }
                p[0] = tab[0][p[0] as usize];
                p[1] = tab[1][p[1] as usize];
                p[2] = tab[2][p[2] as usize];
            }
        } else {
            for p in row.chunks_exact_mut(bpp) {
                p[0] = tab[0][p[0] as usize];
                p[1] = tab[1][p[1] as usize];
                p[2] = tab[2][p[2] as usize];
            }
        }
    }
}

fn apply_u16_tables(tile: &mut Tile, tc: TileCoord, tr: Rect, bpp: usize, alpha: bool, tab: &[Vec<u16>; 3]) {
    let mut bytes = tile.bytes_mut();
    let ts = TILE_SIZE as usize;
    let lx0 = (tr.x0 - tc.tx * TILE_SIZE) as usize;
    let lx1 = (tr.x1 - tc.tx * TILE_SIZE) as usize;
    let span = (lx1 - lx0) * bpp;
    for y in tr.y0..tr.y1 {
        let ly = (y - tc.ty * TILE_SIZE) as usize;
        let start = (ly * ts + lx0) * bpp;
        let row = &mut bytes[start..start + span];
        for p in row.chunks_exact_mut(bpp) {
            if alpha {
                let a = u16::from_ne_bytes([p[6], p[7]]);
                if a == 0 {
                    continue;
                }
            }
            for ch in 0..3 {
                let o = ch * 2;
                let v = u16::from_ne_bytes([p[o], p[o + 1]]);
                let out = tab[ch][v as usize].to_ne_bytes();
                p[o] = out[0];
                p[o + 1] = out[1];
            }
        }
    }
}