//! Enclose & Fill (包围填充), ported from GrazySAI's `paint-core/src/enclose_fill.rs`
//! (which came from Ink Studio, with a rewritten fast pipeline):
//! - only the work rectangle (lasso bbox + margin) is processed, never the whole canvas;
//! - reference pixels are read only inside the work rectangle;
//! - gap closing: square 1D sliding windows (O(n)) + 45° diagonal closing through run lengths
//!   (O(n)), instead of O(n·gap);
//! - area scale: a two-pass Manhattan distance transform (no queues);
//! - exterior flood: pre-seed from outside the polygon, then row-wise flood over interior
//!   candidates;
//! - edge smoothing: only a 1-px band next to the barrier.
//!
//! This crate is `unsafe`-free: the parallel loops use [`crate::par`] over disjoint slices.

/// Closed barrier: either 0/1 bytes or packed bits.
pub enum ClosedMask {
    Bytes(Vec<u8>),
    Bits { words: Vec<u32>, len: usize },
}

#[derive(Clone, Copy)]
pub enum ClosedRef<'a> {
    Bytes(&'a [u8]),
    Bits { words: &'a [u32], len: usize },
}

impl ClosedMask {
    pub fn view(&self) -> ClosedRef<'_> {
        match self {
            ClosedMask::Bytes(b) => ClosedRef::Bytes(b),
            ClosedMask::Bits { words, len } => ClosedRef::Bits { words, len: *len },
        }
    }
}

impl<'a> ClosedRef<'a> {
    #[inline]
    pub fn is_set(&self, i: usize) -> bool {
        match self {
            ClosedRef::Bytes(b) => b[i] != 0,
            ClosedRef::Bits { words, len } => {
                if i >= *len {
                    return false;
                }
                ((words[i >> 5] >> (i & 31)) & 1) != 0
            }
        }
    }
    #[inline]
    pub(crate) fn any8(&self, base: usize, x: usize) -> bool {
        match self {
            ClosedRef::Bytes(b) => b.get(base + x..base + x + 8).is_some_and(|s| s.iter().any(|&v| v != 0)),
            ClosedRef::Bits { words, len } => {
                let idx = base + x;
                if idx >= *len {
                    return false;
                }
                let wi = idx >> 5;
                let bit = idx & 31;
                let lo = words[wi] >> bit;
                let v = if bit <= 24 {
                    lo
                } else {
                    let next = if wi + 1 < words.len() { words[wi + 1] } else { 0 };
                    lo | (next << (32 - bit))
                } & 0xff;
                v != 0
            }
        }
    }
    fn to_bytes(&self) -> Vec<u8> {
        match self {
            ClosedRef::Bytes(b) => b.to_vec(),
            ClosedRef::Bits { words, len } => {
                let mut out = vec![0u8; *len];
                for (i, v) in out.iter_mut().enumerate() {
                    *v = (((words[i >> 5] >> (i & 31)) & 1) != 0) as u8;
                }
                out
            }
        }
    }
}

/// Бинарная плоскость 0/1 в упакованных битах (строка выравнивается по 64 бит).
#[derive(Clone)]
pub struct BitPlane {
    pub words: Vec<u64>,
    pub stride: usize,
    pub w: usize,
    pub h: usize,
}

impl BitPlane {
    pub fn new(w: usize, h: usize) -> Self {
        let stride = w.div_ceil(64);
        Self { words: vec![0u64; stride * h], stride, w, h }
    }
    #[inline]
    pub fn get(&self, y: usize, x: usize) -> bool {
        let row = &self.words[y * self.stride..(y + 1) * self.stride];
        ((row[x >> 6] >> (x & 63)) & 1) != 0
    }
    #[inline]
    pub fn set(&mut self, y: usize, x: usize) {
        let i = y * self.stride + (x >> 6);
        self.words[i] |= 1u64 << (x & 63);
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.w * self.h];
        let w = self.w;
        crate::par::chunks_mut(&mut out, w, true, |y, row| {
            let src = &self.words[y * self.stride..(y + 1) * self.stride];
            for (wi, &word) in src.iter().enumerate() {
                let x0 = wi * 64;
                let end = (x0 + 64).min(w);
                for x in x0..end {
                    row[x] = if (word >> (x - x0)) & 1 != 0 { 1 } else { 0 };
                }
            }
        });
        out
    }
}

/// Вырезать 64 бита строки начиная с x (x + 64 <= w).
#[allow(dead_code)]
#[inline]
fn row_bits64(row: &[u64], x: usize) -> u64 {
    let wi = x >> 6;
    let bit = x & 63;
    if bit == 0 {
        row[wi]
    } else {
        let lo = row[wi] >> bit;
        let hi = if wi + 1 < row.len() { row[wi + 1] << (64 - bit) } else { 0 };
        lo | hi
    }
}

#[inline]
fn set_range_bits(row: &mut [u64], a: usize, b: usize) {
    let mut i = a;
    while i < b && (i & 63) != 0 {
        row[i >> 6] |= 1u64 << (i & 63);
        i += 1;
    }
    while i + 64 <= b {
        row[i >> 6] = u64::MAX;
        i += 64;
    }
    while i < b {
        row[i >> 6] |= 1u64 << (i & 63);
        i += 1;
    }
}

pub const MAX_GAP: u32 = 40;
pub const MAX_SCALE: i32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ReferMode {
    /// Опорные слои («Источник выбора»); если их нет — текущий слой.
    Reference = 0,
    /// Все видимые слои.
    AllVisible = 1,
    /// Текущий (целевой) слой.
    Active = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EncloseTarget {
    AllEnclosed = 0,
    UnfilledOnly = 1,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EncloseFillOptions {
    pub refer: ReferMode,
    pub target: EncloseTarget,
    pub tolerance: u8,
    pub close_gap: u32,
    pub area_scale: i32,
    pub anti_alias: bool,
    pub opacity: f32,
    pub erase: bool,
    pub clip: bool,
}

impl Default for EncloseFillOptions {
    fn default() -> Self {
        Self {
            refer: ReferMode::Reference,
            target: EncloseTarget::AllEnclosed,
            tolerance: 32,
            close_gap: 10,
            area_scale: 1,
            anti_alias: true,
            opacity: 1.0,
            erase: false,
            clip: true,
        }
    }
}

impl EncloseFillOptions {
    pub fn normalized(&self) -> Self {
        let mut o = self.clone();
        o.close_gap = o.close_gap.min(MAX_GAP);
        o.area_scale = o.area_scale.clamp(-MAX_SCALE, MAX_SCALE);
        o.opacity = if o.opacity.is_finite() { o.opacity.clamp(0.0, 1.0) } else { 1.0 };
        o
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkRect {
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub h: usize,
}

impl WorkRect {
    pub fn len(&self) -> usize {
        self.w * self.h
    }
    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }
}

/// Рабочий прямоугольник вокруг лассо: bbox + запас (gap + |area scale| + 8), обрезанный по холсту.
pub fn enclose_work_rect(points: &[[f64; 2]], opts: &EncloseFillOptions, doc_w: u32, doc_h: u32) -> Option<WorkRect> {
    if points.len() < 3 {
        return None;
    }
    let opts = opts.normalized();
    let pad = opts.close_gap as i32 + opts.area_scale.abs() + 8;
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in points {
        if !p[0].is_finite() || !p[1].is_finite() {
            continue;
        }
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
    }
    if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
        return None;
    }
    let x0 = (min_x.floor() as i64 - pad as i64).clamp(0, doc_w as i64) as i32;
    let y0 = (min_y.floor() as i64 - pad as i64).clamp(0, doc_h as i64) as i32;
    let x1 = (max_x.ceil() as i64 + pad as i64 + 2).clamp(0, doc_w as i64) as i32;
    let y1 = (max_y.ceil() as i64 + pad as i64 + 2).clamp(0, doc_h as i64) as i32;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(WorkRect { x: x0, y: y0, w: (x1 - x0) as usize, h: (y1 - y0) as usize })
}

/// Подготовленные данные рабочего прямоугольника (до построения барьера/заливки).
pub struct EncloseWork {
    pub rect: WorkRect,
    /// Опорные пиксели RGBA8 (straight alpha) в рабочем прямоугольнике.
    pub ref_rgba: Vec<[u8; 4]>,
    /// Покрытие полигона лассо: биты 0/1 (без сглаживания, как в Ink Studio rasterize(false)).
    pub poly_cov: BitPlane,
    /// Альфа целевого слоя в рабочем прямоугольнике (только для UnfilledOnly).
    pub active_alpha: Vec<u8>,
    pub has_opaque_bg: bool,
    pub bg_rgb: [u8; 3],
    pub tol: i32,
    pub alpha_thresh: i32,
    pub aa_band: i32,
}

impl EncloseWork {
    pub fn w(&self) -> usize {
        self.rect.w
    }
    pub fn h(&self) -> usize {
        self.rect.h
    }
    pub fn len(&self) -> usize {
        self.rect.len()
    }
}

fn premul_rgba8(r: u8, g: u8, b: u8, a: u8) -> [i32; 4] {
    let ai = a as i32;
    [
        (r as i32 * ai + 127) / 255,
        (g as i32 * ai + 127) / 255,
        (b as i32 * ai + 127) / 255,
        ai,
    ]
}

#[inline]
fn premul_diff_linf(a: [i32; 4], b: [i32; 4]) -> i32 {
    (a[0] - b[0]).abs().max((a[1] - b[1]).abs()).max((a[2] - b[2]).abs()).max((a[3] - b[3]).abs())
}

/// Определение фона: как в Ink Studio `extract_lineart_barrier_with_softness`, плюс цвет фона холста.
pub fn infer_background(ref_rgba: &[[u8; 4]], w: usize, h: usize, refer: ReferMode, doc_bg: Option<[u8; 3]>) -> (bool, [u8; 3]) {
    let mut samples: Vec<[u8; 4]> = Vec::with_capacity(2 * w + 2 * h);
    if w > 0 && h > 0 {
        for x in 0..w {
            samples.push(ref_rgba[x]);
            if h > 1 {
                samples.push(ref_rgba[(h - 1) * w + x]);
            }
        }
        for y in 1..h.saturating_sub(1) {
            samples.push(ref_rgba[y * w]);
            if w > 1 {
                samples.push(ref_rgba[y * w + w - 1]);
            }
        }
    }
    infer_background_samples(samples, refer, doc_bg)
}

fn infer_background_samples(samples: Vec<[u8; 4]>, refer: ReferMode, doc_bg: Option<[u8; 3]>) -> (bool, [u8; 3]) {
    let doc_bg_rgb = if refer == ReferMode::Active { None } else { doc_bg };
    let (mut transparent_cnt, mut opaque_cnt, mut total_border) = (0usize, 0usize, 0usize);
    let mut buckets: std::collections::HashMap<u16, (u32, u64, u64, u64)> = std::collections::HashMap::new();
    for p in samples {
        total_border += 1;
        if p[3] < 24 {
            transparent_cnt += 1;
        } else if p[3] >= 240 {
            opaque_cnt += 1;
            let key = ((p[0] as u16 >> 4) << 8) | ((p[1] as u16 >> 4) << 4) | (p[2] as u16 >> 4);
            let e = buckets.entry(key).or_insert((0, 0, 0, 0));
            e.0 += 1;
            e.1 += p[0] as u64;
            e.2 += p[1] as u64;
            e.3 += p[2] as u64;
        }
    }
    if total_border == 0 {
        return match doc_bg_rgb {
            Some(c) => (true, c),
            None => (false, [0, 0, 0]),
        };
    }
    if transparent_cnt * 2 >= total_border || (doc_bg_rgb.is_none() && transparent_cnt >= opaque_cnt && transparent_cnt > 0) {
        return (false, [0, 0, 0]);
    }
    let mut chosen: Option<[u8; 3]> = None;
    if let Some([br, bg, bb]) = doc_bg_rgb {
        let doc_key = ((br as u16 >> 4) << 8) | ((bg as u16 >> 4) << 4) | (bb as u16 >> 4);
        let doc_cnt = buckets.get(&doc_key).map_or(0, |v| v.0 as usize);
        if doc_cnt * 4 >= opaque_cnt.max(1) {
            chosen = Some([br, bg, bb]);
        }
    }
    let rgb = chosen.unwrap_or_else(|| {
        if let Some((_, v)) = buckets.iter().max_by_key(|(_, v)| v.0) {
            let (cnt, sr, sg, sb) = *v;
            let c = u64::from(cnt.max(1));
            [
                ((sr + c / 2) / c).min(255) as u8,
                ((sg + c / 2) / c).min(255) as u8,
                ((sb + c / 2) / c).min(255) as u8,
            ]
        } else {
            doc_bg_rgb.unwrap_or([255, 255, 255])
        }
    });
    (true, rgb)
}

/// Барьер линии + мягкость края (0..235), по формуле Ink Studio, многопоточно по строкам.
/// Возвращает (barrier, softness); softness пуст, если `anti_alias == false`.
pub fn extract_barrier(work: &EncloseWork, anti_alias: bool) -> (Vec<u8>, Vec<u8>) {
    let w = work.rect.w;
    let h = work.rect.h;
    let n = w * h;
    let bg_pm = if work.has_opaque_bg {
        [work.bg_rgb[0] as i32, work.bg_rgb[1] as i32, work.bg_rgb[2] as i32, 255]
    } else {
        [0, 0, 0, 0]
    };
    let tol = work.tol;
    let aa_band = work.aa_band;
    let alpha_thresh = work.alpha_thresh;
    let has_opaque = work.has_opaque_bg;
    let refr = &work.ref_rgba;
    if anti_alias {
        let mut barrier = vec![0u8; n];
        let mut softness = vec![0u8; n];
        {
            crate::par::chunks2_mut(&mut barrier, w, &mut softness, w, true, |y, row, srow| {
                let roff = y * w;
                for x in 0..w {
                    let p = refr[roff + x];
                    let (hit, diff_over) = if has_opaque {
                        let pm = premul_rgba8(p[0], p[1], p[2], p[3]);
                        let diff = premul_diff_linf(pm, bg_pm);
                        (diff > tol, diff - tol)
                    } else {
                        let a = p[3] as i32;
                        (a > alpha_thresh, a - alpha_thresh)
                    };
                    if hit {
                        row[x] = 1;
                        if diff_over < aa_band {
                            let t = 1.0 - (diff_over as f32 / aa_band as f32);
                            let st = t * t * (3.0 - 2.0 * t);
                            srow[x] = (st * 235.0).round().clamp(0.0, 235.0) as u8;
                        }
                    }
                }
            });
        }
        (barrier, softness)
    } else {
        let mut barrier = vec![0u8; n];
        {
            crate::par::chunks_mut(&mut barrier, w, true, |y, row| {
                let roff = y * w;
                for x in 0..w {
                    let p = refr[roff + x];
                    let hit = if has_opaque {
                        let pm = premul_rgba8(p[0], p[1], p[2], p[3]);
                        premul_diff_linf(pm, bg_pm) > tol
                    } else {
                        p[3] as i32 > alpha_thresh
                    };
                    if hit {
                        row[x] = 1;
                    }
                }
            });
        }
        (barrier, Vec::new())
    }
}

// ---------------------------------------------------------------------------
// Морфология: квадратное и 45° диагональное замыкание, O(n)
// ---------------------------------------------------------------------------

fn dilate_1d_h(src: &[u8], w: usize, h: usize, r: usize, out: &mut [u8]) {
    let rows: Vec<Vec<u8>> = crate::par::map(h, true, |y| {
        let srow = &src[y * w..(y + 1) * w];
        let mut row = vec![0u8; w];
        let mut ones = 0usize;
        for &v in srow.iter().take(r.min(w - 1) + 1) {
            ones += usize::from(v != 0);
        }
        for x in 0..w {
            row[x] = u8::from(ones > 0);
            if x + r + 1 < w {
                ones += usize::from(srow[x + r + 1] != 0);
            }
            if x >= r {
                ones -= usize::from(srow[x - r] != 0);
            }
        }
        row
    });
    for (y, row) in rows.into_iter().enumerate() {
        out[y * w..(y + 1) * w].copy_from_slice(&row);
    }
}

fn erode_1d_h(src: &[u8], w: usize, h: usize, r: usize, out: &mut [u8]) {
    let rows: Vec<Vec<u8>> = crate::par::map(h, true, |y| {
        let srow = &src[y * w..(y + 1) * w];
        let mut row = vec![0u8; w];
        let mut zeros = 0usize;
        for &v in srow.iter().take(r.min(w - 1) + 1) {
            zeros += usize::from(v == 0);
        }
        for x in 0..w {
            row[x] = u8::from(zeros == 0);
            if x + r + 1 < w {
                zeros += usize::from(srow[x + r + 1] == 0);
            }
            if x >= r {
                zeros -= usize::from(srow[x - r] == 0);
            }
        }
        row
    });
    for (y, row) in rows.into_iter().enumerate() {
        out[y * w..(y + 1) * w].copy_from_slice(&row);
    }
}

fn words_per_row(w: usize) -> usize {
    w.div_ceil(64)
}

fn pack_bits(src: &[u8], w: usize, h: usize) -> Vec<u64> {
    let nw = words_per_row(w);
    let mut words = vec![0u64; nw * h];
    for y in 0..h {
        let srow = &src[y * w..(y + 1) * w];
        let wrow = &mut words[y * nw..(y + 1) * nw];
        for (x, &v) in srow.iter().enumerate() {
            if v != 0 {
                wrow[x >> 6] |= 1u64 << (x & 63);
            }
        }
    }
    words
}

fn unpack_bits(words: &[u64], w: usize, h: usize, out: &mut [u8]) {
    let nw = words_per_row(w);
    for y in 0..h {
        let wrow = &words[y * nw..(y + 1) * nw];
        let orow = &mut out[y * w..(y + 1) * w];
        for x in 0..w {
            orow[x] = u8::from((wrow[x >> 6] >> (x & 63)) & 1 != 0);
        }
    }
}

fn range_or_words(src_words: &[u64], nw: usize, w: usize, y0: usize, y1: usize, dst: &mut [u64]) {
    dst.fill(0);
    for yy in y0..=y1 {
        let row = &src_words[yy * nw..(yy + 1) * nw];
        for i in 0..nw {
            dst[i] |= row[i];
        }
    }
    let tail = w & 63;
    if tail != 0 {
        dst[nw - 1] &= (1u64 << tail) - 1;
    }
}

fn range_and_words(src_words: &[u64], nw: usize, w: usize, y0: usize, y1: usize, dst: &mut [u64]) {
    dst.fill(!0u64);
    for yy in y0..=y1 {
        let row = &src_words[yy * nw..(yy + 1) * nw];
        for i in 0..nw {
            dst[i] &= row[i];
        }
    }
    let tail = w & 63;
    if tail != 0 {
        dst[nw - 1] &= (1u64 << tail) - 1;
    }
}

fn dilate_1d_v(src: &[u8], w: usize, h: usize, r: usize, out: &mut [u8]) {
    let nw = words_per_row(w);
    let words = pack_bits(src, w, h);
    let mut res = vec![0u64; nw * h];
    for y in 0..h {
        let y0 = y.saturating_sub(r);
        let y1 = (y + r).min(h - 1);
        let dst = &mut res[y * nw..(y + 1) * nw];
        range_or_words(&words, nw, w, y0, y1, dst);
    }
    unpack_bits(&res, w, h, out);
}

fn erode_1d_v(src: &[u8], w: usize, h: usize, r: usize, out: &mut [u8]) {
    let nw = words_per_row(w);
    let words = pack_bits(src, w, h);
    let mut res = vec![0u64; nw * h];
    for y in 0..h {
        let y0 = y.saturating_sub(r);
        let y1 = (y + r).min(h - 1);
        let dst = &mut res[y * nw..(y + 1) * nw];
        range_and_words(&words, nw, w, y0, y1, dst);
    }
    unpack_bits(&res, w, h, out);
}

fn morph_close_box(src: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
    if r == 0 || w == 0 || h == 0 {
        return src.to_vec();
    }
    let n = w * h;
    let mut a = vec![0u8; n];
    dilate_1d_h(src, w, h, r, &mut a);
    let mut b = vec![0u8; n];
    dilate_1d_v(&a, w, h, r, &mut b);
    erode_1d_h(&b, w, h, r, &mut a);
    let mut out = vec![0u8; n];
    erode_1d_v(&a, w, h, r, &mut out);
    out
}

/// Диагональное расширение: окно ±r по обеим диагоналям (X-образный элемент).
fn dilute_diag(src: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
    let n = w * h;
    let mut out = vec![0u8; n];
    if r == 0 || w == 0 || h == 0 {
        out.copy_from_slice(src);
        return out;
    }
    // "\" диагонали (шаг +1,+1)
    let mut line = Vec::with_capacity(w.max(h));
    for start_x in 0..w {
        line.clear();
        let mut x = start_x as i32;
        let mut y = 0i32;
        while x < w as i32 && y < h as i32 {
            line.push(src[y as usize * w + x as usize]);
            x += 1;
            y += 1;
        }
        slide_or_line(&line, r, |i, v| {
            let yy = i as i32;
            let xx = start_x as i32 + i as i32;
            out[yy as usize * w + xx as usize] |= v;
        });
    }
    for start_y in 1..h {
        line.clear();
        let mut x = 0i32;
        let mut y = start_y as i32;
        while x < w as i32 && y < h as i32 {
            line.push(src[y as usize * w + x as usize]);
            x += 1;
            y += 1;
        }
        slide_or_line(&line, r, |i, v| {
            let yy = start_y as i32 + i as i32;
            let xx = i as i32;
            out[yy as usize * w + xx as usize] |= v;
        });
    }
    // "/" диагонали (шаг -1,+1): старт с верхней строки x=0..w и правого столбца y=1..h
    for start_x in 0..w {
        line.clear();
        let mut x = start_x as i32;
        let mut y = 0i32;
        while x >= 0 && y < h as i32 {
            line.push(src[y as usize * w + x as usize]);
            x -= 1;
            y += 1;
        }
        slide_or_line(&line, r, |i, v| {
            let yy = i as i32;
            let xx = start_x as i32 - i as i32;
            out[yy as usize * w + xx as usize] |= v;
        });
    }
    for start_y in 1..h {
        line.clear();
        let mut x = w as i32 - 1;
        let mut y = start_y as i32;
        while x >= 0 && y < h as i32 {
            line.push(src[y as usize * w + x as usize]);
            x -= 1;
            y += 1;
        }
        slide_or_line(&line, r, |i, v| {
            let yy = start_y as i32 + i as i32;
            let xx = w as i32 - 1 - i as i32;
            out[yy as usize * w + xx as usize] |= v;
        });
    }
    out
}

#[inline]
fn slide_or_line(line: &[u8], r: usize, mut put: impl FnMut(usize, u8)) {
    let len = line.len();
    if len == 0 {
        return;
    }
    let mut ones = 0usize;
    for &v in line.iter().take(r.min(len - 1) + 1) {
        ones += usize::from(v != 0);
    }
    for i in 0..len {
        put(i, u8::from(ones > 0));
        let add = i + r + 1;
        let rem = i.wrapping_sub(r);
        if add < len {
            ones += usize::from(line[add] != 0);
        }
        if i >= r {
            ones -= usize::from(line[rem] != 0);
        }
    }
}

/// Длины серий подряд единиц по диагоналям: для каждого пикселя возвращает
/// max по двум диагоналям(min(серия в обе стороны с центром)). Центр включается (0 если 0).
#[allow(dead_code)]
fn diag_run_strength(src: &[u8], w: usize, h: usize, out: &mut [u8]) {
    out.fill(0);
    let mut line = Vec::with_capacity(w.max(h));
    let mut left = Vec::with_capacity(w.max(h));
    let handle = |pts: &[(i32, i32)], line: &[u8], left: &mut Vec<u16>, out: &mut [u8]| {
        let len = line.len();
        left.clear();
        let mut run = 0u16;
        for &v in line {
            if v != 0 {
                run = run.saturating_add(1);
            } else {
                run = 0;
            }
            left.push(run);
        }
        let mut rrun = 0u16;
        for i in (0..len).rev() {
            if line[i] != 0 {
                rrun = rrun.saturating_add(1);
            } else {
                rrun = 0;
            }
            let m = left[i].min(rrun);
            let s = m.saturating_sub(1).min(255) as u8;
            let (x, y) = pts[i];
            let o = &mut out[y as usize * w + x as usize];
            if s > *o {
                *o = s;
            }
        }
    };
    // "\" диагонали
    let mut pts: Vec<(i32, i32)> = Vec::with_capacity(w.max(h));
    for start_x in 0..w {
        line.clear();
        pts.clear();
        let (mut x, mut y) = (start_x as i32, 0i32);
        while x < w as i32 && y < h as i32 {
            line.push(src[y as usize * w + x as usize]);
            pts.push((x, y));
            x += 1;
            y += 1;
        }
        handle(&pts, &line, &mut left, out);
    }
    for start_y in 1..h {
        line.clear();
        pts.clear();
        let (mut x, mut y) = (0i32, start_y as i32);
        while x < w as i32 && y < h as i32 {
            line.push(src[y as usize * w + x as usize]);
            pts.push((x, y));
            x += 1;
            y += 1;
        }
        handle(&pts, &line, &mut left, out);
    }
    // "/" диагонали
    for start_x in 0..w {
        line.clear();
        pts.clear();
        let (mut x, mut y) = (start_x as i32, 0i32);
        while x >= 0 && y < h as i32 {
            line.push(src[y as usize * w + x as usize]);
            pts.push((x, y));
            x -= 1;
            y += 1;
        }
        handle(&pts, &line, &mut left, out);
    }
    for start_y in 1..h {
        line.clear();
        pts.clear();
        let (mut x, mut y) = (w as i32 - 1, start_y as i32);
        while x >= 0 && y < h as i32 {
            line.push(src[y as usize * w + x as usize]);
            pts.push((x, y));
            x -= 1;
            y += 1;
        }
        handle(&pts, &line, &mut left, out);
    }
}

#[inline]
fn shifted_word(row: &[u64], k: usize, delta: i32) -> u64 {
    let nw = row.len();
    if delta >= 0 {
        let sh = delta as usize;
        let ws = sh >> 6;
        let bs = (sh & 63) as u32;
        let mut v = 0u64;
        if k + ws < nw {
            v |= row[k + ws] >> bs;
        }
        if bs > 0 && k + ws + 1 < nw {
            v |= row[k + ws + 1] << (64 - bs);
        }
        v
    } else {
        let sh = (-delta) as usize;
        let ws = sh >> 6;
        let bs = (sh & 63) as u32;
        let mut v = 0u64;
        if k >= ws {
            let idx = k - ws;
            v |= row[idx] << bs;
            if bs > 0 && idx >= 1 {
                v |= row[idx - 1] >> (64 - bs);
            }
        }
        v
    }
}

/// Точное диагональное замыкание поверх `closed_box`: для каждого d in 1..=r должно
/// выполняться (D(x-d,y-d)&D(x+d,y+d)) || (D(x-d,y+d)&D(x+d,y-d)), где D=diag_dil.
/// Считается побитово по строкам: O(h * r * w/64).
fn close_diag_exact(diag_dil: &[u8], closed_box: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
    if r == 0 {
        return closed_box.to_vec();
    }
    let nw = words_per_row(w);
    let rows = pack_bits(diag_dil, w, h);
    let tail = w & 63;
    let tail_mask = if tail == 0 { !0u64 } else { (1u64 << tail) - 1 };
    let out_rows: Vec<Vec<u8>> = crate::par::map(h, true, |y| {
        let mut valid = vec![!0u64; nw];
        for d in 1..=r {
            if y < d || y + d >= h {
                valid.fill(0);
                break;
            }
            let up = &rows[(y - d) * nw..(y - d + 1) * nw];
            let dn = &rows[(y + d) * nw..(y + d + 1) * nw];
            let dd = d as i32;
            for k in 0..nw {
                let a = shifted_word(up, k, -dd);
                let b = shifted_word(dn, k, dd);
                let c = shifted_word(dn, k, -dd);
                let e = shifted_word(up, k, dd);
                valid[k] &= (a & b) | (c & e);
            }
        }
        if nw > 0 {
            valid[nw - 1] &= tail_mask;
        }
        let mut row = vec![0u8; w];
        let base = y * w;
        for x in 0..w {
            let i = base + x;
            row[x] = closed_box[i];
            if row[x] == 0
                && diag_dil[i] != 0
                && (valid[x >> 6] >> (x & 63)) & 1 != 0
            {
                row[x] = 1;
            }
        }
        row
    });
    let mut out = vec![0u8; w * h];
    for (y, row) in out_rows.into_iter().enumerate() {
        out[y * w..(y + 1) * w].copy_from_slice(&row);
    }
    out
}

/// Замыкание как в Ink Studio: box closing радиуса ceil(gap/2), при gap>=3 — плюс
/// 45° диагональное замыкание.
pub fn close_barrier_cpu(barrier: &[u8], w: usize, h: usize, gap: usize) -> Vec<u8> {
    if gap == 0 || w == 0 || h == 0 {
        return barrier.to_vec();
    }
    let r_box = gap.div_ceil(2);
    let closed_box = morph_close_box(barrier, w, h, r_box);
    if gap < 3 {
        return closed_box;
    }
    let r_diag = (gap * 7 / 20).max(1);
    let diag_dil = dilute_diag(barrier, w, h, r_diag);
    close_diag_exact(&diag_dil, &closed_box, w, h, r_diag)
}

// ---------------------------------------------------------------------------
// Полигон, внешняя заливка, масштаб площади, AA
// ---------------------------------------------------------------------------

/// Бинарное покрытие полигона (0/1): центр пикселя внутри (x+0.5, y+0.5), правило чёт-нечет.
pub fn rasterize_polygon_bits(points: &[[f64; 2]], rect: WorkRect) -> BitPlane {
    let w = rect.w;
    let h = rect.h;
    let mut out = BitPlane::new(w, h);
    if w == 0 || h == 0 || points.len() < 3 {
        return out;
    }
    let np = points.len();
    let stride = out.stride;
    {
        crate::par::chunks_mut(&mut out.words, stride, true, |ry, row| {
            let py = rect.y as f64 + ry as f64 + 0.5;
            let mut xs: Vec<f64> = Vec::with_capacity(16);
            let mut j = np - 1;
            for i in 0..np {
                let (x1, y1) = (points[j][0], points[j][1]);
                let (x2, y2) = (points[i][0], points[i][1]);
                if (y1 <= py && y2 > py) || (y2 <= py && y1 > py) {
                    let t = (py - y1) / (y2 - y1);
                    xs.push(x1 + t * (x2 - x1));
                }
                j = i;
            }
            xs.sort_by(|a, b| a.total_cmp(b));
            for pair in xs.chunks_exact(2) {
                let x0 = pair[0] - rect.x as f64;
                let x1 = pair[1] - rect.x as f64;
                if x1 <= 0.0 || x0 >= w as f64 {
                    continue;
                }
                let start = (x0 - 0.5).ceil().max(0.0) as usize;
                let end = ((x1 - 0.5).ceil().max(0.0) as usize).min(w);
                if end > start {
                    set_range_bits(row, start, end);
                }
            }
        });
    }
    out
}

pub fn rasterize_polygon_binary(points: &[[f64; 2]], rect: WorkRect) -> Vec<u8> {
    rasterize_polygon_bits(points, rect).to_bytes()
}

/// Внешняя область: все не-барьерные пиксели вне полигона/на границе плюс всё, что с ними
/// связано через открытые (closed==0) пиксели. Построчные серии + union-find: линейно по
/// числу серий, а не по числу пикселей.
#[allow(dead_code)]
fn flood_exterior(poly_cov: &BitPlane, closed_barrier: &[u8], w: usize, h: usize) -> Vec<u8> {
    let n = w * h;
    if n == 0 {
        return Vec::new();
    }
    let row_runs: Vec<Vec<(usize, usize, bool)>> = crate::par::map(h, true, |y| {
        let base = y * w;
        let mut runs = Vec::new();
        let mut x = 0usize;
        while x < w {
            if !poly_cov.get(y, x) || closed_barrier[base + x] != 0 {
                x += 1;
                continue;
            }
            let x0 = x;
            while x < w && poly_cov.get(y, x) && closed_barrier[base + x] == 0 {
                x += 1;
            }
            let x1 = x;
            let outside = |xx: usize, yy: usize| !poly_cov.get(yy, xx) && closed_barrier[yy * w + xx] == 0;
            let mut seed = y == 0 || y + 1 == h || x0 == 0 || x1 == w;
            if !seed && x0 > 0 && outside(x0 - 1, y) {
                seed = true;
            }
            if !seed && x1 < w && outside(x1, y) {
                seed = true;
            }
            if !seed && y > 0 {
                for xx in x0..x1 {
                    if outside(xx, y - 1) {
                        seed = true;
                        break;
                    }
                }
            }
            if !seed && y + 1 < h {
                for xx in x0..x1 {
                    if outside(xx, y + 1) {
                        seed = true;
                        break;
                    }
                }
            }
            runs.push((x0, x1, seed));
        }
        runs
    });
    let mut row_off = Vec::with_capacity(h + 1);
    let mut total = 0usize;
    for r in &row_runs {
        row_off.push(total);
        total += r.len();
    }
    row_off.push(total);
    if total > 4_000_000 {
        return flood_exterior_legacy(poly_cov, closed_barrier, w, h);
    }
    let mut parent: Vec<u32> = (0..total as u32).collect();
    fn find(parent: &mut [u32], mut x: u32) -> u32 {
        while parent[x as usize] != x {
            let p = parent[x as usize];
            parent[x as usize] = parent[p as usize];
            x = parent[x as usize];
        }
        x
    }
    for y in 0..h.saturating_sub(1) {
        let a = &row_runs[y];
        let b = &row_runs[y + 1];
        let (oa, ob) = (row_off[y], row_off[y + 1]);
        let (mut i, mut j) = (0usize, 0usize);
        while i < a.len() && j < b.len() {
            let (a0, a1, _) = a[i];
            let (b0, b1, _) = b[j];
            if a1 <= b0 {
                i += 1;
                continue;
            }
            if b1 <= a0 {
                j += 1;
                continue;
            }
            let ra = find(&mut parent, (oa + i) as u32);
            let rb = find(&mut parent, (ob + j) as u32);
            if ra != rb {
                parent[ra as usize] = rb;
            }
            if a1 < b1 {
                i += 1;
            } else if b1 < a1 {
                j += 1;
            } else {
                i += 1;
                j += 1;
            }
        }
    }
    let mut root_seed = vec![false; total];
    for (y, runs) in row_runs.iter().enumerate() {
        let o = row_off[y];
        for (i, &(_, _, seed)) in runs.iter().enumerate() {
            if seed {
                let r = find(&mut parent, (o + i) as u32) as usize;
                root_seed[r] = true;
            }
        }
    }
    let mut marked = vec![false; total];
    for (y, runs) in row_runs.iter().enumerate() {
        let o = row_off[y];
        for i in 0..runs.len() {
            let r = find(&mut parent, (o + i) as u32) as usize;
            marked[o + i] = root_seed[r];
        }
    }
    let mut ext = vec![0u8; n];
    {
        crate::par::chunks_mut(&mut ext, w, true, |y, row| {
            let o = row_off[y];
            for (i, &(x0, x1, _)) in row_runs[y].iter().enumerate() {
                if marked[o + i] {
                    row[x0..x1].fill(1);
                }
            }
        });
    }
    ext
}

/// Маска заливки: внешние области через серии + сразу запись маски (без массива exterior).
/// Маска заливки в упакованных битах: внешние области через серии + сразу запись маски.
fn build_mask_bits_from_flood(
    poly_cov: &BitPlane,
    barrier: &[u8],
    closed_barrier: ClosedRef<'_>,
    active_alpha: &[u8],
    unfilled: bool,
    w: usize,
    h: usize,
) -> BitPlane {
    struct RowRuns {
        cand: Vec<(usize, usize, bool)>,
        gaps: Vec<(usize, usize)>,
        out_runs: Vec<(usize, usize)>,
    }
    let stride = poly_cov.stride;
    let rows_data: Vec<RowRuns> = crate::par::map(h, true, |y| {
        let base = y * w;
        let bar = &barrier[base..base + w];
        let prow = &poly_cov.words[y * stride..(y + 1) * stride];
        let mut cand: Vec<(usize, usize, bool)> = Vec::new();
        let mut gaps: Vec<(usize, usize)> = Vec::new();
        let mut out_runs: Vec<(usize, usize)> = Vec::new();
        let push_cand = |cand: &mut Vec<(usize, usize, bool)>, a: usize, b: usize| {
            if let Some(last) = cand.last_mut() {
                if last.1 == a {
                    last.1 = b;
                    return;
                }
            }
            cand.push((a, b, false));
        };
        let push_gap = |gaps: &mut Vec<(usize, usize)>, a: usize, b: usize| {
            if let Some(last) = gaps.last_mut() {
                if last.1 == a {
                    last.1 = b;
                    return;
                }
            }
            gaps.push((a, b));
        };
        let push_out = |outs: &mut Vec<(usize, usize)>, a: usize, b: usize| {
            if let Some(last) = outs.last_mut() {
                if last.1 == a {
                    last.1 = b;
                    return;
                }
            }
            outs.push((a, b));
        };
        let mut x = 0usize;
        while x < w {
            let aligned_chunk = (x & 63) == 0 && x + 64 <= w;
            if aligned_chunk {
                let pw = prow[x >> 6];
                let mut any_closed = false;
                for k in 0..8 {
                    if closed_barrier.any8(base + x + k * 8, 0) {
                        any_closed = true;
                        break;
                    }
                }
                if !any_closed {
                    if pw == 0 {
                        push_out(&mut out_runs, x, x + 64);
                        x += 64;
                        continue;
                    }
                    if pw == u64::MAX {
                        push_cand(&mut cand, x, x + 64);
                        x += 64;
                        continue;
                    }
                }
            }
            let end = if aligned_chunk { x + 64 } else { w };
            while x < end {
                let po = ((prow[x >> 6] >> (x & 63)) & 1) != 0;
                let c = closed_barrier.is_set(base + x);
                if po && !c {
                    let x0 = x;
                    x += 1;
                    while x < end {
                        let p2 = ((prow[x >> 6] >> (x & 63)) & 1) != 0;
                        if !p2 || closed_barrier.is_set(base + x) {
                            break;
                        }
                        x += 1;
                    }
                    push_cand(&mut cand, x0, x);
                } else if po && c && bar[x] == 0 {
                    let x0 = x;
                    x += 1;
                    while x < end
                        && ((prow[x >> 6] >> (x & 63)) & 1) != 0
                        && closed_barrier.is_set(base + x)
                        && bar[x] == 0
                    {
                        x += 1;
                    }
                    push_gap(&mut gaps, x0, x);
                } else if !po && !c {
                    let x0 = x;
                    x += 1;
                    while x < end {
                        let p2 = ((prow[x >> 6] >> (x & 63)) & 1) != 0;
                        if p2 || closed_barrier.is_set(base + x) {
                            break;
                        }
                        x += 1;
                    }
                    push_out(&mut out_runs, x0, x);
                } else {
                    x += 1;
                }
            }
        }
        RowRuns { cand, gaps, out_runs }
    });
    let mut row_off = Vec::with_capacity(h + 1);
    let mut total = 0usize;
    for r in &rows_data {
        row_off.push(total);
        total += r.cand.len();
    }
    row_off.push(total);
    if total > 4_000_000 {
        let closed_bytes = closed_barrier.to_bytes();
        let ext = flood_exterior_legacy(poly_cov, &closed_bytes, w, h);
        let mut mask = BitPlane::new(w, h);
        let stride = mask.stride;
        {
            crate::par::chunks_mut(&mut mask.words, stride, true, |y, row| {
                let base = y * w;
                for x in 0..w {
                    let i = base + x;
                    if poly_cov.get(y, x) && ext[i] == 0 && barrier[i] == 0 {
                        if unfilled && active_alpha[i] > 24 {
                            continue;
                        }
                        row[x >> 6] |= 1u64 << (x & 63);
                    }
                }
            });
        }
        return mask;
    }
    let mut parent: Vec<u32> = (0..total as u32).collect();
    fn find(parent: &mut [u32], mut x: u32) -> u32 {
        while parent[x as usize] != x {
            let p = parent[x as usize];
            parent[x as usize] = parent[p as usize];
            x = parent[x as usize];
        }
        x
    }
    for y in 0..h.saturating_sub(1) {
        let a = &rows_data[y].cand;
        let b = &rows_data[y + 1].cand;
        let (oa, ob) = (row_off[y], row_off[y + 1]);
        let (mut i, mut j) = (0usize, 0usize);
        while i < a.len() && j < b.len() {
            let (a0, a1, _) = a[i];
            let (b0, b1, _) = b[j];
            if a1 <= b0 {
                i += 1;
                continue;
            }
            if b1 <= a0 {
                j += 1;
                continue;
            }
            let ra = find(&mut parent, (oa + i) as u32);
            let rb = find(&mut parent, (ob + j) as u32);
            if ra != rb {
                parent[ra as usize] = rb;
            }
            if a1 < b1 {
                i += 1;
            } else if b1 < a1 {
                j += 1;
            } else {
                i += 1;
                j += 1;
            }
        }
    }
    let seeds: Vec<Vec<bool>> = crate::par::map(h, true, |y| {
        let base = y * w;
        let rd = &rows_data[y];
        let outside = |i: usize| {
            let yy = i / w;
            let xx = i - yy * w;
            !poly_cov.get(yy, xx) && !closed_barrier.is_set(i)
        };
        let intersects = |runs: &[(usize, usize)], a: usize, b: usize| {
            let idx = runs.partition_point(|&(_, e)| e <= a);
            idx < runs.len() && runs[idx].0 < b
        };
        rd.cand
            .iter()
            .map(|&(x0, x1, _)| {
                let mut s = y == 0 || y + 1 == h || x0 == 0 || x1 == w;
                if !s && x0 > 0 && outside(base + x0 - 1) {
                    s = true;
                }
                if !s && x1 < w && outside(base + x1) {
                    s = true;
                }
                if !s && y > 0 && intersects(&rows_data[y - 1].out_runs, x0, x1) {
                    s = true;
                }
                if !s && y + 1 < h && intersects(&rows_data[y + 1].out_runs, x0, x1) {
                    s = true;
                }
                s
            })
            .collect()
    });
    let mut root_seed = vec![false; total];
    for (y, seeds_y) in seeds.iter().enumerate() {
        let o = row_off[y];
        for (i, &seed) in seeds_y.iter().enumerate() {
            if seed {
                let r = find(&mut parent, (o + i) as u32) as usize;
                root_seed[r] = true;
            }
        }
    }
    let mut marked = vec![false; total];
    for (y, rd) in rows_data.iter().enumerate() {
        let o = row_off[y];
        for i in 0..rd.cand.len() {
            let r = find(&mut parent, (o + i) as u32) as usize;
            marked[o + i] = root_seed[r];
        }
    }
    let mut mask = BitPlane::new(w, h);
    let stride = mask.stride;
    {
        crate::par::chunks_mut(&mut mask.words, stride, true, |y, row| {
            let rd = &rows_data[y];
            let o = row_off[y];
            let mut ci = 0usize;
            let mut gi = 0usize;
            loop {
                while ci < rd.cand.len() && marked[o + ci] {
                    ci += 1;
                }
                let cnext = if ci < rd.cand.len() { Some((rd.cand[ci].0, rd.cand[ci].1, 0u8)) } else { None };
                let gnext = if gi < rd.gaps.len() { Some((rd.gaps[gi].0, rd.gaps[gi].1, 1u8)) } else { None };
                let next = match (cnext, gnext) {
                    (Some(a), Some(b)) => {
                        if a.0 <= b.0 { a } else { b }
                    }
                    (Some(a), None) => a,
                    (None, Some(b)) => b,
                    (None, None) => break,
                };
                if next.2 == 0 {
                    ci += 1;
                } else {
                    gi += 1;
                }
                if next.1 > next.0 {
                    set_range_bits(row, next.0, next.1);
                }
            }
            if unfilled {
                let base = y * w;
                for wi in 0..stride {
                    let mut word = row[wi];
                    let mut m = word;
                    while m != 0 {
                        let bit = m.trailing_zeros() as usize;
                        let x = wi * 64 + bit;
                        if x < w && active_alpha[base + x] > 24 {
                            word &= !(1u64 << bit);
                        }
                        m &= m - 1;
                    }
                    row[wi] = word;
                }
            }
        });
    }
    mask
}

fn barrier_runs(barrier: &[u8], w: usize, h: usize) -> Vec<Vec<(usize, usize)>> {
    crate::par::map(h, true, |y| {
        let row = &barrier[y * w..(y + 1) * w];
        let mut runs = Vec::new();
        let mut x = 0usize;
        while x < w {
            if x + 8 <= w && u64::from_le_bytes(row[x..x + 8].try_into().unwrap_or([0u8; 8])) == 0 {
                x += 8;
                continue;
            }
            if row[x] == 0 {
                x += 1;
                continue;
            }
            let x0 = x;
            x += 1;
            while x < w && row[x] != 0 {
                x += 1;
            }
            runs.push((x0, x));
        }
        runs
    })
}

/// Внешняя область (резервный сканирующий вариант; используется при огромном числе серий).
fn flood_exterior_legacy(poly_cov: &BitPlane, closed_barrier: &[u8], w: usize, h: usize) -> Vec<u8> {
    let n = w * h;
    let mut ext = vec![0u8; n];
    // Пиксели вне полигона уже считаются внешними; ищем только внутренние открытые
    // пиксели, соседние с внешним миром (или с краем), и заливаем только внутренность
    // полигона. Так замкнутый контур вообще не обходит 640k внешних пикселей.
    let seeds_rows: Vec<Vec<(usize, usize)>> = crate::par::map(h, true, |y| {
        let row = y * w;
        let mut v = Vec::new();
        for x in 0..w {
            let i = row + x;
            if !poly_cov.get(y, x) || closed_barrier[i] != 0 {
                continue;
            }
            let border = x == 0 || y == 0 || x + 1 == w || y + 1 == h;
            let outside = |j: usize| {
                let yy = j / w;
                let xx = j % w;
                !poly_cov.get(yy, xx) && closed_barrier[j] == 0
            };
            let touch = border
                || (x > 0 && outside(i - 1))
                || (x + 1 < w && outside(i + 1))
                || (y > 0 && outside(i - w))
                || (y + 1 < h && outside(i + w));
            if touch {
                v.push((x, y));
            }
        }
        v
    });
    let mut stack: Vec<(usize, usize)> = Vec::with_capacity(1024);
    for mut v in seeds_rows {
        stack.append(&mut v);
    }
    while let Some((sx, sy)) = stack.pop() {
        let row = sy * w;
        if ext[row + sx] != 0 || closed_barrier[row + sx] != 0 || !poly_cov.get(sy, sx) {
            continue;
        }
        let mut xl = sx;
        while xl > 0 && ext[row + xl - 1] == 0 && closed_barrier[row + xl - 1] == 0 && poly_cov.get(sy, xl - 1) {
            xl -= 1;
        }
        let mut xr = sx;
        while xr + 1 < w && ext[row + xr + 1] == 0 && closed_barrier[row + xr + 1] == 0 && poly_cov.get(sy, xr + 1) {
            xr += 1;
        }
        for x in xl..=xr {
            ext[row + x] = 1;
        }
        for ny in [sy.checked_sub(1), (sy + 1 < h).then_some(sy + 1)].into_iter().flatten() {
            let nrow = ny * w;
            let mut in_span = false;
            for x in xl..=xr {
                let open = ext[nrow + x] == 0 && closed_barrier[nrow + x] == 0 && poly_cov.get(ny, x);
                if open && !in_span {
                    stack.push((x, ny));
                    in_span = true;
                } else if !open {
                    in_span = false;
                }
            }
        }
    }
    ext
}

#[inline]
fn has_empty_within(
    mask: &[u8],
    barrier: &[u8],
    x: usize,
    y: usize,
    radius: i32,
    w: usize,
    h: usize,
) -> bool {
    for dy in -radius..=radius {
        let yy = y as i32 + dy;
        if yy < 0 || yy >= h as i32 {
            continue;
        }
        let rem = radius - dy.abs();
        let x0 = (x as i32 - rem).max(0) as usize;
        let x1 = (x as i32 + rem).min(w as i32 - 1) as usize;
        let row = yy as usize * w;
        for xx in x0..=x1 {
            let i = row + xx;
            if barrier[i] == 0 && mask[i] == 0 {
                return true;
            }
        }
    }
    false
}

/// Центрально-защищённое расширение (как Ink Studio `apply_area_scale`):
/// - scale<0: эрозия квадратом радиуса |scale|;
/// - scale>0: расширение только в пиксели исходного барьера, пока dist_in <= dist_ext.
pub fn apply_area_scale(mask: &mut [u8], barrier: &[u8], w: usize, h: usize, scale: i32) {
    let s = scale.clamp(-MAX_SCALE, MAX_SCALE);
    if s == 0 || w == 0 || h == 0 {
        return;
    }
    let n = w * h;
    if s < 0 {
        let r = (-s) as usize;
        let mut a = vec![0u8; n];
        erode_1d_h(mask, w, h, r, &mut a);
        let mut b = vec![0u8; n];
        erode_1d_v(&a, w, h, r, &mut b);
        mask.copy_from_slice(&b);
        return;
    }
    if s == 1 {
        // Один шаг: к маске добавляются только пиксели барьера, соседние с исходной маской.
        let mut add = vec![0u8; n];
        {
            crate::par::chunks_mut(&mut add, w, true, |y, row| {
                let base = y * w;
                for x in 0..w {
                    let i = base + x;
                    if mask[i] != 0 || barrier[i] == 0 {
                        continue;
                    }
                    let touch = (x > 0 && mask[i - 1] != 0)
                        || (x + 1 < w && mask[i + 1] != 0)
                        || (y > 0 && mask[i - w] != 0)
                        || (y + 1 < h && mask[i + w] != 0);
                    if touch {
                        row[x] = 1;
                    }
                }
            });
        }
        {
            crate::par::chunks_mut(&mut mask[..n], w, true, |y, row| {
                let base = y * w;
                for x in 0..w {
                    if add[base + x] != 0 {
                        row[x] = 1;
                    }
                }
            });
        }
        return;
    }
    let steps = s as usize;
    // Точный BFS по барьеру от границы mask на глубину steps. Условие
    // nd <= dist_ext(p) эквивалентно отсутствию «пустого» пикселя (barrier==0 && mask==0)
    // в манхэттенском ромбе радиуса nd-1. Это даёт O(граница*steps^2) вместо двух
    // полных последовательных проходов по всему рабочему прямоугольнику.
    let seed_rows: Vec<Vec<usize>> = crate::par::map(h, true, |y| {
        let row = y * w;
        let mut v = Vec::new();
        for x in 0..w {
            let i = row + x;
            if mask[i] == 0 {
                continue;
            }
            if x > 0 && barrier[i - 1] != 0 {
                v.push(i - 1);
            }
            if x + 1 < w && barrier[i + 1] != 0 {
                v.push(i + 1);
            }
            if y > 0 && barrier[i - w] != 0 {
                v.push(i - w);
            }
            if y + 1 < h && barrier[i + w] != 0 {
                v.push(i + w);
            }
        }
        v
    });
    // state: 0 — не посещён, 1 — отклонён, d+1 — принят на глубине d.
    let mut state = vec![0u8; n];
    let mut queue: Vec<usize> = Vec::with_capacity(1024);
    for row in seed_rows {
        for p in row {
            if state[p] == 0 && barrier[p] != 0 && mask[p] == 0 {
                state[p] = 2;
                mask[p] = 1;
                queue.push(p);
            }
        }
    }
    let mut qh = 0usize;
    while qh < queue.len() {
        let cur = queue[qh];
        qh += 1;
        let d = (state[cur] - 1) as usize;
        if d >= steps {
            continue;
        }
        let x = cur % w;
        let y = cur / w;
        let nd = d + 1;
        let mut try_n = |ni: usize| {
            if barrier[ni] == 0 || state[ni] != 0 {
                return;
            }
            if !has_empty_within(mask, barrier, ni % w, ni / w, nd as i32 - 1, w, h) {
                state[ni] = (nd + 1) as u8;
                mask[ni] = 1;
                queue.push(ni);
            } else {
                state[ni] = 1;
            }
        };
        if x > 0 {
            try_n(cur - 1);
        }
        if x + 1 < w {
            try_n(cur + 1);
        }
        if y > 0 {
            try_n(cur - w);
        }
        if y + 1 < h {
            try_n(cur + w);
        }
    }
}

/// Сглаживание: как Ink Studio `binary_mask_to_coverage` (3×3 гауссовы веса на барьере).
pub fn binary_mask_to_coverage(mask: &[u8], barrier: &[u8], edge_softness: &[u8], w: usize, h: usize, anti_alias: bool) -> Vec<u8> {
    if !anti_alias {
        let n = w * h;
        let mut out = vec![0u8; n];
        crate::par::chunks_mut(&mut out, w, true, |y, row| {
            let base = y * w;
            for x in 0..w {
                row[x] = if mask[base + x] != 0 { 255 } else { 0 };
            }
        });
        return out;
    }
    let runs = barrier_runs(barrier, w, h);
    binary_mask_to_coverage_runs(mask, barrier, edge_softness, w, h, anti_alias, &runs)
}

fn binary_mask_to_coverage_runs(
    mask: &[u8],
    barrier: &[u8],
    edge_softness: &[u8],
    w: usize,
    h: usize,
    anti_alias: bool,
    runs: &[Vec<(usize, usize)>],
) -> Vec<u8> {
    let n = w * h;
    let has_soft = edge_softness.len() == n;
    let mut out = vec![0u8; n];
    crate::par::chunks_mut(&mut out, w, true, |y, row| {
        let base = y * w;
        let mrow = &mask[base..base + w];
        let mut x = 0usize;
        while x + 8 <= w {
            let word = u64::from_le_bytes(mrow[x..x + 8].try_into().unwrap_or([0u8; 8]));
            if word & 0xFEFE_FEFE_FEFE_FEFE == 0 {
                row[x..x + 8].copy_from_slice(&word.wrapping_mul(255).to_le_bytes());
            } else {
                for k in 0..8 {
                    row[x + k] = if mrow[x + k] != 0 { 255 } else { 0 };
                }
            }
            x += 8;
        }
        while x < w {
            row[x] = if mrow[x] != 0 { 255 } else { 0 };
            x += 1;
        }
        if !anti_alias {
            return;
        }
        let has_up = y > 0;
        let has_dn = y + 1 < h;
        for &(x0, x1) in &runs[y] {
            for x in x0..x1 {
                if mask[base + x] != 0 {
                    continue;
                }
                let i = base + x;
                let has_l = x > 0;
                let has_r = x + 1 < w;
                let mut n4 = 0u32;
                let mut n_diag = 0u32;
                if has_l && mask[i - 1] != 0 {
                    n4 += 1;
                }
                if has_r && mask[i + 1] != 0 {
                    n4 += 1;
                }
                if has_up && mask[i - w] != 0 {
                    n4 += 1;
                }
                if has_dn && mask[i + w] != 0 {
                    n4 += 1;
                }
                if n4 == 0 {
                    continue;
                }
                if has_up && has_l && mask[i - w - 1] != 0 {
                    n_diag += 1;
                }
                if has_up && has_r && mask[i - w + 1] != 0 {
                    n_diag += 1;
                }
                if has_dn && has_l && mask[i + w - 1] != 0 {
                    n_diag += 1;
                }
                if has_dn && has_r && mask[i + w + 1] != 0 {
                    n_diag += 1;
                }
                let w_gauss = n4 * 2 + n_diag;
                let geom = ((w_gauss * 255 + 8) / 16).min(210) as u8;
                let tol_cov = if has_soft { edge_softness[i] } else { 0 };
                row[x] = geom.max(tol_cov);
            }
        }
    });
    let _ = barrier;
    out
}

/// Собрать финальное покрытие 0..255 из уже посчитанных компонент (барьер, мягкость, закрытый
/// барьер). Используется и CPU-путём, и GPU-путём (GPU ускоряет `close_barrier`).
pub fn finish_coverage(
    work: &EncloseWork,
    barrier: &[u8],
    softness: &[u8],
    closed_barrier: &[u8],
    opts: &EncloseFillOptions,
) -> Vec<u8> {
    finish_coverage_data(work, barrier, softness, ClosedRef::Bytes(closed_barrier), opts)
}

enum MaskData {
    Bits(BitPlane),
    Bytes(Vec<u8>),
}

/// Посчитать бинарную маску заливки (биты для быстрого пути, байты для area_scale) и
/// серии барьера.
fn compute_mask_data(
    work: &EncloseWork,
    barrier: &[u8],
    closed_barrier: ClosedRef<'_>,
    opts: &EncloseFillOptions,
) -> (MaskData, Vec<Vec<(usize, usize)>>) {
    let w = work.rect.w;
    let h = work.rect.h;
    let n = w * h;
    let unfilled = opts.target == EncloseTarget::UnfilledOnly && work.active_alpha.len() == n;
    let fused_scale1 = opts.area_scale == 1;
    let mut mask = build_mask_bits_from_flood(&work.poly_cov, barrier, closed_barrier, &work.active_alpha, unfilled, w, h);
    let runs = barrier_runs(barrier, w, h);
    if fused_scale1 {
        let stride = mask.stride;
        let snapshot = mask.clone();
        crate::par::chunks_mut(&mut mask.words, stride, true, |y, row| {
            let base = y * w;
            let has_up = y > 0;
            let has_dn = y + 1 < h;
            for &(x0, x1) in &runs[y] {
                for x in x0..x1 {
                    let has_l = x > 0;
                    let has_r = x + 1 < w;
                    let near = (has_l && snapshot.get(y, x - 1) && barrier[base + x - 1] == 0)
                        || (has_r && snapshot.get(y, x + 1) && barrier[base + x + 1] == 0)
                        || (has_up && snapshot.get(y - 1, x) && barrier[base - w + x] == 0)
                        || (has_dn && snapshot.get(y + 1, x) && barrier[base + w + x] == 0);
                    if near {
                        row[x >> 6] |= 1u64 << (x & 63);
                    }
                }
            }
        });
        (MaskData::Bits(mask), runs)
    } else if opts.area_scale != 0 {
        let mut bytes = mask.to_bytes();
        apply_area_scale(&mut bytes, barrier, w, h, opts.area_scale);
        (MaskData::Bytes(bytes), runs)
    } else {
        (MaskData::Bits(mask), runs)
    }
}

/// То же, но закрытый барьер может быть упакованными битами (GPU-путь без распаковки).
pub fn finish_coverage_data(
    work: &EncloseWork,
    barrier: &[u8],
    softness: &[u8],
    closed_barrier: ClosedRef<'_>,
    opts: &EncloseFillOptions,
) -> Vec<u8> {
    let opts = opts.normalized();
    let w = work.rect.w;
    let h = work.rect.h;
    let (mask, runs) = compute_mask_data(work, barrier, closed_barrier, &opts);
    let bytes = match mask {
        MaskData::Bits(p) => p.to_bytes(),
        MaskData::Bytes(b) => b,
    };
    binary_mask_to_coverage_runs(&bytes, barrier, softness, w, h, opts.anti_alias, &runs)
}


/// Build the work struct from pixels the engine read inside `rect` (straight RGBA8 reference
/// pixels and the target surface alpha for UnfilledOnly).
#[allow(clippy::too_many_arguments)]
pub fn prepare_work_data(
    rect: WorkRect,
    ref_rgba: Vec<[u8; 4]>,
    active_alpha: Vec<u8>,
    points: &[[f64; 2]],
    doc_bg: Option<[u8; 3]>,
    opts: &EncloseFillOptions,
) -> Option<EncloseWork> {
    let opts = opts.normalized();
    if rect.is_empty() || rect.len() > 96_000_000 || ref_rgba.len() != rect.len() {
        return None;
    }
    let (has_opaque_bg, bg_rgb) = infer_background(&ref_rgba, rect.w, rect.h, opts.refer, doc_bg);
    let tol = (opts.tolerance as i32).max(16);
    let alpha_thresh = (255 - tol).min(36);
    let aa_band = (tol.max(24) * 2).clamp(32, 128);
    let poly_cov = rasterize_polygon_bits(points, rect);
    let active_alpha = if opts.target == EncloseTarget::UnfilledOnly && active_alpha.len() == rect.len() { active_alpha } else { Vec::new() };
    Some(EncloseWork { rect, ref_rgba, poly_cov, active_alpha, has_opaque_bg, bg_rgb, tol, alpha_thresh, aa_band })
}

/// Full CPU pipeline: barrier → gap closing → binary mask → area scale → AA coverage.
pub fn build_coverage_cpu(work: &EncloseWork, opts: &EncloseFillOptions) -> Option<Vec<u8>> {
    let opts = opts.normalized();
    let (barrier, softness) = extract_barrier(work, opts.anti_alias);
    let closed = close_barrier_cpu(&barrier, work.rect.w, work.rect.h, opts.close_gap as usize);
    if closed.len() != work.rect.len() {
        return None;
    }
    Some(finish_coverage_data(work, &barrier, &softness, ClosedRef::Bytes(&closed), &opts))
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Reference pixels over the canvas, painted by `f`.
    fn ref_image(w: u32, h: u32, mut f: impl FnMut(i32, i32) -> [u8; 4]) -> Vec<[u8; 4]> {
        let mut px = vec![[0u8; 4]; (w * h) as usize];
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                px[y as usize * w as usize + x as usize] = f(x, y);
            }
        }
        px
    }

    fn rect_slice<T: Copy>(img: &[T], w: u32, rect: WorkRect) -> Vec<T> {
        let mut out = Vec::with_capacity(rect.len());
        for yy in 0..rect.h {
            let row = (rect.y as usize + yy) * w as usize + rect.x as usize;
            out.extend_from_slice(&img[row..row + rect.w]);
        }
        out
    }

    fn coverage_of(w: u32, h: u32, img: &[[u8; 4]], active_alpha: &[u8], pts: &[[f64; 2]], opts: &EncloseFillOptions) -> (WorkRect, Vec<u8>) {
        let rect = enclose_work_rect(pts, opts, w, h).expect("work rect");
        let sub = rect_slice(img, w, rect);
        let alpha = if active_alpha.is_empty() { Vec::new() } else { rect_slice(active_alpha, w, rect) };
        let work = prepare_work_data(rect, sub, alpha, pts, None, opts).expect("work");
        let cov = build_coverage_cpu(&work, opts).expect("coverage");
        (rect, cov)
    }

    fn at(rect: &WorkRect, cov: &[u8], x: i32, y: i32) -> u8 {
        cov[(y - rect.y) as usize * rect.w + (x - rect.x) as usize]
    }

    #[test]
    fn simple_enclosed_circle_fills_inside_only() {
        let (w, h) = (160u32, 160u32);
        let img = ref_image(w, h, |x, y| {
            let dx = x as f64 + 0.5 - 80.0;
            let dy = y as f64 + 0.5 - 80.0;
            let r = (dx * dx + dy * dy).sqrt();
            if (48.0..=51.0).contains(&r) { [0, 0, 0, 255] } else { [0; 4] }
        });
        let pts = [[10.0, 10.0], [150.0, 10.0], [150.0, 150.0], [10.0, 150.0]];
        let opts = EncloseFillOptions { refer: ReferMode::Active, close_gap: 0, area_scale: 0, ..Default::default() };
        let (rect, cov) = coverage_of(w, h, &img, &[], &pts, &opts);
        assert_eq!(at(&rect, &cov, 80, 80), 255, "inside the ring is filled");
        assert_eq!(at(&rect, &cov, 20, 20), 0, "outside the ring stays empty");
    }

    #[test]
    fn gap_bridged_with_close_gap_but_not_zero() {
        let (w, h) = (170u32, 170u32);
        let img = ref_image(w, h, |x, y| {
            let dx = x as f64 + 0.5 - 85.0;
            let dy = y as f64 + 0.5 - 85.0;
            let r = (dx * dx + dy * dy).sqrt();
            if (48.0..=52.0).contains(&r) && dy.atan2(dx).to_degrees().abs() > 10.0 { [0, 0, 0, 255] } else { [0; 4] }
        });
        let pts = [[15.0, 15.0], [155.0, 15.0], [155.0, 155.0], [15.0, 155.0]];
        let opts0 = EncloseFillOptions { refer: ReferMode::Active, close_gap: 0, area_scale: 0, ..Default::default() };
        let (r0, c0) = coverage_of(w, h, &img, &[], &pts, &opts0);
        assert_eq!(at(&r0, &c0, 85, 85), 0, "without closing the gap the fill leaks out");
        let opts20 = EncloseFillOptions { close_gap: 20, ..opts0.clone() };
        let (r20, c20) = coverage_of(w, h, &img, &[], &pts, &opts20);
        assert_eq!(at(&r20, &c20, 85, 85), 255, "closing the gap keeps the interior");
        assert_eq!(at(&r20, &c20, 20, 20), 0);
    }

    #[test]
    fn area_scale_expands_into_line() {
        let (w, h) = (120u32, 120u32);
        let img = ref_image(w, h, |x, y| {
            let dx = x as f64 + 0.5 - 60.0;
            let dy = y as f64 + 0.5 - 50.0;
            let r = (dx * dx + dy * dy).sqrt();
            if (30.0..=34.0).contains(&r) { [0, 0, 0, 255] } else { [0; 4] }
        });
        let pts = [[5.0, 5.0], [115.0, 5.0], [115.0, 100.0], [5.0, 100.0]];
        let opts = EncloseFillOptions { refer: ReferMode::Active, close_gap: 0, area_scale: 2, ..Default::default() };
        let (rect, cov) = coverage_of(w, h, &img, &[], &pts, &opts);
        assert_eq!(at(&rect, &cov, 60, 50), 255);
        assert!(at(&rect, &cov, 60, 50 - 30) > 0 || at(&rect, &cov, 60, 50 - 31) > 0, "expansion reaches the line");
    }

    #[test]
    fn unfilled_only_skips_existing_paint() {
        let (w, h) = (120u32, 120u32);
        // The reference (barrier) is the ring; the target layer already has paint inside
        // (reported only through `active_alpha`, as when the reference is another source).
        let mut alpha = vec![0u8; (w * h) as usize];
        alpha[60 * w as usize + 60] = 255;
        alpha[60 * w as usize + 61] = 255;
        let img = ref_image(w, h, |x, y| {
            let dx = x as f64 + 0.5 - 60.0;
            let dy = y as f64 + 0.5 - 60.0;
            let r = (dx * dx + dy * dy).sqrt();
            if (35.0..=38.0).contains(&r) { [0, 0, 0, 255] } else { [0; 4] }
        });
        let pts = [[5.0, 5.0], [115.0, 5.0], [115.0, 115.0], [5.0, 115.0]];
        let opts = EncloseFillOptions { refer: ReferMode::Active, close_gap: 0, area_scale: 0, target: EncloseTarget::UnfilledOnly, ..Default::default() };
        let (rect, cov) = coverage_of(w, h, &img, &alpha, &pts, &opts);
        assert_eq!(at(&rect, &cov, 60, 60), 0);
        assert_eq!(at(&rect, &cov, 61, 60), 0);
        assert_eq!(at(&rect, &cov, 60, 61), 255);
    }

    #[test]
    fn polygon_raster_matches_center_rule() {
        let rect = WorkRect { x: 0, y: 0, w: 20, h: 20 };
        let poly = [[2.0, 3.0], [14.0, 3.0], [14.0, 11.0], [2.0, 11.0]];
        let cov = rasterize_polygon_binary(&poly, rect);
        let at = |x: usize, y: usize| cov[y * 20 + x];
        assert_eq!(at(1, 2), 0);
        assert_eq!(at(2, 3), 1);
        assert_eq!(at(13, 10), 1);
        assert_eq!(at(14, 11), 0);
    }

    // --- naive closing reference (small tests only) ---
    fn dil_h(src: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
        let mut dst = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                dst[y * w + x] = u8::from((x.saturating_sub(r)..=(x + r).min(w - 1)).any(|xx| src[y * w + xx] != 0));
            }
        }
        dst
    }
    fn dil_v(src: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
        let mut dst = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                dst[y * w + x] = u8::from((y.saturating_sub(r)..=(y + r).min(h - 1)).any(|yy| src[yy * w + x] != 0));
            }
        }
        dst
    }
    fn ero_h(src: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
        let mut dst = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                dst[y * w + x] = u8::from((x.saturating_sub(r)..=(x + r).min(w - 1)).all(|xx| src[y * w + xx] != 0));
            }
        }
        dst
    }
    fn ero_v(src: &[u8], w: usize, h: usize, r: usize) -> Vec<u8> {
        let mut dst = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                dst[y * w + x] = u8::from((y.saturating_sub(r)..=(y + r).min(h - 1)).all(|yy| src[yy * w + x] != 0));
            }
        }
        dst
    }
    fn closing_ref(barrier: &[u8], w: usize, h: usize, gap: usize) -> Vec<u8> {
        if gap == 0 {
            return barrier.to_vec();
        }
        let r_box = gap.div_ceil(2);
        let closed_box = ero_v(&ero_h(&dil_v(&dil_h(barrier, w, h, r_box), w, h, r_box), w, h, r_box), w, h, r_box);
        if gap < 3 {
            return closed_box;
        }
        let r_diag = (gap * 7 / 20).max(1);
        let mut diag_dil = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let mut hit = barrier[y * w + x] != 0;
                if !hit {
                    for d in 1..=r_diag {
                        let c = [
                            x >= d && y >= d && barrier[(y - d) * w + (x - d)] != 0,
                            x + d < w && y + d < h && barrier[(y + d) * w + (x + d)] != 0,
                            x + d < w && y >= d && barrier[(y - d) * w + (x + d)] != 0,
                            x >= d && y + d < h && barrier[(y + d) * w + (x - d)] != 0,
                        ];
                        if c.iter().any(|&v| v) {
                            hit = true;
                            break;
                        }
                    }
                }
                diag_dil[y * w + x] = u8::from(hit);
            }
        }
        let mut out = closed_box;
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if out[i] != 0 || diag_dil[i] == 0 {
                    continue;
                }
                let mut keep = true;
                for d in 1..=r_diag {
                    let a = x >= d && y >= d && diag_dil[(y - d) * w + (x - d)] != 0;
                    let b = x + d < w && y + d < h && diag_dil[(y + d) * w + (x + d)] != 0;
                    let c = x + d < w && y >= d && diag_dil[(y - d) * w + (x + d)] != 0;
                    let e = x >= d && y + d < h && diag_dil[(y + d) * w + (x - d)] != 0;
                    if !((a && b) || (c && e)) {
                        keep = false;
                        break;
                    }
                }
                if keep {
                    out[i] = 1;
                }
            }
        }
        out
    }

    #[test]
    fn closing_matches_reference_for_all_gaps() {
        let (w, h) = (64usize, 53usize);
        let mut barrier = vec![0u8; w * h];
        let mut seed = 0x1234_5678u32;
        let mut rng = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for _ in 0..60 {
            let x = (rng() % w as u32) as i32;
            let y = (rng() % h as u32) as i32;
            let len = (rng() % 14 + 2) as i32;
            let dx = match rng() % 4 { 0 => 1, 1 => -1, 2 => 0, _ => 1 };
            let dy = match rng() % 4 { 0 => 0, 1 => 1, 2 => 1, _ => -1 };
            for d in 0..len {
                let (xx, yy) = (x + dx * d, y + dy * d);
                if xx >= 0 && yy >= 0 && xx < w as i32 && yy < h as i32 {
                    barrier[yy as usize * w + xx as usize] = 1;
                }
            }
        }
        for gap in [0usize, 1, 2, 3, 4, 6, 10, 14, 20] {
            assert_eq!(close_barrier_cpu(&barrier, w, h, gap), closing_ref(&barrier, w, h, gap), "gap={gap}");
        }
    }
}
