// PhotoCraft GPU compositor kernels.
//
// Every pass renders one chunk of the canvas into a straight-alpha RGBA32F accumulator, reading
// its inputs with `textureLoad` at the same pixel. Effect-map kernels (`fs_m*`) render
// single-channel maps over a layer's effect region instead (`chunk` = the region). The functions mirror `photocraft-compose`
// (the CPU reference) operation for operation; keep them in sync.

struct Chunk {
    origin: vec2<i32>,
    size: vec2<i32>,
};

struct Op {
    mode: i32,
    kind: i32,
    flags: u32,
    _pad0: u32,
    opacity: f32,
    mask_density: f32,
    mask_default: f32,
    fill: f32,       // layer Fill for fs_blend (psblend::composite_fill); 1 elsewhere
    tex_origin: vec2<i32>,
    tex_size: vec2<i32>,
    mask_origin: vec2<i32>,
    mask_size: vec2<i32>,
    color: vec4<f32>,
    p0: vec4<f32>,
    p1: vec4<f32>,
    p2: vec4<f32>,
    p3: vec4<f32>,
    map_origin: vec2<i32>,
    map_size: vec2<i32>,
    p4: vec4<f32>,
    // fs_layerbatch's third extra layer and the rest of its second (see `batch_layer`); zero
    // elsewhere. With them the record fills its 256-byte stride.
    q0: vec4<f32>,
    q1: vec4<f32>,
    q2: vec4<f32>,
    q3: vec4<f32>,
    q4: vec4<f32>,
};

const F_MASK: u32 = 1u;          // layer has an enabled mask
const F_MASK_TEX: u32 = 2u;      // mask pixels live in `mask_tex`
const F_TEX: u32 = 4u;           // layer pixels live in `layer_tex`
const F_GRADIENT: u32 = 8u;      // gradient fill (stops in `lut_tex`)
const F_KNOCKOUT: u32 = 16u;     // effect paint: the layer knocks out the coverage (drop shadow)
const F_NO_LAYER: u32 = 32u;    // effect merge: A already holds the layer (only the opacity mix)
const F_OUTLINE: u32 = 131072u;      // outside strokes: filled shape outline (effects::outline_share)
const F_VECTOR: u32 = 64u;       // effect paint: shape layer (outside stroke never inside)
const F_ATOP: u32 = 128u;        // effect merge: clipped layer over an opaque base
const F_GATE: u32 = 256u;        // effect paint: coverage only inside the layer's shape
const F_REL: u32 = 512u;         // effect paint: coverage relative to the layer's alpha
const F_STROKE_OUT: u32 = 1024u; // effect paint: outside stroke band
const F_FIRST: u32 = 2048u;      // outside strokes: nothing accumulated yet
const F_CHANNELS: u32 = 4096u;   // lerp: per-channel weights in p0 (channel restrictions)
const F_LAB: u32 = 65536u;      // Lab document: Normal mixes in CIELAB
const F_HDR: u32 = 262144u;     // 32-bit float document: HDR blends and Exposure retain values above 1
const F_QUANT: u32 = 32768u;    // lerp: A rounded to p0.x steps (adjustment results, integer docs)
const F_ADD_DIFF: u32 = 16384u;  // lerp: A + (B - C) premultiplied (clips on pass-through groups)
const F_BLEND_IF: u32 = 524288u; // lerp: B back towards A by the Blend If ranges in p0..p3
const F_TEXT_GAMMA: u32 = 8192u; // blend / atop / fx merge: type layer, mix coverage at gamma p4.w
const F_LAYER_SHAPE: u32 = 1048576u; // fx merge: B is the shape; layer = its colour at fill p0.x inside it × its alpha

@group(0) @binding(0) var<uniform> chunk: Chunk;
@group(0) @binding(1) var<uniform> op: Op;
@group(1) @binding(0) var tex_a: texture_2d<f32>;
@group(1) @binding(1) var tex_b: texture_2d<f32>;
@group(1) @binding(2) var layer_tex: texture_2d<f32>;
@group(1) @binding(3) var mask_tex: texture_2d<f32>;
@group(1) @binding(4) var lut_tex: texture_2d<f32>;
@group(1) @binding(5) var tex_c: texture_2d<f32>;
@group(1) @binding(6) var map_tex: texture_2d<f32>;
@group(1) @binding(7) var pat_tex: texture_2d<f32>;
// Line art's cached field (C3's `maxDiff` texture): R32F over the drawn region.
@group(1) @binding(8) var field_tex: texture_2d<f32>;

// The full-chunk triangle's vertex stage lives in `vertex_shader` (kit.rs): one entry point per
// pipeline build job, so no two threads share a compiled vertex shader.
struct VOut { @builtin(position) pos: vec4<f32> };

fn local(pos: vec4<f32>) -> vec2<i32> { return vec2<i32>(floor(pos.xy)); }
fn doc_px(p: vec2<i32>) -> vec2<i32> { return chunk.origin + p; }

fn inside(p: vec2<i32>, size: vec2<i32>) -> bool {
    return p.x >= 0 && p.y >= 0 && p.x < size.x && p.y < size.y;
}

// Rust's f32::round (half away from zero) for non-negative inputs.
fn round_half_up(x: f32) -> f32 { return floor(x + 0.5); }
fn rem_euclid(x: f32, m: f32) -> f32 { return x - floor(x / m) * m; }

fn mask_value(d: vec2<i32>) -> f32 {
    if ((op.flags & F_MASK) == 0u) {
        return 1.0;
    }
    var v = op.mask_default;
    if ((op.flags & F_MASK_TEX) != 0u) {
        let m = d - op.mask_origin;
        if (inside(m, op.mask_size)) {
            v = textureLoad(mask_tex, m, 0).r;
        }
    }
    return 1.0 - op.mask_density * (1.0 - v);
}

fn lut(row: i32, v: f32) -> f32 {
    let x = clamp(v, 0.0, 1.0) * 4095.0;
    let i = i32(floor(x));
    let j = min(i + 1, 4095);
    let f = x - f32(i);
    return textureLoad(lut_tex, vec2(i, row), 0).r * (1.0 - f) + textureLoad(lut_tex, vec2(j, row), 0).r * f;
}

fn gray(c: vec3<f32>) -> f32 { return 0.299 * c.r + 0.587 * c.g + 0.114 * c.b; }

// ---- blend modes (photocraft_color::blend + compose::psblend) ------------------------------

const M_NORMAL: i32 = 1;
const M_DISSOLVE: i32 = 2;
/// Shade (ProCraft): a premultiplied min, handled in `composite` like `blend` handles it there.
const M_SHADE: i32 = 34;

// Backdrop extremes within EDGE of 0 / 1 count as exact (psblend::EDGE): composited values that
// should be 1 come out a rounding step below it, which would flip Color Burn's corner case.
const EDGE: f32 = 1e-4;
fn color_burn(cb: f32, cs: f32) -> f32 {
    if (cb >= 1.0 - EDGE) { return 1.0; }
    if (cs <= 0.0) { return 0.0; }
    return 1.0 - min((1.0 - cb) / cs, 1.0);
}
fn color_dodge(cb: f32, cs: f32) -> f32 {
    if (cb <= EDGE) { return 0.0; }
    if (cs >= 1.0) { return 1.0; }
    return min(cb / (1.0 - cs), 1.0);
}
fn hard_light(cb: f32, cs: f32) -> f32 {
    if (cs <= 0.5) { return cb * 2.0 * cs; }
    let s = 2.0 * cs - 1.0;
    return cb + s - cb * s;
}
// The W3C curve, as Photoshop: D(cb) is the cubic below a quarter, sqrt above it (#8804).
fn soft_light_ps(cb: f32, cs: f32) -> f32 {
    if (cs <= 0.5) { return 2.0 * cb * cs + cb * cb * (1.0 - 2.0 * cs); }
    let b = max(cb, 0.0);
    var d = sqrt(b);
    if (b <= 0.25) { d = ((16.0 * b - 12.0) * b + 4.0) * b; }
    return 2.0 * cb * (1.0 - cs) + d * (2.0 * cs - 1.0);
}
fn vivid_light_ps(cb: f32, cs: f32) -> f32 {
    if (cs <= 0.5) {
        if (cs <= 0.0) { return 0.0; }
        return 1.0 - min((1.0 - cb) / (2.0 * cs), 1.0);
    }
    if (cs >= 1.0) { return 1.0; }
    return min(cb / (2.0 * (1.0 - cs)), 1.0);
}
fn vivid_light_generic(cb: f32, cs: f32) -> f32 {
    if (cs <= 0.5) {
        if (cb >= 1.0 - EDGE) { return 1.0; }
        if (cs <= 0.0) { return 0.0; }
        return 1.0 - min((1.0 - cb) / (2.0 * cs), 1.0);
    }
    if (cb <= EDGE) { return 0.0; }
    if (cs >= 1.0) { return 1.0; }
    return min(cb / (2.0 * (1.0 - cs)), 1.0);
}

// f32::MAX exactly. The decimal 3.40282347e38 is just above it: naga rounds it down, but browsers'
// WebGPU compiler rejects it, which left the web app without a GPU compositor.
const F32_MAX: f32 = 0x1.fffffep+127f;

fn blend_channel(mode: i32, cb: f32, cs: f32) -> f32 {
    // Linear Dodge / Divide clip at 1 at integer depths, at f32::MAX in 32-bit documents.
    let hi = select(1.0, F32_MAX, (op.flags & F_HDR) != 0u);
    switch mode {
        case 3: { return min(cb, cs); }                         // Darken
        case 4: { return cb * cs; }                             // Multiply
        case 5: { return color_burn(cb, cs); }                  // ColorBurn
        case 6: { return max(cb + cs - 1.0, 0.0); }             // LinearBurn
        case 8: { return max(cb, cs); }                         // Lighten
        case 9: { return cb + cs - cb * cs; }                   // Screen
        case 10: { return color_dodge(cb, cs); }                // ColorDodge
        case 11: { return min(cb + cs, hi); }                   // LinearDodge
        case 13: { return hard_light(cs, cb); }                 // Overlay
        case 14: { return soft_light_ps(cb, cs); }              // SoftLight
        case 15: { return hard_light(cb, cs); }                 // HardLight
        case 16: { return vivid_light_ps(cb, cs); }             // VividLight (Photoshop)
        case 17: { return clamp(cb + 2.0 * cs - 1.0, 0.0, 1.0); } // LinearLight
        case 18: {                                              // PinLight
            if (cs <= 0.5) { return min(cb, 2.0 * cs); }
            return max(cb, 2.0 * cs - 1.0);
        }
        case 19: {                                              // HardMix (Photoshop)
            return select(0.0, 1.0, vivid_light_generic(cb, cs) >= 0.5 - 1e-6);
        }
        case 20: { return abs(cb - cs); }                       // Difference
        case 21: { return cb + cs - 2.0 * cb * cs; }            // Exclusion
        case 22: { return max(cb - cs, 0.0); }                  // Subtract
        case 23: {                                              // Divide
            if (cs <= 0.0) { return select(1.0, 0.0, cb <= 0.0); }
            return min(cb / cs, hi);
        }
        case 28: {                                             // Reflect
            if (cs >= 1.0) { return 1.0; }
            return min(cb * cb / (1.0 - cs), 1.0);
        }
        case 29: {                                             // Glow
            if (cb >= 1.0) { return 1.0; }
            return min(cs * cs / (1.0 - cb), 1.0);
        }
        case 30: { return 1.0 - abs(1.0 - cb - cs); }            // Negation
        case 31: {                                             // XOR (8-bit channel operation)
            let b = u32(floor(clamp(cb, 0.0, 1.0) * 255.0 + 0.5));
            let s = u32(floor(clamp(cs, 0.0, 1.0) * 255.0 + 0.5));
            return f32(b ^ s) / 255.0;
        }
        case 32: {                                             // Paint.NET Color Burn
            if (cs <= 0.0) { return 0.0; }
            return max(1.0 - (1.0 - cb) / cs, 0.0);
        }
        case 33: {                                             // Paint.NET Color Dodge
            if (cs >= 1.0) { return 1.0; }
            return min(cb / (1.0 - cs), 1.0);
        }
        case 34: { return min(cb, cs); }                       // Shade (straight colour; the
                                                               // premultiplied form is in composite)
        default: { return cs; }                                 // Normal, Dissolve, PassThrough
    }
    // Unreachable, but FXC (D3D12) does not treat a `switch` as returning on every path: without
    // this it reports X3507 'blend_channel': Not all control paths return a value and drops the
    // whole compositor to the CPU.
    return cs;
}

fn lum(c: vec3<f32>) -> f32 { return 0.3 * c.r + 0.59 * c.g + 0.11 * c.b; }

// photocraft_color::blend::clip_color: towards grey until within 0..top; a luminosity outside
// that range has no in-gamut colour (and max − lum is rounding noise), so it gives its grey.
fn clip_color(c: vec3<f32>, top: f32) -> vec3<f32> {
    let l = lum(c);
    let n = min(min(c.r, c.g), c.b);
    let x = max(max(c.r, c.g), c.b);
    var out = c;
    if (n < 0.0) {
        let d = l - n;
        if (l > 0.0 && d > 0.0) { out = l + (out - l) * l / d; } else { out = vec3(l); }
    }
    if (x > top) {
        let d = x - l;
        if (l < top && d > 0.0) { out = l + (out - l) * (top - l) / d; } else { out = vec3(l); }
    }
    return out;
}
fn set_lum(c: vec3<f32>, l: f32, top: f32) -> vec3<f32> { return clip_color(c + (l - lum(c)), top); }
fn sat(c: vec3<f32>) -> f32 { return max(max(c.r, c.g), c.b) - min(min(c.r, c.g), c.b); }
fn set_sat(c: vec3<f32>, s: f32) -> vec3<f32> {
    let mx = max(max(c.r, c.g), c.b);
    let mn = min(min(c.r, c.g), c.b);
    if (mx > mn) { return (c - mn) * s / (mx - mn); }
    return vec3(0.0);
}

fn blend_rgb(mode: i32, cb: vec3<f32>, cs: vec3<f32>) -> vec3<f32> {
    // blend_rgb_within: 32-bit documents keep values above 1 (f32::MAX).
    let top = select(1.0, F32_MAX, (op.flags & F_HDR) != 0u);
    switch mode {
        case 24: { return set_lum(set_sat(cs, sat(cb)), lum(cb), top); } // Hue
        case 25: { return set_lum(set_sat(cb, sat(cs)), lum(cb), top); } // Saturation
        case 26: { return set_lum(cs, lum(cb), top); }                  // Color
        case 27: { return set_lum(cb, lum(cs), top); }                  // Luminosity
        case 7: { return select(cb, cs, lum(cs) < lum(cb)); }      // DarkerColor
        case 12: { return select(cb, cs, lum(cs) > lum(cb)); }     // LighterColor
        case 35: { return vec3(1.0) - cb; }                        // Invert Color (C3 invert:
                                                                   // the backdrop alone inverts)
        case 36: {                                                 // Spectral (C3 光晕)
            let intensity = 1.0 - (1.0 - lum(cb)) * (1.0 - lum(cs));
            let rainbow = hsl_to_rgb(fract(intensity * 4.0), 1.0, 0.5);
            let tint = clamp((1.0 - min(min(cs.r, cs.g), cs.b)) * 0.8, 0.0, 1.0);
            let core = mix(rainbow, cs, vec3(tint));
            return vec3(1.0) - (vec3(1.0) - cb) * (vec3(1.0) - core);
        }
        case 37: {                                                 // Watercolor Burn (C3 水彩加深)
            let burned = vec3(color_burn(cb.r, cs.r), color_burn(cb.g, cs.g), color_burn(cb.b, cs.b));
            let a = rgb_to_hsl(cb);
            let b = rgb_to_hsl(cs);
            let lb = rgb_to_hsl(burned).z;
            let gate = clamp((1.0 - smoothstep(0.72, 1.0, a.z)) * (0.35 + 0.65 * smoothstep(0.015, 0.16, a.y)), 0.0, 1.0);
            let target_rgb = hsl_to_rgb(a.x, a.y, clamp(a.z - max(a.z - lb, 0.0) * gate, 0.0, 1.0));
            let t = gate * gate * (3.0 - 2.0 * gate);
            let mid = rgb_to_hsl(mix(cb, target_rgb, vec3(t)));
            let bias = gate * smoothstep(0.08, 0.65, b.y);
            let dh = fract(b.x - a.x + 0.5) - 0.5;
            return hsl_to_rgb(fract(a.x + dh * 0.42 * bias), clamp(a.y + (b.y - a.y) * 0.3 * bias, 0.0, 1.0), min(mid.z, a.z));
        }
        default: {
            return vec3(blend_channel(mode, cb.r, cs.r), blend_channel(mode, cb.g, cs.g), blend_channel(mode, cb.b, cs.b));
        }
    }
    // FXC also needs a return after a switch of returns (see blend_channel).
    return cb;
}

fn composite(mode: i32, b: vec4<f32>, s: vec4<f32>, opacity: f32) -> vec4<f32> {
    let ab = b.a;
    let as_ = s.a * opacity;
    if (as_ <= 0.0) { return b; }
    // Shade: the darker of the backdrop and the source laid over it, premultiplied and alpha
    // too (psblend::composite): nothing where there is nothing below.
    if (mode == M_SHADE) {
        let ao = min(ab, as_ + ab * (1.0 - as_));
        if (ao <= 0.0) { return vec4(0.0); }
        let laid = s.rgb * as_ + b.rgb * ab * (1.0 - as_);
        return vec4(min(b.rgb * ab, laid) / ao, ao);
    }
    if ((op.flags & F_LAB) != 0u && mode == M_NORMAL && ab > 0.0) {
        // psblend::composite on Lab documents: Normal mixes in CIELAB.
        let ao = as_ + ab * (1.0 - as_);
        let m = srgb_to_lab(b.rgb) * (ab * (1.0 - as_) / ao) + srgb_to_lab(s.rgb) * (as_ / ao);
        return vec4(lab_to_srgb(m), ao);
    }
    let bl = blend_rgb(mode, b.rgb, s.rgb);
    let ao = as_ + ab * (1.0 - as_);
    if (ao <= 0.0) { return vec4(0.0); }
    let rgb = ((1.0 - as_) * ab * b.rgb + (1.0 - ab) * as_ * s.rgb + as_ * ab * bl) / ao;
    return vec4(rgb, ao);
}

// `psblend::text_encode` / `text_decode`: linear light raised to 1 / gamma.
fn text_enc(c: vec3<f32>, g: f32) -> vec3<f32> {
    let l = vec3(srgb_to_linear(max(c.r, 0.0)), srgb_to_linear(max(c.g, 0.0)), srgb_to_linear(max(c.b, 0.0)));
    return pow(l, vec3(1.0 / g));
}
fn text_dec(v: vec3<f32>, g: f32) -> vec3<f32> {
    let l = pow(max(v, vec3(0.0)), vec3(g));
    return vec3(linear_to_srgb(l.r), linear_to_srgb(l.g), linear_to_srgb(l.b));
}

// `psblend::composite_gamma`: coverage mixed in the text blending space (type layers, 1.45).
fn composite_g(mode: i32, b: vec4<f32>, s: vec4<f32>, opacity: f32, gamma_on: bool) -> vec4<f32> {
    // Shade compares premultiplied colour, which the text gamma mix cannot express
    // (psblend::composite_gamma takes the plain composite for it).
    if (!gamma_on || mode == M_SHADE) { return composite(mode, b, s, opacity); }
    let ab = b.a;
    let as_ = s.a * opacity;
    if (as_ <= 0.0) { return b; }
    let bl = blend_rgb(mode, b.rgb, s.rgb);
    let ao = as_ + ab * (1.0 - as_);
    if (ao <= 0.0) { return vec4(0.0); }
    let g = op.p4.w; // psblend::text_gamma
    let pw = (1.0 - as_) * ab * text_enc(b.rgb, g) + (1.0 - ab) * as_ * text_enc(s.rgb, g) + as_ * ab * text_enc(bl, g);
    return vec4(text_dec(pw / ao, g), ao);
}

// psblend::fill_is_special: Color Burn, Linear Burn, Color Dodge, Linear Dodge, Vivid Light,
// Linear Light, Hard Mix, Difference (mode_index 5, 6, 10, 11, 16, 17, 19, 20).
fn fill_is_special(mode: i32) -> bool {
    return mode == 5 || mode == 6 || mode == 10 || mode == 11 || mode == 16 || mode == 17 || mode == 19 || mode == 20;
}

// psblend::composite_fill, with a single blend_rgb call (fs_blend's only composite: every
// inlined blend_rgb copy grows the shader, and WARP compiles it slowly). Normal modes take Fill
// as coverage; below 100% Fill the special eight blend a source pulled toward the mode's neutral
// colour (Hard Mix: (cb - f(1 - cs)) / (1 - f)) at `opacity`, Fill staying coverage over
// transparency. Lab documents mix Normal in CIELAB; type layers mix in the text gamma space.
fn composite_fill(mode: i32, b: vec4<f32>, s: vec4<f32>, opacity: f32, fill: f32, gamma_on: bool) -> vec4<f32> {
    // The same code as fs_layerbatch_normal, so a layer gives the same bits whichever pass
    // draws it (a render resumed from the prefix cache splits runs differently).
    if (mode == M_NORMAL && !gamma_on && (op.flags & F_LAB) == 0u) { return composite_normal_fill(b, s, opacity, fill); }
    let f = clamp(fill, 0.0, 1.0);
    let special = f < 1.0 && fill_is_special(mode);
    let ab = b.a;
    var over = s.a * opacity;
    var alone = over * f;
    if (!special) { over = alone; }
    if (over <= 0.0) { return b; }
    if (mode == M_SHADE) {
        let ao = min(ab, over + ab * (1.0 - over));
        if (ao <= 0.0) { return vec4(0.0); }
        let laid = s.rgb * over + b.rgb * ab * (1.0 - over);
        return vec4(min(b.rgb * ab, laid) / ao, ao);
    }
    let ao = ab + (1.0 - ab) * alone;
    if (ao <= 0.0) { return vec4(0.0); }
    if (!special && !gamma_on && (op.flags & F_LAB) != 0u && mode == M_NORMAL && ab > 0.0) {
        let m = srgb_to_lab(b.rgb) * (ab * (1.0 - over) / ao) + srgb_to_lab(s.rgb) * (over / ao);
        return vec4(lab_to_srgb(m), ao);
    }
    var neutral = 0.0;
    if (mode == 5 || mode == 6) { neutral = 1.0; }
    if (mode == 16 || mode == 17) { neutral = 0.5; }
    var cs = s.rgb;
    if (special) { cs = vec3(neutral) + (s.rgb - vec3(neutral)) * f; }
    var bl = blend_rgb(mode, b.rgb, cs);
    if (special && mode == 19) { bl = clamp((b.rgb - f * (vec3(1.0) - s.rgb)) / (1.0 - f), vec3(0.0), vec3(1.0)); }
    let wb = ab * (1.0 - over) / ao;
    let wbs = ab * over / ao;
    let ws = (1.0 - ab) * alone / ao;
    if (!gamma_on) { return vec4(wb * b.rgb + wbs * bl + ws * s.rgb, ao); }
    let g = op.p4.w;
    return vec4(text_dec(wb * text_enc(b.rgb, g) + wbs * text_enc(bl, g) + ws * text_enc(s.rgb, g), g), ao);
}

// composite_fill for Normal outside Lab documents and without text gamma: Fill is plain coverage
// and the blend is the source. Kept apart so fs_layerbatch_normal doesn't carry every other
// mode's code, which costs registers and so pixels in flight.
fn composite_normal_fill(b: vec4<f32>, s: vec4<f32>, opacity: f32, fill: f32) -> vec4<f32> {
    let ab = b.a;
    let over = s.a * opacity * clamp(fill, 0.0, 1.0);
    if (over <= 0.0) { return b; }
    let ao = ab + (1.0 - ab) * over;
    if (ao <= 0.0) { return vec4(0.0); }
    let wb = ab * (1.0 - over) / ao;
    let wbs = ab * over / ao;
    let ws = (1.0 - ab) * over / ao;
    return vec4(wb * b.rgb + wbs * s.rgb + ws * s.rgb, ao);
}

// photocraft_color::convert::{srgb_to_lab, lab_to_srgb} (D50, Bradford to sRGB).
const D50: vec3<f32> = vec3(0.96422, 1.0, 0.82521);
fn lab_f(t: f32) -> f32 {
    if (t > 0.008856452) {                                 // (6/29)^3
        // Refine pow(t, 1/3) with Newton steps: GPU pow is a fast approximation, and Lab
        // adjustments can amplify a small f() error several 8-bit levels near the gamut edge.
        var y = pow(t, 1.0 / 3.0);
        y = y - (y * y * y - t) / (3.0 * y * y);
        y = y - (y * y * y - t) / (3.0 * y * y);
        return y;
    }
    return t / 0.12841855 + 0.13793103;                    // 3 (6/29)^2, 4/29
}
fn lab_finv(t: f32) -> f32 {
    if (t > 0.20689656) { return t * t * t; }             // 6/29
    return 0.12841855 * (t - 0.13793103);
}
fn srgb_to_lab(c: vec3<f32>) -> vec3<f32> {
    let lin = vec3(srgb_to_linear(c.r), srgb_to_linear(c.g), srgb_to_linear(c.b));
    let x = (0.436074 * lin.r + 0.385064 * lin.g + 0.143080 * lin.b) / D50.x;
    let y = (0.222504 * lin.r + 0.716878 * lin.g + 0.060618 * lin.b) / D50.y;
    let z = (0.013932 * lin.r + 0.097104 * lin.g + 0.714173 * lin.b) / D50.z;
    let fx = lab_f(x);
    let fy = lab_f(y);
    let fz = lab_f(z);
    return vec3(116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz));
}
fn lab_to_srgb(lab: vec3<f32>) -> vec3<f32> {
    let fy = (lab.x + 16.0) / 116.0;
    let fx = fy + lab.y / 500.0;
    let fz = fy - lab.z / 200.0;
    let xyz = vec3(lab_finv(fx) * D50.x, lab_finv(fy) * D50.y, lab_finv(fz) * D50.z);
    let r = 3.133856 * xyz.x - 1.616867 * xyz.y - 0.490615 * xyz.z;
    let g = -0.978768 * xyz.x + 1.916142 * xyz.y + 0.033454 * xyz.z;
    let b = 0.071945 * xyz.x - 0.228991 * xyz.y + 1.405243 * xyz.z;
    return vec3(linear_to_srgb(clamp(r, 0.0, 1.0)), linear_to_srgb(clamp(g, 0.0, 1.0)), linear_to_srgb(clamp(b, 0.0, 1.0)));
}

fn dissolve_noise(d: vec2<i32>) -> f32 {
    var h = (bitcast<u32>(d.x) * 0x8da6b343u) ^ (bitcast<u32>(d.y) * 0xd8163841u) ^ 0x9e3779b9u;
    h = h ^ (h >> 15u);
    h = h * 0x2c1b3c6du;
    h = h ^ (h >> 12u);
    return f32(h & 0xffffu) / 65536.0;
}

// ---- adjustments (compose::adjust) ----------------------------------------------------------

fn srgb_to_linear(v: f32) -> f32 {
    if (v <= 0.04045) { return v / 12.92; }
    return pow((v + 0.055) / 1.055, 2.4);
}
fn linear_to_srgb(v: f32) -> f32 {
    if (v <= 0.0031308) { return v * 12.92; }
    return 1.055 * pow(v, 1.0 / 2.4) - 0.055;
}
fn t_decode(v: f32, g: f32) -> f32 {
    if (g <= 0.0) { return srgb_to_linear(max(v, 0.0)); }
    return pow(max(v, 0.0), g);
}
fn t_encode(v: f32, g: f32) -> f32 {
    if (g <= 0.0) { return linear_to_srgb(max(v, 0.0)); }
    return pow(max(v, 0.0), 1.0 / g);
}

// compose::adjust::vibrance_lin: Photoshop's Vibrance slider (v in [-1, 1]) as an HSV change in
// linear light that keeps the hue; b0 = boost fit (c0, c1, p, q), b1 = (r0, ra, rt).
fn vibrance_lin(c: vec3<f32>, v: f32, b0: vec4<f32>, b1: vec3<f32>) -> vec3<f32> {
    let mx = max(max(c.r, c.g), c.b);
    let mn = min(min(c.r, c.g), c.b);
    if (mx <= 0.0 || mx - mn <= 1e-9) { return c; }
    let t = 1.0 - mn / mx;
    let shape = t * (1.0 - t) * (2.0 - t + t * t) * mx * max(1.0 - mx, 0.0);
    var t2: f32;
    var v2: f32;
    if (v < 0.0) {
        let a = -v;
        t2 = t * (1.0 - a / 4.0) * (1.0 - a + a * t * (1.0 + t) / 2.0);
        v2 = mx - a * shape;
    } else {
        let d = mx - mn;
        var h: f32;
        if (mx == c.r) { h = rem_euclid((c.g - c.b) / d, 6.0); }
        else if (mx == c.g) { h = (c.b - c.r) / d + 2.0; }
        else { h = (c.r - c.g) / d + 4.0; }
        h = h * 60.0;
        var w = 0.0;
        if (h <= 30.0) { w = 1.0; }
        else if (h < 45.0) { w = (45.0 - h) / 15.0; }
        else if (h >= 300.0) { w = (h - 300.0) / 60.0; }
        let a = v * (1.0 - w) + 0.64 * pow(v, 1.6) * w;
        let boost = (b0.x * a + b0.y * a * a) * pow(t, b0.z) * pow(1.0 - t, b0.w)
            * exp((b1.x + b1.y * a + b1.z * (1.0 - t)) * max(1.0 - mx, 0.0));
        t2 = min(t * (1.0 + boost), 1.0);
        v2 = mx + v / 4.0 * shape;
    }
    let m2 = v2 * (1.0 - t2);
    let k = (v2 - m2) / (mx - mn);
    return vec3(m2) + (c - vec3(mn)) * k;
}

fn rgb_to_hsl(c: vec3<f32>) -> vec3<f32> {
    let mx = max(max(c.r, c.g), c.b);
    let mn = min(min(c.r, c.g), c.b);
    let l = (mx + mn) / 2.0;
    if (abs(mx - mn) < 1e-7) { return vec3(0.0, 0.0, l); }
    let d = mx - mn;
    var s: f32;
    if (l > 0.5) { s = d / (2.0 - mx - mn); } else { s = d / (mx + mn); }
    var h: f32;
    if (mx == c.r) {
        h = rem_euclid((c.g - c.b) / d, 6.0);
    } else if (mx == c.g) {
        h = (c.b - c.r) / d + 2.0;
    } else {
        h = (c.r - c.g) / d + 4.0;
    }
    return vec3(h / 6.0, s, l);
}
fn hue_ch(p: f32, q: f32, t0: f32) -> f32 {
    let t = rem_euclid(t0, 1.0);
    if (t < 1.0 / 6.0) { return p + (q - p) * 6.0 * t; }
    if (t < 0.5) { return q; }
    if (t < 2.0 / 3.0) { return p + (q - p) * (2.0 / 3.0 - t) * 6.0; }
    return p;
}
fn hsl_to_rgb(h: f32, s: f32, l: f32) -> vec3<f32> {
    if (s <= 0.0) { return vec3(l); }
    var q: f32;
    if (l < 0.5) { q = l * (1.0 + s); } else { q = l + s - l * s; }
    let p = 2.0 * l - q;
    return vec3(hue_ch(p, q, h + 1.0 / 3.0), hue_ch(p, q, h), hue_ch(p, q, h - 1.0 / 3.0));
}

fn posterize(v: f32, n: f32) -> f32 {
    let x = round_half_up(clamp(v, 0.0, 1.0) * 255.0);
    let bin = min(floor(x * n / 256.0), n - 1.0);
    return floor(bin * 255.0 / (n - 1.0)) / 255.0;
}

// compose::adjust::posterize_in at 16 bits: bins of the 16-bit sample, landing on 8-bit levels
// through a 16-bit step. Every product and sum here is a whole number below 2^24, exact in f32;
// 16-bit layers reach the GPU as half floats, though, so a sample within their precision of a
// bin's edge can land in the neighbouring bin (the CPU, which exports, is exact).
fn posterize16(v: f32, n: f32) -> f32 {
    let x = floor(clamp(v, 0.0, 1.0) * 32768.0 + 0.5);
    let bin = min(floor(x * n / 32768.0), n - 1.0);
    let step = floor(bin * 32768.0 / (n - 1.0));
    return floor((step * 255.0 + 16384.0) / 32768.0) / 255.0;
}

// Document pixel being adjusted (for ordered dither).
var<private> adj_px: vec2<i32>;

fn lut_at(i: i32) -> f32 {
    return textureLoad(lut_tex, vec2(i % 4096, i / 4096), 0).r;
}

fn lut3(n: i32, r: i32, g: i32, b: i32) -> vec3<f32> {
    let i = ((b * n + g) * n + r) * 3;
    return vec3(lut_at(i), lut_at(i + 1), lut_at(i + 2));
}

fn bayer4(p: vec2<i32>) -> f32 {
    var m = array<f32, 16>(0.0, 8.0, 2.0, 10.0, 12.0, 4.0, 14.0, 6.0, 3.0, 11.0, 1.0, 9.0, 15.0, 7.0, 13.0, 5.0);
    return (m[(p.y & 3) * 4 + (p.x & 3)] + 0.5) / 16.0 - 0.5;
}

// compose::adjust::lut3d_sample
fn color_lookup(c: vec3<f32>, n: i32, tetra: bool) -> vec3<f32> {
    let m = f32(n - 1);
    let pos = clamp(c, vec3(0.0), vec3(1.0)) * m;
    let i0 = min(vec3<i32>(floor(pos)), vec3(n - 2));
    let f = pos - vec3<f32>(i0);
    let r = i0.x;
    let g = i0.y;
    let b = i0.z;
    if (tetra) {
        let c000 = lut3(n, r, g, b);
        let c111 = lut3(n, r + 1, g + 1, b + 1);
        if (f.x > f.y) {
            if (f.y > f.z) {
                return (1.0 - f.x) * c000 + (f.x - f.y) * lut3(n, r + 1, g, b) + (f.y - f.z) * lut3(n, r + 1, g + 1, b) + f.z * c111;
            } else if (f.x > f.z) {
                return (1.0 - f.x) * c000 + (f.x - f.z) * lut3(n, r + 1, g, b) + (f.z - f.y) * lut3(n, r + 1, g, b + 1) + f.y * c111;
            }
            return (1.0 - f.z) * c000 + (f.z - f.x) * lut3(n, r, g, b + 1) + (f.x - f.y) * lut3(n, r + 1, g, b + 1) + f.y * c111;
        }
        if (f.z > f.y) {
            return (1.0 - f.z) * c000 + (f.z - f.y) * lut3(n, r, g, b + 1) + (f.y - f.x) * lut3(n, r, g + 1, b + 1) + f.x * c111;
        } else if (f.z > f.x) {
            return (1.0 - f.y) * c000 + (f.y - f.z) * lut3(n, r, g + 1, b) + (f.z - f.x) * lut3(n, r, g + 1, b + 1) + f.x * c111;
        }
        return (1.0 - f.y) * c000 + (f.y - f.x) * lut3(n, r, g + 1, b) + (f.x - f.z) * lut3(n, r + 1, g + 1, b) + f.z * c111;
    }
    let c00 = mix(lut3(n, r, g, b), lut3(n, r + 1, g, b), f.x);
    let c10 = mix(lut3(n, r, g + 1, b), lut3(n, r + 1, g + 1, b), f.x);
    let c01 = mix(lut3(n, r, g, b + 1), lut3(n, r + 1, g, b + 1), f.x);
    let c11 = mix(lut3(n, r, g + 1, b + 1), lut3(n, r + 1, g + 1, b + 1), f.x);
    return mix(mix(c00, c10, f.y), mix(c01, c11, f.y), f.z);
}

// One Selective Color range: its CMYK percentages (LUT row 0, 4 per range) weighted by `w`.
fn selective_row(r: i32, w: f32, c: vec3<f32>, relative: bool) -> vec3<f32> {
    let k = lut_at(r * 4 + 3) / 100.0;
    var d = vec3(lut_at(r * 4), lut_at(r * 4 + 1), lut_at(r * 4 + 2)) / 100.0 + k;
    if (relative) {
        d = d * (1.0 - c);
    } else {
        // Absolute: scaled by the room the ink has (adding: 2 × (1 − ink), removing: 2 × ink, capped at 1).
        d = d * select(min(2.0 * (1.0 - c), vec3(1.0)), min(2.0 * c, vec3(1.0)), d > vec3(0.0));
    }
    return select(vec3(0.0), d * w, w > 0.0);
}

// compose::adjust::selective_color (ranges × CMYK percentages in LUT row 0). Written without
// loops: FXC (D3D12) aborts compiling loops with dynamic indexing inside `adjust`'s switch.
fn selective_color(c: vec3<f32>, relative: bool) -> vec3<f32> {
    let mx = max(max(c.r, c.g), c.b);
    let mn = min(min(c.r, c.g), c.b);
    let md = c.r + c.g + c.b - mx - mn;
    var delta = selective_row(0, select(0.0, mx - md, c.r >= mx), c, relative);
    delta += selective_row(1, select(0.0, md - mn, c.b <= mn), c, relative);
    delta += selective_row(2, select(0.0, mx - md, c.g >= mx), c, relative);
    delta += selective_row(3, select(0.0, md - mn, c.r <= mn), c, relative);
    delta += selective_row(4, select(0.0, mx - md, c.b >= mx), c, relative);
    delta += selective_row(5, select(0.0, md - mn, c.g <= mn), c, relative);
    delta += selective_row(6, max((mn - 0.5) * 2.0, 0.0), c, relative);
    delta += selective_row(7, clamp(1.0 - abs(mx - 0.5) - abs(mn - 0.5), 0.0, 1.0), c, relative);
    delta += selective_row(8, max((0.5 - mx) * 2.0, 0.0), c, relative);
    return clamp(c - delta, vec3(0.0), vec3(1.0));
}

// Exposure on one channel (p = exposure scale, offset, gamma, transfer gamma). Per channel, not a
// loop over `c[i]`: FXC aborts on that inside `adjust`'s switch.
fn exposure(v: f32, p: vec4<f32>) -> f32 {
    if ((op.flags & F_HDR) != 0u) {
        let lin = v * p.x + p.y;
        if (p.z == 1.0) { return lin; }
        return sign(lin) * pow(abs(lin), 1.0 / p.z);
    }
    let lin = pow(max(t_decode(v, p.w) * p.x + p.y, 0.0), 1.0 / p.z);
    return clamp(t_encode(lin, p.w), 0.0, 1.0);
}

// Mirrors compose::adjust::levels_float; coefficients are master, R, G, B in LUT row 0.
fn levels_float(record: i32, v: f32) -> f32 {
    let base = record * 5;
    let t = (v - lut_at(base)) / max(lut_at(base + 1) - lut_at(base), 0.000001);
    let mapped = sign(t) * pow(abs(t), 1.0 / lut_at(base + 2));
    return lut_at(base + 3) + mapped * (lut_at(base + 4) - lut_at(base + 3));
}

fn tone_channel(row: i32, v: f32, identity: f32, extrapolate: f32) -> f32 {
    if (identity > 0.5) { return v; }
    // Mirrors compose::adjust::lut_extended: past 0..1 along the end segments' slopes, measured
    // over TONE_SLOPE_SPAN (16) table steps.
    if (extrapolate > 0.5 && abs(v) <= 3.0e38) {
        if (v < 0.0) {
            let a = textureLoad(lut_tex, vec2(0, row), 0).r;
            let b = textureLoad(lut_tex, vec2(16, row), 0).r;
            return a + v * (b - a) * (4095.0 / 16.0);
        }
        if (v > 1.0) {
            let a = textureLoad(lut_tex, vec2(4079, row), 0).r;
            let b = textureLoad(lut_tex, vec2(4095, row), 0).r;
            return b + (v - 1.0) * (b - a) * (4095.0 / 16.0);
        }
    }
    return lut(row, v);
}

// The cell hash the halftone screen's jitter offsets come from: compose::adjust::halftone::cell_noise,
// bit for bit, so the CPU and the GPU wobble each cell the same way.
fn halftone_noise(p: vec2<i32>) -> f32 {
    var h = (bitcast<u32>(p.x) * 0x8da6b343u) ^ (bitcast<u32>(p.y) * 0xd8163841u) ^ 0x9e3779b9u;
    h = h ^ (h >> 15u);
    h = h * 0x2c1b3c6du;
    h = h ^ (h >> 12u);
    return f32(h & 0xffffu) / 65536.0;
}

// The halftone screen axis `i`: 0 red, 1 green, 2 blue (blue's is the layer's own angle, and the
// mono screen's too). The axes arrive turned already (p0.yz, p1.xy, p1.zw; see
// compose::adjust::halftone::program_params).
fn halftone_axis(i: i32) -> vec2<f32> {
    if (i == 0) { return op.p1.xy; }
    if (i == 1) { return op.p1.zw; }
    return op.p0.yz;
}

// One screen's dot coverage at the document pixel `px`: compose::adjust::halftone::dot, the same
// cell grid, the same tone and shape maths, and one pixel of antialiasing across the dot's edge.
// Past the ink dot's merge point the screen turns into the paper the dots leave between them.
fn halftone_dot(tone: f32, px: vec2<i32>, axis: i32) -> f32 {
    let period = op.p0.x;
    let ax = halftone_axis(axis);
    let u = f32(px.x) * ax.x + f32(px.y) * ax.y;
    let v = f32(px.y) * ax.x - f32(px.x) * ax.y;
    let iu = floor(u / period);
    let iv = floor(v / period);
    let fu = u - iu * period;
    let fv = v - iv * period;
    let cell = vec2<i32>(i32(iu), i32(iv));
    let ox = (halftone_noise(cell) - 0.5) * op.p2.z * period;
    let oy = (halftone_noise(cell + vec2<i32>(7919, 104729)) - 0.5) * op.p2.z * period;
    let dx = fu - 0.5 * period - ox;
    let dy = fv - 0.5 * period - oy;
    let da = abs(dx);
    let db = abs(dy);
    var t = clamp((tone - 0.5) * (1.0 + op.p2.x) + 0.5 + op.p2.y, 0.0, 1.0);
    // White and black tolerance (op.p3.y, op.p3.z): the ends of the tone range print as pure
    // paper and pure ink. White first, as a tone can only be clipped from one end.
    if (t >= 1.0 - op.p3.y) {
        t = 1.0;
    } else if (t <= op.p3.z) {
        t = 0.0;
    }
    let area = clamp((1.0 - t) * op.p0.w, 0.0, 1.0);
    let cell_area = period * period;
    let shape = i32(op.p2.w);
    // The ink fraction at which the shape reaches its cell's edges (a circle at π/4, a diamond
    // and the ellipse at half their cell); a square, line and cross tile and never merge.
    var merge_at = 1.0;
    if (shape == 0) {
        merge_at = 0.7853982;
    } else if (shape == 1 || shape == 2) {
        merge_at = 0.5;
    }
    if (area <= merge_at) {
        let a = max(area, 0.0001);
        var sd = 0.0;
        if (shape == 0) {
            sd = sqrt(dx * dx + dy * dy) - period * sqrt(a / 3.1415927);
        } else if (shape == 1) {
            sd = (da + db - period * sqrt(a * 0.5)) * 0.70710678;
        } else if (shape == 2) {
            let r = period * sqrt(a / 3.1415927);
            let ea = r * 1.4;
            let eb = r * 0.7;
            sd = (sqrt((dx * dx) / (ea * ea) + (dy * dy) / (eb * eb)) - 1.0) * eb;
        } else if (shape == 3) {
            sd = max(da, db) - period * sqrt(a) * 0.5;
        } else if (shape == 4) {
            sd = min(da, db) - period * (1.0 - sqrt(1.0 - a)) * 0.5;
        } else {
            sd = db - period * a * 0.5;
        }
        // A dot smaller than a pixel covers no more than its own area, which keeps near-white
        // paper clean; the 1px edge keeps dots and line screens smooth at any angle.
        return min(clamp(0.5 - sd, 0.0, 1.0), area * cell_area);
    }
    // The paper between four merged dots: at full ink there is none, so black prints solid.
    let paper = 1.0 - area;
    let r2 = period * sqrt(paper / 3.1415927);
    let cx = da - 0.5 * period;
    let cy = db - 0.5 * period;
    let hole = min(clamp(0.5 - (sqrt(cx * cx + cy * cy) - r2), 0.0, 1.0), paper * cell_area);
    return 1.0 - hole;
}


// ---- C3's CMYK screen print (compose::adjust::cmyk_screen) ----------------------------------

// C3's `webAdjustCMYKInkBySaturation`: a strength above 0 pushes an ink towards solid, a negative
// one thins it towards the paper.
fn cmyk_ink(ink: f32, adjustment: f32) -> f32 {
    let amount = clamp(adjustment / 100.0, -1.0, 1.0);
    let base = clamp(ink, 0.0, 1.0);
    if (amount >= 0.0) { return base + (1.0 - base) * amount * (1.0 - base * 0.35); }
    return base * (1.0 + amount);
}

// C3's `webScreenPrintDot`: a round dot of the ink's area inside a cell turned by `angle`.
fn cmyk_dot(x: f32, y: f32, angle_deg: f32, cell: f32, ink: f32) -> f32 {
    let a = angle_deg * 0.017453292;
    let sa = sin(a);
    let ca = cos(a);
    let rx = x * ca - y * sa;
    let ry = x * sa + y * ca;
    let c = max(cell, 1.0);
    let cx = fract(rx / c) - 0.5;
    let cy = fract(ry / c) - 0.5;
    let radius = sqrt(clamp(ink, 0.0, 1.0)) * 0.62;
    let d = sqrt(cx * cx + cy * cy);
    let edge = radius + 0.055;
    if (d <= radius) { return 1.0; }
    if (d >= edge) { return 0.0; }
    let t = (d - radius) / (edge - radius);
    return 1.0 - t * t * (3.0 - 2.0 * t);
}

// Line art's appearance mix, C3's `webApplyLineArtField`: given the pixel's edge amount the three
// zone weights, sharpness, line colour and blend mode are a pointwise function, so the field build
// never depends on them.
fn line_art_ink(c: vec3<f32>, maxd: f32, src: vec4<f32>) -> vec4<f32> {
    let intensity = op.p0.x / 100.0;
    if (intensity <= 0.0) { return src; }
    let sharpness = op.p0.y / 100.0;
    let zones = vec3(op.p0.w, op.p1.x, op.p1.y) / 100.0;
    let ink = vec3(op.p1.z, op.p1.w, op.p2.x);
    let blend = i32(op.p2.y);
    let centre = luma709(c);
    let opacity = clamp(dot(zone_weights(centre), zones), 0.0, 1.0);
    if (opacity <= 0.0) { return src; }
    let edge_soft = max(0.085 - pow(sharpness, 1.35) * 0.082, 0.00001);
    let mask = smooth01(0.06, 0.06 + edge_soft, maxd);
    let alpha = clamp(mask * clamp(maxd * 1.2, 0.0, 1.0) * intensity * opacity, 0.0, 1.0);
    if (alpha <= 0.0) { return src; }
    var blended = ink;
    if (blend == 1) {
        blended = c * ink;
    } else if (blend == 2) {
        blended = 1.0 - (1.0 - c) * (1.0 - ink);
    } else if (blend == 3) {
        blended = select(2.0 * c * ink, 1.0 - 2.0 * (1.0 - c) * (1.0 - ink), c >= vec3<f32>(0.5));
    }
    return vec4(clamp(c + (blended - c) * alpha, vec3(0.0), vec3(1.0)), src.a);
}

// ---- Lab / CMYK own-channel adjustments and exact gradient stops ----------------------------

fn lab_norm3(c: vec3<f32>) -> vec3<f32> {
    let l = srgb_to_lab(c);
    return vec3<f32>(l.x / 100.0, (l.y + 128.0) / 255.0, (l.z + 128.0) / 255.0);
}
fn lab_denorm3(n: vec3<f32>) -> vec3<f32> {
    return lab_to_srgb(vec3<f32>(n.x * 100.0, n.y * 255.0 - 128.0, n.z * 255.0 - 128.0));
}

// The CMYK device-link tables packed in the first 104 LUT rows (see plan/lower.rs):
// sRGB→CMYK 33³×4 grid, 4 post tables; CMYK→sRGB 17⁴×3 grid, 3 post tables.
const CMY_OP_ROW: i32 = 104;
const CMY_FROM_POST: i32 = 143748;
const CMY_TO_GRID: i32 = 160132;
const CMY_TO_POST: i32 = 410695;

fn cm_load4(off: i32) -> vec4<f32> {
    return vec4<f32>(lut_at(off), lut_at(off + 1), lut_at(off + 2), lut_at(off + 3));
}

fn cm_tetra4(base: i32, sx: i32, sy: i32, sz: i32, rx: f32, ry: f32, rz: f32) -> vec4<f32> {
    let c000 = base;
    let c100 = base + sx;
    let c010 = base + sy;
    let c001 = base + sz;
    let c110 = base + sx + sy;
    let c101 = base + sx + sz;
    let c011 = base + sy + sz;
    let c111 = base + sx + sy + sz;
    var p1: i32;
    var p2: i32;
    var p3: i32;
    var w1: f32;
    var w2: f32;
    var w3: f32;
    if (rx >= ry) {
        if (ry >= rz) {
            p1 = c100; p2 = c110; p3 = c111; w1 = rx; w2 = ry; w3 = rz;
        } else if (rx >= rz) {
            p1 = c100; p2 = c101; p3 = c111; w1 = rx; w2 = rz; w3 = ry;
        } else {
            p1 = c001; p2 = c101; p3 = c111; w1 = rz; w2 = rx; w3 = ry;
        }
    } else if (rx >= rz) {
        p1 = c010; p2 = c110; p3 = c111; w1 = ry; w2 = rx; w3 = rz;
    } else if (ry >= rz) {
        p1 = c010; p2 = c011; p3 = c111; w1 = ry; w2 = rz; w3 = rx;
    } else {
        p1 = c001; p2 = c011; p3 = c111; w1 = rz; w2 = ry; w3 = rx;
    }
    let v0 = cm_load4(c000);
    let v1 = cm_load4(p1);
    let v2 = cm_load4(p2);
    let v3 = cm_load4(p3);
    return v0 + (v1 - v0) * w1 + (v2 - v1) * w2 + (v3 - v2) * w3;
}

fn cm_post(off: i32, ch: i32, x: f32) -> f32 {
    let r = sqrt(sqrt(clamp(x, 0.0, 1.0))) * 4095.0;
    let i = min(i32(floor(r)), 4094);
    let f = r - f32(i);
    let a = lut_at(off + ch * 4096 + i);
    let b = lut_at(off + ch * 4096 + i + 1);
    return a + (b - a) * f;
}

// photocraft_color::convert::rgb_to_cmyk through the active profile's 3D grid + post curves.
fn cmyk_from_rgb(c: vec3<f32>) -> vec4<f32> {
    let v = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let p = v * 32.0;
    let i = min(vec3<i32>(floor(p)), vec3<i32>(31));
    let r = p - vec3<f32>(i);
    let base = i.x * 4356 + i.y * 132 + i.z * 4;
    let mid = cm_tetra4(base, 4356, 132, 4, r.x, r.y, r.z);
    return vec4<f32>(
        cm_post(CMY_FROM_POST, 0, mid.x),
        cm_post(CMY_FROM_POST, 1, mid.y),
        cm_post(CMY_FROM_POST, 2, mid.z),
        cm_post(CMY_FROM_POST, 3, mid.w),
    );
}

// photocraft_color::convert::cmyk_to_rgb through the active profile's 4D grid + post curves.
fn cmyk_to_rgb(ink: vec4<f32>) -> vec3<f32> {
    let v = clamp(ink, vec4<f32>(0.0), vec4<f32>(1.0));
    let p = v * 16.0;
    let i = min(vec4<i32>(floor(p)), vec4<i32>(15));
    let r = p - vec4<f32>(i);
    let base = CMY_TO_GRID + i.x * 14739 + i.y * 867 + i.z * 51 + i.w * 3;
    var lo = cm_tetra4(base, 867, 51, 3, r.y, r.z, r.w);
    if (r.x > 0.0) {
        let hi = cm_tetra4(base + 14739, 867, 51, 3, r.y, r.z, r.w);
        lo = lo + (hi - lo) * r.x;
    }
    return vec3<f32>(cm_post(CMY_TO_POST, 0, lo.x), cm_post(CMY_TO_POST, 1, lo.y), cm_post(CMY_TO_POST, 2, lo.z));
}

fn cmyk_ink_luma(ink: vec4<f32>) -> f32 {
    let paper = 1.0 - clamp(ink.w, 0.0, 1.0);
    let r = (1.0 - clamp(ink.x, 0.0, 1.0)) * paper;
    let g = (1.0 - clamp(ink.y, 0.0, 1.0)) * paper;
    let b = (1.0 - clamp(ink.z, 0.0, 1.0)) * paper;
    return 0.299 * r + 0.587 * g + 0.114 * b;
}

// Exact piecewise gradient evaluation for coincident stops packed as (t, r, g, b) in LUT rows.
// `op.p0.z` holds the stop count (0: the regular 4096-entry colour LUT rows).
fn gm_stop(i: i32) -> f32 {
    return lut_at(4 * i);
}

fn gradient_sample(t: f32) -> vec3<f32> {
    let n = i32(op.p0.z + 0.5);
    if (n > 0) {
        if (t <= gm_stop(0)) {
            return vec3<f32>(lut_at(1), lut_at(2), lut_at(3));
        }
        let last = n - 1;
        if (t > gm_stop(last)) {
            return vec3<f32>(lut_at(4 * last + 1), lut_at(4 * last + 2), lut_at(4 * last + 3));
        }
        // First stop whose time is >= t; the segment is [lo - 1, lo], matching the CPU's
        // windows scan (a coincident pair snaps to the earlier stop at exactly that time).
        var lo = 1;
        var hi = last;
        loop {
            if (lo >= hi) { break; }
            let mid = (lo + hi) >> 1;
            if (t <= gm_stop(mid)) { hi = mid; } else { lo = mid + 1; }
        }
        let a = 4 * (lo - 1);
        let b = 4 * lo;
        let ta = lut_at(a);
        let tb = lut_at(b);
        let ca = vec3<f32>(lut_at(a + 1), lut_at(a + 2), lut_at(a + 3));
        let cb = vec3<f32>(lut_at(b + 1), lut_at(b + 2), lut_at(b + 3));
        let k = select(0.0, (t - ta) / (tb - ta), tb > ta);
        return ca + (cb - ca) * k;
    }
    return vec3<f32>(lut(0, t), lut(1, t), lut(2, t));
}

// Hue/Saturation core shared by the RGB kernel and the CMYK ink path (which runs it on 1 - ink
// with depth None). `row_base` is where its range tables start (0 for RGB, 104 after the CMYK
// device-link rows).
fn hue_sat_core(c: vec3<f32>, p0: vec4<f32>, p1: vec4<f32>, row_base: i32, hdr: bool) -> vec3<f32> {
    let hsl = rgb_to_hsl(c);
    var hh: f32;
    var ss: f32;
    var dh = 0.0;
    var ds = 0.0;
    var dl = 0.0;
    if (p1.x > 0.5) {
        dh = lut(row_base + 0, hsl.x);
        ds = lut(row_base + 1, hsl.x);
        dl = lut(row_base + 2, hsl.x);
    }
    let sat = clamp(p0.y + ds, -1.0, 1.0);
    let light = clamp(p0.z, -1.0, 1.0);
    if (p0.w > 0.5) {
        var ll = hsl.z * (1.0 + light);
        if (light > 0.0) { ll = hsl.z + (1.0 - hsl.z) * light; }
        return hsl_to_rgb(rem_euclid(p0.x, 360.0) / 360.0, min(abs(sat), 1.0), ll);
    }
    var lc = c * (1.0 + light);
    if (light > 0.0) { lc = c + (1.0 - c) * light; }
    let lh = rgb_to_hsl(lc);
    hh = rem_euclid(lh.x + (p0.x + dh) / 360.0, 1.0);
    var rgb: vec3<f32>;
    if (hdr) {
        var k: f32;
        if (sat <= 0.0) {
            k = 1.0 - floor(-sat * 256.0 + 1e-4) / 256.0;
        } else {
            let steps = min(u32(floor(sat * 254.0 + 1e-4)), 254u);
            k = f32(min(65280u / (255u - steps), 32767u)) / 256.0;
        }
        let d = (max(max(lc.r, lc.g), lc.b) - min(min(lc.r, lc.g), lc.b)) * k;
        let lo = lh.z - d / 2.0;
        let hi = lh.z + d / 2.0;
        rgb = vec3<f32>(hue_ch(lo, hi, hh + 1.0 / 3.0), hue_ch(lo, hi, hh), hue_ch(lo, hi, hh - 1.0 / 3.0));
    } else {
        if (sat > 0.0) {
            ss = clamp(lh.y / max(1.0 - sat, 1.0 / 512.0), 0.0, 1.0);
        } else {
            ss = clamp(lh.y * (1.0 + sat), 0.0, 1.0);
        }
        rgb = hsl_to_rgb(hh, ss, lh.z);
    }
    let rl = clamp(dl, -1.0, 1.0);
    if (rl > 0.0) {
        rgb = rgb + (vec3<f32>(max(rgb.r, max(rgb.g, rgb.b))) - rgb) * rl;
    } else if (rl < 0.0) {
        rgb = rgb + (vec3<f32>(min(rgb.r, min(rgb.g, rgb.b))) - rgb) * -rl;
    }
    return rgb;
}

fn adjust(c: vec3<f32>) -> vec3<f32> {
    let hdr = (op.flags & F_HDR) != 0u;
    let p0 = op.p0;
    let p1 = op.p1;
    let p2 = op.p2;
    let p3 = op.p3;
    switch op.kind {
        case 1: { return 1.0 - c; }                                            // Invert
        case 2: {                                                              // Threshold (compose::adjust::threshold_white)
            // p0.x = 8-bit level; p0.y = 1: 8-bit levels, 2: 16-bit samples against p0.z, 0: float.
            // Sums of 30 R + 59 G + 11 B over whole samples are exact in f32.
            var white = lum(c) * 255.0 >= p0.x;
            if p0.y > 0.5 {
                let q = select(32768.0, 255.0, p0.y < 1.5);
                let v = floor(clamp(c, vec3(0.0), vec3(1.0)) * q + 0.5);
                let s = 30.0 * v.r + 59.0 * v.g + 11.0 * v.b;
                white = select(s >= 100.0 * p0.z, s > 100.0 * p0.x - 50.0, p0.y < 1.5);
            }
            return vec3(select(0.0, 1.0, white));
        }
        case 3: {                                                              // Posterize (p0.x levels; p0.y = 1: 16-bit)
            if p0.y > 0.5 { return vec3(posterize16(c.r, p0.x), posterize16(c.g, p0.x), posterize16(c.b, p0.x)); }
            return vec3(posterize(c.r, p0.x), posterize(c.g, p0.x), posterize(c.b, p0.x));
        }
        case 4: {                                                              // B/C legacy: brightness before (p0.x) or after (p0.w) contrast around the pivot (p0.z); 32-bit unclipped
            let v = (c + p0.x - p0.z) * p0.y + p0.z + p0.w;
            if (hdr) { return v; }
            return clamp(v, vec3(0.0), vec3(1.0));
        }
        case 6: { return vec3(exposure(c.r, p0), exposure(c.g, p0), exposure(c.b, p0)); }  // Exposure
        case 7: { return vec3(tone_channel(0, c.r, p0.x, p0.w), tone_channel(1, c.g, p0.y, p0.w), tone_channel(2, c.b, p0.z, p0.w)); } // Levels / Curves / modern Brightness/Contrast (compose::adjust::modern_lut)
        case 17: { return vec3(levels_float(0, levels_float(1, c.r)), levels_float(0, levels_float(2, c.g)), levels_float(0, levels_float(3, c.b))); }
        case 8: { return hue_sat_core(c, p0, p1, 0, hdr); }                        // Hue/Saturation
        case 9: {                                                              // Vibrance
            // compose::adjust::vibrance_px: linear light (transfer p0.z), Vibrance (p0.x, boost
            // fit p1, p2.xyz) then Saturation (p0.y) towards 0.288 R + 0.712 G; p0.w the ceiling.
            var l = vec3(t_decode(c.r, p0.z), t_decode(c.g, p0.z), t_decode(c.b, p0.z));
            if (p0.x != 0.0) { l = vibrance_lin(l, p0.x, p1, p2.xyz); }
            if (p0.y != 0.0) {
                let g = 0.288 * l.r + 0.712 * l.g;
                l = clamp(vec3(g) + (1.0 + p0.y) * (l - vec3(g)), vec3(0.0), vec3(p0.w));
            }
            l = clamp(l, vec3(0.0), vec3(p0.w));
            return vec3(t_encode(l.r, p0.z), t_encode(l.g, p0.z), t_encode(l.b, p0.z));
        }
        case 10: {                                                             // Channel mixer (32-bit unclipped)
            let lo = select(0.0, -F32_MAX, hdr);
            let hi = select(1.0, F32_MAX, hdr);
            let r = clamp(dot(p0.xyz, c) + p0.w, lo, hi);
            if (p3.x > 0.5) { return vec3(r); }
            return vec3(r, clamp(dot(p1.xyz, c) + p1.w, lo, hi), clamp(dot(p2.xyz, c) + p2.w, lo, hi));
        }
        case 11: {                                                             // Photo filter
            // compose::adjust::photo_filter_matrix (rows p0..p2) in linear light, then SetLum.
            // 32-bit samples are linear already and stay unclipped.
            if (hdr) { return vec3(dot(p0.xyz, c), dot(p1.xyz, c), dot(p2.xyz, c)); }
            let g = p3.y;
            let lin = vec3(t_decode(c.r, g), t_decode(c.g, g), t_decode(c.b, g));
            var f = vec3(t_encode(dot(p0.xyz, lin), g), t_encode(dot(p1.xyz, lin), g), t_encode(dot(p2.xyz, lin), g));
            if (p3.x > 0.5) { f = set_lum(f, lum(c), 1.0); }
            return clamp(f, vec3(0.0), vec3(1.0));
        }
        case 12: {                                                             // Black & White
            // compose::adjust::black_white_gray: grey + secondary + primary parts, weighted.
            var w = array<f32, 6>(p0.x, p0.y, p0.z, p0.w, p1.x, p1.y);
            let mx = max(c.r, max(c.g, c.b));
            let mn = min(c.r, min(c.g, c.b));
            let mid = c.r + c.g + c.b - mx - mn;
            var primary = 4;
            if (c.r >= c.g && c.r >= c.b) { primary = 0; } else if (c.g >= c.b) { primary = 2; }
            var secondary = 5;
            if (c.b <= c.r && c.b <= c.g) { secondary = 1; } else if (c.r <= c.g) { secondary = 3; }
            // 32-bit: superwhites stay, up to Photoshop's 16
            let g = clamp(mn + (mid - mn) * w[secondary] / 100.0 + (mx - mid) * w[primary] / 100.0, 0.0, select(1.0, 16.0, hdr));
            if (p1.z > 0.5) {
                if (hdr) { return set_lum(p2.rgb, g, F32_MAX); }                // 32-bit: nothing clips at 1
                return clamp(set_lum(p2.rgb, g, 1.0), vec3(0.0), vec3(1.0));   // Color blend of the tint
            }
            return vec3(g);
        }
        case 13: {                                                             // Gradient map (driven by the W3C luminosity)
            var t = lum(c);
            if (p0.x > 0.5) { t = 1.0 - t; }
            var o = gradient_sample(t);
            if (p0.y > 0.5) { o = clamp(o + bayer4(adj_px) / 255.0, vec3(0.0), vec3(1.0)); }
            return o;
        }
        case 40: {                                                             // Lab Invert (L, a, b stored channels)
            let n = lab_norm3(c);
            let o = vec3<f32>(1.0 - clamp(n.x, 0.0, 1.0), p0.x - clamp(n.y, 0.0, 1.0), p0.x - clamp(n.z, 0.0, 1.0));
            return lab_denorm3(o);
        }
        case 41: {                                                             // Lab Posterize
            let n = lab_norm3(c);
            if (p0.y > 0.5) {
                return lab_denorm3(vec3<f32>(posterize16(n.x, p0.x), posterize16(n.y, p0.x), posterize16(n.z, p0.x)));
            }
            return lab_denorm3(vec3<f32>(posterize(n.x, p0.x), posterize(n.y, p0.x), posterize(n.z, p0.x)));
        }
        case 42: {                                                             // Lab Threshold (split on L, neutral result)
            let l = clamp(lab_norm3(c).x, 0.0, 1.0);
            return vec3<f32>(select(0.0, 1.0, round_half_up(l * 255.0) >= p0.x));
        }
        case 43: {                                                             // Lab Brightness/Contrast (L only)
            let n = lab_norm3(c);
            var l: f32;
            if (p1.x > 0.5) {
                l = lut(0, n.x);
            } else {
                l = clamp((n.x + p0.x - p0.z) * p0.y + p0.z + p0.w, 0.0, 1.0);
            }
            if (l == n.x) { return c; }
            let before = lab_denorm3(n);
            let after = lab_denorm3(vec3<f32>(l, n.y, n.z));
            return clamp(c + after - before, vec3<f32>(0.0), vec3<f32>(1.0));
        }
        case 45: {                                                             // Lab Gradient map (driven by L)
            var t = clamp(lab_norm3(c).x, 0.0, 1.0);
            if (p0.x > 0.5) { t = 1.0 - t; }
            var o = gradient_sample(t);
            if (p0.y > 0.5) { o = clamp(o + bayer4(adj_px) / 255.0, vec3<f32>(0.0), vec3<f32>(1.0)); }
            return o;
        }
        case 46: {                                                             // Levels / Curves in Lab space
            let n = lab_norm3(c);
            let o = vec3<f32>(lut(0, n.x), lut(1, n.y), lut(2, n.z));
            if (o.x == n.x && o.y == n.y && o.z == n.z) { return c; }
            let before = lab_denorm3(n);
            let after = lab_denorm3(o);
            return clamp(c + after - before, vec3<f32>(0.0), vec3<f32>(1.0));
        }
        case 50: {                                                             // CMYK Invert (each ink, black included)
            let ink = cmyk_from_rgb(c);
            let out = vec4<f32>(1.0 - clamp(ink.x, 0.0, 1.0), 1.0 - clamp(ink.y, 0.0, 1.0), 1.0 - clamp(ink.z, 0.0, 1.0), 1.0 - clamp(ink.w, 0.0, 1.0));
            return cmyk_to_rgb(out);
        }
        case 51: {                                                             // CMYK Posterize (stored 1 - ink values)
            let ink = cmyk_from_rgb(c);
            var out: vec4<f32>;
            if (p0.y > 0.5) {
                out = vec4<f32>(
                    1.0 - posterize16(1.0 - ink.x, p0.x), 1.0 - posterize16(1.0 - ink.y, p0.x),
                    1.0 - posterize16(1.0 - ink.z, p0.x), 1.0 - posterize16(1.0 - ink.w, p0.x),
                );
            } else {
                out = vec4<f32>(
                    1.0 - posterize(1.0 - ink.x, p0.x), 1.0 - posterize(1.0 - ink.y, p0.x),
                    1.0 - posterize(1.0 - ink.z, p0.x), 1.0 - posterize(1.0 - ink.w, p0.x),
                );
            }
            return cmyk_to_rgb(out);
        }
        case 52: {                                                             // CMYK Threshold (ink luma)
            let ink = cmyk_from_rgb(c);
            let black = round_half_up(cmyk_ink_luma(ink) * 255.0) < p0.x;
            return cmyk_to_rgb(vec4<f32>(0.0, 0.0, 0.0, select(0.0, 1.0, black)));
        }
        case 53: {                                                             // CMYK Brightness/Contrast (ink curve row 104)
            let ink = cmyk_from_rgb(c);
            let out = vec4<f32>(
                1.0 - lut(CMY_OP_ROW, 1.0 - ink.x), 1.0 - lut(CMY_OP_ROW, 1.0 - ink.y),
                1.0 - lut(CMY_OP_ROW, 1.0 - ink.z), 1.0 - lut(CMY_OP_ROW, 1.0 - ink.w),
            );
            return cmyk_to_rgb(out);
        }
        case 54: {                                                             // CMYK Hue/Saturation (non-colorize, on 1 - ink)
            let ink = cmyk_from_rgb(c);
            let q = vec3<f32>(1.0 - ink.x, 1.0 - ink.y, 1.0 - ink.z);
            let p = hue_sat_core(q, p0, p1, CMY_OP_ROW, false);
            let out = vec4<f32>(clamp(1.0 - p.x, 0.0, 1.0), clamp(1.0 - p.y, 0.0, 1.0), clamp(1.0 - p.z, 0.0, 1.0), ink.w);
            return cmyk_to_rgb(out);
        }
        case 55: {                                                             // CMYK Color Balance (on 1 - ink)
            let ink = cmyk_from_rgb(c);
            let p = vec3<f32>(
                tone_channel(CMY_OP_ROW, 1.0 - ink.x, 0.0, 0.0),
                tone_channel(CMY_OP_ROW + 1, 1.0 - ink.y, 0.0, 0.0),
                tone_channel(CMY_OP_ROW + 2, 1.0 - ink.z, 0.0, 0.0),
            );
            let out = vec4<f32>(clamp(1.0 - p.x, 0.0, 1.0), clamp(1.0 - p.y, 0.0, 1.0), clamp(1.0 - p.z, 0.0, 1.0), ink.w);
            return cmyk_to_rgb(out);
        }
        case 56: {                                                             // Levels / Curves in CMYK space (4 ink rows at 104..107)
            let ink = cmyk_from_rgb(c);
            let out = vec4<f32>(
                1.0 - lut(CMY_OP_ROW, 1.0 - ink.x),
                1.0 - lut(CMY_OP_ROW + 1, 1.0 - ink.y),
                1.0 - lut(CMY_OP_ROW + 2, 1.0 - ink.z),
                1.0 - lut(CMY_OP_ROW + 3, 1.0 - ink.w),
            );
            if (out.x == ink.x && out.y == ink.y && out.z == ink.z && out.w == ink.w) { return c; }
            let before = cmyk_to_rgb(ink);
            let after = cmyk_to_rgb(out);
            return clamp(c + after - before, vec3<f32>(0.0), vec3<f32>(1.0));
        }
        case 15: { return selective_color(c, p0.x > 0.5); }                       // Selective color
        case 27: {                                                              // CMYK screen print (compose::adjust::cmyk_screen)
            // p0 = cell side, base angle, cyan %, magenta %; p1 = yellow %, black %.
            let rgb = clamp(c, vec3(0.0), vec3(1.0));
            let pos = vec2<f32>(f32(adj_px.x) + 0.5, f32(adj_px.y) + 0.5);
            let cmy = vec3(1.0 - rgb.r, 1.0 - rgb.g, 1.0 - rgb.b);
            var k = min(min(cmy.r, cmy.g), cmy.b);
            let denom = max(1.0 - k, 0.0001);
            let plates = vec3(
                cmyk_ink((cmy.r - k) / denom, op.p0.z),
                cmyk_ink((cmy.g - k) / denom, op.p0.w),
                cmyk_ink((cmy.b - k) / denom, op.p1.x),
            );
            k = cmyk_ink(clamp(k, 0.0, 1.0), op.p1.y);
            let cell = max(op.p0.x, 1.0);
            let angle = op.p0.y;
            let cd = cmyk_dot(pos.x + 0.35, pos.y - 0.2, angle + 15.0, cell, plates.x);
            let md = cmyk_dot(pos.x - 0.25, pos.y + 0.3, angle + 75.0, cell, plates.y);
            let yd = cmyk_dot(pos.x + 0.15, pos.y + 0.18, angle, cell, plates.z);
            let kd = cmyk_dot(pos.x, pos.y, angle + 45.0, cell * 0.86, k);
            let inked = vec3(
                clamp(1.0 - cd * 0.92, 0.0, 1.0),
                clamp(1.0 - md * 0.90, 0.0, 1.0),
                clamp(1.0 - yd * 0.86, 0.0, 1.0),
            );
            // Per channel, as `webApplyCMYKScreenPrint`: cyan absorbs red, magenta green, yellow
            // blue, and the black plate all three. A single scalar would blacken every colour.
            let paper = inked * (1.0 - kd * 0.94);
            return clamp(rgb + (paper - rgb) * 0.86, vec3(0.0), vec3(1.0));
        }
        case 18: {                                                              // Halftone (compose::adjust::halftone)
            // p3 = (flags, white, black, 0): bit 0 one screen per channel, bit 1 Preserve White.
            let ht_flags = i32(p3.x + 0.5);
            if ((ht_flags & 2) != 0 && min(min(c.r, c.g), c.b) >= 252.0 / 255.0) { return c; }
            if ((ht_flags & 1) != 0) {
                return vec3(1.0 - halftone_dot(c.r, adj_px, 0), 1.0 - halftone_dot(c.g, adj_px, 1), 1.0 - halftone_dot(c.b, adj_px, 2));
            }
            let tone = 0.3 * c.r + 0.59 * c.g + 0.11 * c.b;
            return vec3(1.0 - halftone_dot(tone, adj_px, 2));
        }
        case 16: {                                                             // Color lookup (3D LUT)
            var o = color_lookup(c, i32(p0.x), p0.y > 0.5);
            if (p0.z > 0.5) { o = clamp(o + bayer4(adj_px) / 255.0, vec3(0.0), vec3(1.0)); }
            return o;
        }
        default: { return c; }
    }
    // FXC needs a return after a switch of returns (see blend_channel).
    return c;
}

// ---- fills ----------------------------------------------------------------------------------

fn gradient_t(d: vec2<i32>) -> f32 {
    // p0 = (angle°, scale, reverse, style), p1 = frame (x0, y0, w, h)
    let w = max(op.p1.z, 1.0);
    let h = max(op.p1.w, 1.0);
    // p2.xy: centre offset as a fraction of the bounds (gradient overlays; 0 for fills).
    let cx = op.p1.x + w / 2.0 + op.p2.x * w;
    let cy = op.p1.y + h / 2.0 + op.p2.y * h;
    let a = radians(op.p0.x);
    let s = sin(a);
    let c = cos(a);
    let dx = f32(d.x) + 0.5 - cx;
    let dy = f32(d.y) + 0.5 - cy;
    let along = dx * c - dy * s;
    let across = dx * s + dy * c;
    let len = max(sqrt((c * w) * (c * w) + (s * h) * (s * h)), 1.0) * max(op.p0.y, 1e-3);
    // effects::gradient_t: Linear / Reflected span the bounds' chord along the angle.
    let chord = max(min(w / max(abs(c), 1e-6), h / max(abs(s), 1e-6)), 1.0) * max(op.p0.y, 1e-3);
    // Linear / Reflected sample the pixel's top-left corner (effects::gradient_t).
    let corner = 0.5 * (c - s);
    var t: f32;
    switch i32(op.p0.w) {
        case 1: { t = sqrt(dx * dx + dy * dy) / (len / 2.0); }                  // Radial
        case 2: { t = rem_euclid((a - atan2(-dy, dx)) / 6.28318530718, 1.0); }   // Angle
        case 3: { t = abs((along - corner) / (chord / 2.0)); }                  // Reflected
        case 4: { t = (abs(along) + abs(across)) / (len / 2.0); }               // Diamond
        default: { t = (along - corner) / chord + 0.5; }                        // Linear
    }
    t = clamp(t, 0.0, 1.0);
    if (op.p0.z > 0.5) { t = 1.0 - t; }
    return t;
}

// photocraft_color::dither_noise: the gradient dither's position hash, in [0, 1).
fn dither_noise(d: vec2<i32>) -> f32 {
    var h = (bitcast<u32>(d.x) * 0x9E3779B1u) ^ (bitcast<u32>(d.y) * 0x85EBCA77u);
    h = h ^ (h >> 15u);
    h = h * 0x2C1B3C6Du;
    h = h ^ (h >> 12u);
    return f32(h & 0xFFFFu) / 65535.0;
}

fn layer_texel(d: vec2<i32>) -> vec4<f32> {
    if ((op.flags & F_GRADIENT) != 0u) {
        let t = gradient_t(d);
        var c = vec4(lut(0, t), lut(1, t), lut(2, t), lut(3, t));
        // p2.w: dither (gradient fills), rounded to p2.z levels on integer documents.
        if (op.p2.w > 0.5) {
            var rgb = clamp(c.rgb + (dither_noise(d) - 0.5) / 255.0, vec3(0.0), vec3(1.0));
            if (op.p2.z > 0.0) { rgb = floor(rgb * op.p2.z + 0.5) / op.p2.z; }
            c = vec4(rgb, c.a);
        }
        return c;
    }
    if ((op.flags & F_TEX) != 0u) {
        let q = d - op.tex_origin;
        if (inside(q, op.tex_size)) {
            return textureLoad(layer_tex, q, 0);
        }
    }
    return op.color;
}

// ---- passes ---------------------------------------------------------------------------------

// A layer's own pixels (raster / fill), times its mask.
@fragment
fn fs_content(in: VOut) -> @location(0) vec4<f32> {
    let d = doc_px(local(in.pos));
    var c = layer_texel(d);
    c.a = c.a * mask_value(d);
    return c;
}

// Multiply alpha of A by the mask (isolated group content).
@fragment
fn fs_mask(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    var c = textureLoad(tex_a, p, 0);
    c.a = c.a * mask_value(doc_px(p));
    return c;
}

// blend_into(backdrop = b, src = s, mode, opacity) at chunk pixel p, including Dissolve.
fn blend_px(p: vec2<i32>, b: vec4<f32>, src: vec4<f32>) -> vec4<f32> {
    var s = src;
    if (s.a <= 0.0) { return b; }
    if (op.mode == M_DISSOLVE) {
        s.a = select(0.0, 1.0, dissolve_noise(doc_px(p)) < s.a * op.opacity * op.fill);
        return composite(M_NORMAL, b, s, 1.0);
    }
    return composite_fill(op.mode, b, s, op.opacity, op.fill, (op.flags & F_TEXT_GAMMA) != 0u);
}

// blend_into(backdrop = A, src = B, mode, opacity), including Dissolve.
@fragment
fn fs_blend(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    return blend_px(p, textureLoad(tex_a, p, 0), textureLoad(tex_b, p, 0));
}

// fs_content then fs_blend in one pass: the layer's own pixels (times its mask) blended straight
// onto A, without writing them to a chunk texture and reading them back.
@fragment
fn fs_layerblend(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let d = doc_px(p);
    var s = layer_texel(d);
    s.a = s.a * mask_value(d);
    return blend_px(p, textureLoad(tex_a, p, 0), s);
}

// The pixel at document pixel d of an extra layer of fs_layerbatch: an unmasked plain layer whose
// pixels are in texture `t` (0: tex_b, 1: tex_c, 2: map_tex). Three vec4 of the record describe
// it: geo = (texture origin x, y, size w, h), color = its colour outside the texture,
// prm = (opacity, fill, mode, 1 when it has a texture), all whole numbers stored as floats.
fn batch_texel(t: i32, d: vec2<i32>, geo: vec4<f32>, color: vec4<f32>, prm: vec4<f32>) -> vec4<f32> {
    let q = d - vec2<i32>(geo.xy);
    if (prm.w > 0.5 && inside(q, vec2<i32>(geo.zw))) {
        if (t == 0) {
            return textureLoad(tex_b, q, 0);
        } else if (t == 1) {
            return textureLoad(tex_c, q, 0);
        }
        return textureLoad(map_tex, q, 0);
    }
    return color;
}

// One extra layer of fs_layerbatch (see batch_texel) blended onto b at document pixel d.
fn batch_layer(t: i32, d: vec2<i32>, b: vec4<f32>, geo: vec4<f32>, color: vec4<f32>, prm: vec4<f32>) -> vec4<f32> {
    let s = batch_texel(t, d, geo, color, prm);
    if (s.a <= 0.0) { return b; }
    return composite_fill(i32(prm.z), b, s, prm.x, prm.y, false);
}

// batch_layer of a Normal layer outside Lab documents.
fn batch_layer_normal(t: i32, d: vec2<i32>, b: vec4<f32>, geo: vec4<f32>, color: vec4<f32>, prm: vec4<f32>) -> vec4<f32> {
    let s = batch_texel(t, d, geo, color, prm);
    if (s.a <= 0.0) { return b; }
    return composite_normal_fill(b, s, prm.x, prm.y);
}

// fs_layerblend of this pass's layer, then `op.kind` (at most 3) more plain layers: consecutive
// LayerBlend passes the executor draws as one, reading and writing the chunk once for all of them.
@fragment
fn fs_layerbatch(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let d = doc_px(p);
    var s = layer_texel(d);
    s.a = s.a * mask_value(d);
    var b = blend_px(p, textureLoad(tex_a, p, 0), s);
    if (op.kind >= 1) { b = batch_layer(0, d, b, op.p0, op.p1, op.p2); }
    if (op.kind >= 2) { b = batch_layer(1, d, b, op.p3, op.q0, op.q1); }
    if (op.kind >= 3) { b = batch_layer(2, d, b, op.q2, op.q3, op.q4); }
    return b;
}

// fs_layerbatch for a run of Normal layers without text gamma, outside Lab documents.
@fragment
fn fs_layerbatch_normal(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let d = doc_px(p);
    var s = layer_texel(d);
    s.a = s.a * mask_value(d);
    var b = textureLoad(tex_a, p, 0);
    if (s.a > 0.0) { b = composite_normal_fill(b, s, op.opacity, op.fill); }
    if (op.kind >= 1) { b = batch_layer_normal(0, d, b, op.p0, op.p1, op.p2); }
    if (op.kind >= 2) { b = batch_layer_normal(1, d, b, op.p3, op.q0, op.q1); }
    if (op.kind >= 3) { b = batch_layer_normal(2, d, b, op.q2, op.q3, op.q4); }
    return b;
}

// composite_atop(base = A, src = B): blend as if the base were opaque, keep its alpha.
@fragment
fn fs_atop(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let base = textureLoad(tex_a, p, 0);
    if (base.a <= 0.0) { return base; }
    let s = textureLoad(tex_b, p, 0);
    if (op.mode == M_DISSOLVE) {
        return select(base, vec4(s.rgb, base.a), dissolve_noise(doc_px(p)) < s.a * op.opacity);
    }
    let r = composite_g(op.mode, vec4(base.rgb, 1.0), s, op.opacity, (op.flags & F_TEXT_GAMMA) != 0u);
    return vec4(r.rgb, base.a);
}

// Adjustment applied to A (transparent pixels untouched).
@fragment
fn fs_adjust(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let c = textureLoad(tex_a, p, 0);
    if (c.a <= 0.0) { return c; }
    adj_px = doc_px(p);
    return vec4(adjust(c.rgb), c.a);
}

// Adjustment that reads its neighbours: C3's line art (compose::adjust::line_art). The ring is
// sampled from A itself, clamped to this pass's chunk, so the ink follows the artwork below.
fn luma709(c: vec3<f32>) -> f32 { return 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b; }

fn zone_weights(tone: f32) -> vec3<f32> {
    let t = clamp(tone, 0.0, 1.0);
    return vec3(clamp((0.5 - t) * 2.0, 0.0, 1.0), clamp(1.0 - abs(t - 0.5) * 2.0, 0.0, 1.0), clamp((t - 0.5) * 2.0, 0.0, 1.0));
}

// The 色散 blur: the centre tap plus two steps either way along the blur axis, the weights C3's
// `webApplyChromaticAberration` uses (0.4 / 0.22 / 0.08).
fn tap5(centre: vec2<f32>, axis: vec2<f32>, channel: i32) -> f32 {
    let a = sample_near(centre + axis);
    let b = sample_near(centre - axis);
    let c = sample_near(centre + axis * 2.0);
    let d = sample_near(centre - axis * 2.0);
    let mid = select(select(sample_near(centre).g, sample_near(centre).b, channel == 2), sample_near(centre).r, channel == 0);
    let ca = select(select(a.g, a.b, channel == 2), a.r, channel == 0);
    let cb = select(select(b.g, b.b, channel == 2), b.r, channel == 0);
    let cc = select(select(c.g, c.b, channel == 2), c.r, channel == 0);
    let cd = select(select(d.g, d.b, channel == 2), d.r, channel == 0);
    return mid * 0.4 + ca * 0.22 + cb * 0.22 + cc * 0.08 + cd * 0.08;
}

fn smooth01(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge0 >= edge1) { return select(0.0, 1.0, x >= edge0); }
    let t = clamp((x - edge0) / (edge1 - edge0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// C3's `lineArtSampleWeight`: samples right next to the centre count less, and the reach fades out
// over a soft edge, so a line has a body and a soft end.
fn line_weight(d: f32, thickness: f32) -> f32 {
    let reach = max(thickness, 0.1);
    let soft = max(1.35, reach * 0.42);
    let radial = 1.0 - smooth01(reach, reach + soft, d);
    let fade = smooth01(0.12, max(0.45, reach * 0.28), d);
    return clamp(radial * fade, 0.0, 1.0);
}

// The artwork's own rect (doc space, `op.p3`), as chunk-local indices: reads outside the art clamp
// to its edge, as compose::adjust::line_art::sample does on the CPU. `chunk.size` is the part of
// the pool texture this pass actually renders: a partial refresh (damage rect) leaves the rest of
// a recycled chunk texture holding pixels from another chunk, so never read past `chunk.size`.
var<private> near_lo: vec2<i32>;
var<private> near_hi: vec2<i32>;

fn near_texture_edge() -> vec2<i32> {
    let dims = max(min(vec2<i32>(textureDimensions(tex_a)), chunk.size), vec2<i32>(0, 0));
    return max(dims - vec2<i32>(1, 1), vec2<i32>(0, 0));
}

fn texel_at(p: vec2<i32>) -> vec3<f32> {
    let edge = near_texture_edge();
    let lo = max(near_lo, vec2<i32>(0, 0));
    let hi = min(near_hi, edge);
    let q = clamp(p, lo, max(lo, hi));
    return textureLoad(tex_a, q, 0).rgb;
}

// Bilinear read of A, as compose::adjust::line_art::sample does on the CPU.
fn sample_near(p: vec2<f32>) -> vec3<f32> {
    let f = p - 0.5;
    let base = vec2<i32>(floor(f));
    let t = f - floor(f);
    let tl = texel_at(base);
    let tr = texel_at(base + vec2<i32>(1, 0));
    let bl = texel_at(base + vec2<i32>(0, 1));
    let br = texel_at(base + vec2<i32>(1, 1));
    let top = tl + (tr - tl) * t.x;
    let bot = bl + (br - bl) * t.x;
    return top + (bot - top) * t.y;
}

// 细节 (compose::adjust::details): luma reads clamped to the canvas rect (`near_lo`/`near_hi` are in
// local `tex_a` coordinates); transparent texels count as black (`a <= 1e-6`).
fn details_luma_at(p: vec2<i32>) -> f32 {
    let edge = near_texture_edge();
    let lo = max(near_lo, vec2<i32>(0, 0));
    let hi = min(near_hi, edge);
    let q = clamp(p, lo, max(lo, hi));
    let c = textureLoad(tex_a, q, 0);
    if (c.a <= 1e-6) { return 0.0; }
    return luma709(c.rgb);
}

// 3×3 binomial [1,2,1]/4 micro blur on luma (sum = 1.0).
fn details_micro_luma(center: vec2<i32>) -> f32 {
    let r0 = details_luma_at(center + vec2<i32>(-1, -1)) + 2.0 * details_luma_at(center + vec2<i32>(0, -1)) + details_luma_at(center + vec2<i32>(1, -1));
    let r1 = details_luma_at(center + vec2<i32>(-1, 0)) + 2.0 * details_luma_at(center + vec2<i32>(0, 0)) + details_luma_at(center + vec2<i32>(1, 0));
    let r2 = details_luma_at(center + vec2<i32>(-1, 1)) + 2.0 * details_luma_at(center + vec2<i32>(0, 1)) + details_luma_at(center + vec2<i32>(1, 1));
    return (r0 + 2.0 * r1 + r2) * 0.0625;
}

// Normalised 17-tap luma blur: same sample offsets as C3, weights ÷ 1.2 so the sum is 1.0.
fn details_luma_blur(center: vec2<i32>, radius: i32) -> f32 {
    let n = max(radius, 1);
    let f = max(i32(floor(f32(radius) * 1.5 + 0.5)), 1);
    var s = details_luma_at(center) * 0.2;
    s = s + (details_luma_at(center + vec2<i32>(n, 0)) + details_luma_at(center - vec2<i32>(n, 0))
        + details_luma_at(center + vec2<i32>(0, n)) + details_luma_at(center - vec2<i32>(0, n))) * 0.1;
    s = s + (details_luma_at(center + vec2<i32>(n, n)) + details_luma_at(center + vec2<i32>(n, -n))
        + details_luma_at(center + vec2<i32>(-n, n)) + details_luma_at(center + vec2<i32>(-n, -n))) * 0.065;
    s = s + (details_luma_at(center + vec2<i32>(f, 0)) + details_luma_at(center - vec2<i32>(f, 0))
        + details_luma_at(center + vec2<i32>(0, f)) + details_luma_at(center - vec2<i32>(0, f))) * 0.055;
    s = s + (details_luma_at(center + vec2<i32>(f, f)) + details_luma_at(center + vec2<i32>(f, -f))
        + details_luma_at(center + vec2<i32>(-f, f)) + details_luma_at(center + vec2<i32>(-f, -f))) * 0.03;
    return s * (1.0 / 1.2);
}

// 浮雕: height-normal lighting from the micro-blurred luma height; the light comes from the top
// (shining down the canvas, tilted towards the viewer). Flat surfaces are exactly 0.
fn details_emboss_lighting(h_left: f32, h_right: f32, h_top: f32, h_bottom: f32) -> f32 {
    let dx = (h_right - h_left) * 4.0;
    let dy = (h_bottom - h_top) * 4.0;
    let inv_len = 1.0 / sqrt(dx * dx + dy * dy + 1.0);
    let tilt = 0.8;
    let light_len = sqrt(tilt * tilt + 1.0);
    let dot = (dy * tilt + 1.0) * inv_len / light_len;
    return details_soft_coring(dot - 1.0 / light_len, 0.002);
}

fn details_soft_coring(d: f32, tau: f32) -> f32 {
    let ad = abs(d);
    if (ad <= tau) { return d * ad / (2.0 * tau); }
    return sign(d) * (ad - 0.5 * tau);
}

// Rebuild RGB from the adjusted luma with one gain `k`: hue and relative saturation are unchanged.
fn details_restore_color(base: vec3<f32>, base_luma: f32, target_luma: f32) -> vec3<f32> {
    let target_y = clamp(target_luma, 0.0, 1.0);
    if (base_luma <= 1e-4) {
        return clamp(base + vec3<f32>(target_y - base_luma), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    let max_c = max(base.r, max(base.g, base.b));
    var k_max = 1e6;
    if (max_c > 1e-6) { k_max = 1.0 / max_c; }
    let k = clamp(target_y / base_luma, 0.0, k_max);
    return base * k;
}

// Pointwise combination on luma, shared by inline `case 31` and field `case 32`. Parameters are
// already normalised to -1..1. `abs_pos` is the pixel centre relative to the canvas origin.
fn details_finish(base: vec3<f32>, micro_blur: f32, clarity_blur: f32, structure_blur: f32, emboss_light: f32,
    sharpness: f32, clarity: f32, dehaze: f32, structure: f32, center_amount: f32, emboss: f32,
    needs_micro: bool, needs_clarity: bool, needs_structure: bool, needs_emboss: bool,
    canvas_size: vec2<f32>, abs_pos: vec2<f32>) -> vec3<f32> {
    let base_luma = luma709(base);
    var sharp_delta = 0.0;
    if (needs_micro) {
        sharp_delta = clamp(sharpness * 0.55 * details_soft_coring(base_luma - micro_blur, 0.004), -0.15, 0.15);
    }
    var clarity_detail = 0.0;
    if (needs_clarity) { clarity_detail = base_luma - clarity_blur; }
    var structure_detail = 0.0;
    if (needs_structure) { structure_detail = base_luma - structure_blur; }
    let center = canvas_size * 0.5;
    let center_dist = length(abs_pos - center) / max(length(center), 1.0);
    let center_mask = 1.0 - smooth01(0.18, 1.0, center_dist);
    let center_strength = center_amount * (2.0 * center_mask - 1.0) * 0.9;
    let center_detail = clarity_detail * center_strength;
    let dehaze_lift = dehaze * (0.6 - base_luma) * 0.22;
    let luma_delta = clarity_detail * (clarity * 0.7 + dehaze * 0.18) + structure_detail * (structure * 0.95 + dehaze * 0.24);
    var emboss_lift = 0.0;
    if (needs_emboss) {
        emboss_lift = clamp(emboss * 0.55 * emboss_light, -0.15, 0.15);
    }
    let target_luma = clamp(base_luma + sharp_delta + luma_delta + center_detail + dehaze_lift + emboss_lift, 0.0, 1.0);
    return details_restore_color(base, base_luma, target_luma);
}

// Micro-blurred luma height at a neighbour coordinate clamped to the same canvas rect as the taps.
fn details_micro_clamped(center: vec2<i32>) -> f32 {
    let edge = near_texture_edge();
    let lo = max(near_lo, vec2<i32>(0, 0));
    let hi = min(near_hi, edge);
    let q = clamp(center, lo, max(lo, hi));
    return details_micro_luma(q);
}

// Inline fallback computing the three luma blurs and 浮雕 lighting from `tex_a` (caller sets
// `near_lo`/`near_hi`).
fn details_inline(base: vec3<f32>, q: vec2<i32>, sharpness: f32, clarity: f32, dehaze: f32, structure: f32, center_amount: f32,
    emboss: f32, canvas_size: vec2<f32>, abs_pos: vec2<f32>) -> vec3<f32> {
    let side = min(canvas_size.x, canvas_size.y);
    let clarity_r = max(i32(floor(side / 512.0 + 0.5)), 1);
    let structure_r = max(i32(floor(side / 160.0 + 0.5)), clarity_r + 2);
    let needs_micro = abs(sharpness) > 1e-6;
    let needs_clarity = abs(clarity) > 1e-6 || abs(dehaze) > 1e-6 || abs(center_amount) > 1e-6;
    let needs_structure = abs(structure) > 1e-6 || abs(dehaze) > 1e-6;
    let needs_emboss = abs(emboss) > 1e-6;
    var micro_blur = 0.0;
    if (needs_micro) { micro_blur = details_micro_luma(q); }
    var clarity_blur = 0.0;
    if (needs_clarity) { clarity_blur = details_luma_blur(q, clarity_r); }
    var structure_blur = 0.0;
    if (needs_structure) { structure_blur = details_luma_blur(q, structure_r); }
    var emboss_light = 0.0;
    if (needs_emboss) {
        let hl = details_micro_clamped(q + vec2<i32>(-1, 0));
        let hr = details_micro_clamped(q + vec2<i32>(1, 0));
        let ht = details_micro_clamped(q + vec2<i32>(0, -1));
        let hb = details_micro_clamped(q + vec2<i32>(0, 1));
        emboss_light = details_emboss_lighting(hl, hr, ht, hb);
    }
    return details_finish(base, micro_blur, clarity_blur, structure_blur, emboss_light, sharpness, clarity, dehaze, structure,
        center_amount, emboss, needs_micro, needs_clarity, needs_structure, needs_emboss, canvas_size, abs_pos);
}

// 细节's shared field stores parameter-independent luma blurs `(micro, clarity, structure)` in
// `.xyz` so slider changes never rebuild it; 浮雕 lighting is derived from micro's neighbours in
// the adjust pass. The pass can update a sub-rectangle of a larger persistent field texture:
// `op.p0` = source rect `[x0, y0, w, h]` in document pixels, `op.p1` = field origin `[x0, y0]` and
// canvas size `[w, h]`, `op.p3` = logical field size. Fragment coordinates are absolute in the
// field texture (the caller sets the viewport offset to the updated sub-rect).
@fragment
fn fs_details_field(in: VOut) -> @location(0) vec4<f32> {
    let frag = local(in.pos);
    let field_origin = vec2<i32>(i32(op.p1.x), i32(op.p1.y));
    let doc = field_origin + frag;
    let src_origin = vec2<i32>(i32(op.p0.x), i32(op.p0.y));
    let src_dims = vec2<i32>(max(i32(op.p0.z), 1), max(i32(op.p0.w), 1));
    let p = doc - src_origin;
    near_lo = vec2<i32>(0, 0);
    near_hi = src_dims - vec2<i32>(1, 1);
    let canvas_size = vec2<f32>(max(op.p1.z, 1.0), max(op.p1.w, 1.0));
    let side = min(canvas_size.x, canvas_size.y);
    let clarity_r = max(i32(floor(side / 512.0 + 0.5)), 1);
    let structure_r = max(i32(floor(side / 160.0 + 0.5)), clarity_r + 2);
    let micro_blur = details_micro_luma(p);
    let clarity_blur = details_luma_blur(p, clarity_r);
    let structure_blur = details_luma_blur(p, structure_r);
    return vec4<f32>(micro_blur, clarity_blur, structure_blur, 0.0);
}

@fragment
fn fs_adjust_near(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let src = textureLoad(tex_a, p, 0);
    if (src.a <= 0.0) { return src; }
    switch op.kind {
        case 28: {                                                          // Line art ring (no field)
            // p0 = intensity %, sharpness %, thickness px, shadows %; p1 = midtones %, highlights %,
            // line colour r, g; p2 = line colour b, blend (0 normal, 1 multiply, 2 screen, 3 overlay).
            let intensity = op.p0.x / 100.0;
            if (intensity <= 0.0) { return src; }
            let thickness = op.p0.z;
            near_lo = vec2<i32>(i32(op.p3.x), i32(op.p3.y)) - chunk.origin;
            near_hi = vec2<i32>(i32(op.p3.z) - 1, i32(op.p3.w) - 1) - chunk.origin;
            let c = src.rgb;
            let soft = max(1.35, thickness * 0.42);
            let outer = thickness + soft;
            // C3's `sampleRadius = 10`: the ring is capped like the CPU's (`line_art::radius`),
            // so a thickness above ~7 softens the weights without widening the read.
            let radius = min(i32(ceil(outer)), 10);
            let dp = vec2<f32>(f32(p.x) + 0.5, f32(p.y) + 0.5);
            var acc = 0.0;
            var wsum = 0.0;
            for (var oy = -radius; oy <= radius; oy = oy + 1) {
                for (var ox = -radius; ox <= radius; ox = ox + 1) {
                    if (ox == 0 && oy == 0) { continue; }
                    let d2 = f32(ox * ox + oy * oy);
                    if (d2 >= outer * outer) { continue; }
                    let d = sqrt(d2);
                    let wt = line_weight(d, thickness);
                    if (wt <= 0.0) { continue; }
                    let nb = sample_near(dp + vec2<f32>(f32(ox), f32(oy)));
                    let dl = abs(luma709(nb) - luma709(c));
                    let dc = length(nb - c);
                    acc = acc + max(min(dl * 2.4, 1.0), min(dc * 1.45, 1.0)) * wt;
                    wsum = wsum + wt;
                }
            }
            return line_art_ink(c, clamp(acc / max(wsum, 0.00001), 0.0, 1.0), src);
        }
        case 30: {                                                          // 色散 (compose::adjust::chromatic_aberration)
            // p0 = strength %, edge sharpen %, angle deg, corner boost; p1.x = dynamic blur %.
            let strength = clamp(op.p0.x, 0.0, 100.0);
            if (strength <= 1e-6) { return src; }
            near_lo = vec2<i32>(i32(op.p3.x), i32(op.p3.y)) - chunk.origin;
            near_hi = vec2<i32>(i32(op.p3.z) - 1, i32(op.p3.w) - 1) - chunk.origin;
            let edge_sharpen = clamp(op.p0.y, 0.0, 100.0) / 100.0;
            let angle_rad = op.p0.z * 3.14159265359 / 180.0;
            let corner_boost = clamp(op.p0.w, 0.0, 500.0) / 500.0;
            let dynamic_blur = clamp(op.p1.x, 0.0, 100.0) / 100.0;
            let canvas_size = vec2<f32>(max(op.p3.z - op.p3.x, 1.0), max(op.p3.w - op.p3.y, 1.0));
            let dp = vec2<f32>(f32(p.x) + 0.5, f32(p.y) + 0.5);
            let base = src.rgb;
            let center_luma = luma709(base);
            var edge_mask = 0.0;
            if (edge_sharpen > 1e-6) {
                let left = sample_near(dp - vec2<f32>(1.0, 0.0));
                let right = sample_near(dp + vec2<f32>(1.0, 0.0));
                let up = sample_near(dp - vec2<f32>(0.0, 1.0));
                let down = sample_near(dp + vec2<f32>(0.0, 1.0));
                let grad_x = abs(luma709(right) - luma709(left));
                let grad_y = abs(luma709(down) - luma709(up));
                edge_mask = clamp((grad_x + grad_y) * 1.75, 0.0, 1.0);
            }
            let abs_coord = vec2<f32>(f32(chunk.origin.x + p.x - i32(op.p3.x)) + 0.5, f32(chunk.origin.y + p.y - i32(op.p3.y)) + 0.5);
            let edge_distance = min(min(abs_coord.x, abs_coord.y), min(canvas_size.x - 1.0 - abs_coord.x, canvas_size.y - 1.0 - abs_coord.y));
            let edge_t = 1.0 - clamp(edge_distance / max(1.0, min(canvas_size.x, canvas_size.y) * 0.5), 0.0, 1.0);
            let edge_norm = smooth01(0.0, 1.0, edge_t);
            let highlight_mask = smooth01(0.55, 1.0, center_luma);
            let base_offset = max(0.25, (strength / 100.0) * 12.0);
            let offset_scale = 1.0 + edge_mask * edge_sharpen * 1.5 + edge_norm * corner_boost * 5.25;
            let offset = vec2<f32>(cos(angle_rad), sin(angle_rad)) * base_offset * offset_scale;
            let blur_radius = base_offset * dynamic_blur * (0.35 + highlight_mask * 1.85);
            let red_at = dp + round(offset);
            let blue_at = dp - round(offset);
            if (blur_radius <= 0.45) {
                return vec4<f32>(sample_near(red_at).r, base.g, sample_near(blue_at).b, src.a);
            }
            let blur_offset = round(vec2<f32>(cos(angle_rad), sin(angle_rad)) * blur_radius);
            let red_sample = tap5(red_at, blur_offset, 0);
            let green_tap = tap5(dp, blur_offset, 1);
            let green_weight = clamp(dynamic_blur * (0.15 + highlight_mask * 0.4), 0.0, 1.0);
            let blue_sample = tap5(blue_at, blur_offset, 2);
            return vec4<f32>(red_sample, mix(base.g, green_tap, green_weight), blue_sample, src.a);
        }
        case 31: {                                                          // 细节 inline (compose::adjust::details)
            // p0 = sharpness, clarity, dehaze, structure %; p1.x = center %, p1.y = emboss %; p3 = canvas rect.
            near_lo = vec2<i32>(i32(op.p3.x), i32(op.p3.y)) - chunk.origin;
            near_hi = vec2<i32>(i32(op.p3.z) - 1, i32(op.p3.w) - 1) - chunk.origin;
            let sharpness = clamp(op.p0.x, -100.0, 100.0) / 100.0;
            let clarity = clamp(op.p0.y, -100.0, 100.0) / 100.0;
            let dehaze = clamp(op.p0.z, -100.0, 100.0) / 100.0;
            let structure = clamp(op.p0.w, -100.0, 100.0) / 100.0;
            let center_amount = clamp(op.p1.x, -100.0, 100.0) / 100.0;
            let emboss = clamp(op.p1.y, -100.0, 100.0) / 100.0;
            let canvas_size = vec2<f32>(max(op.p3.z - op.p3.x, 1.0), max(op.p3.w - op.p3.y, 1.0));
            let abs_pos = vec2<f32>(f32(chunk.origin.x + p.x - i32(op.p3.x)) + 0.5, f32(chunk.origin.y + p.y - i32(op.p3.y)) + 0.5);
            return vec4<f32>(details_inline(src.rgb, p, sharpness, clarity, dehaze, structure, center_amount, emboss, canvas_size, abs_pos), src.a);
        }
        case 32: {                                                          // 细节 from luma-blur field
            // op.p0/p1.x/p1.y = params; op.p2 = canvas [x0, y0, w, h]; op.p3 = field rect [x0, y0, w, h].
            let sharpness = clamp(op.p0.x, -100.0, 100.0) / 100.0;
            let clarity = clamp(op.p0.y, -100.0, 100.0) / 100.0;
            let dehaze = clamp(op.p0.z, -100.0, 100.0) / 100.0;
            let structure = clamp(op.p0.w, -100.0, 100.0) / 100.0;
            let center_amount = clamp(op.p1.x, -100.0, 100.0) / 100.0;
            let emboss = clamp(op.p1.y, -100.0, 100.0) / 100.0;
            let canvas_size = vec2<f32>(max(op.p2.z, 1.0), max(op.p2.w, 1.0));
            let abs_pos = vec2<f32>(f32(doc_px(p).x) - op.p2.x + 0.5, f32(doc_px(p).y) - op.p2.y + 0.5);
            let f = doc_px(p) - vec2<i32>(i32(op.p3.x), i32(op.p3.y));
            let fdims = vec2<i32>(max(i32(op.p3.z), 1), max(i32(op.p3.w), 1));
            let needs_micro = abs(sharpness) > 1e-6;
            let needs_clarity = abs(clarity) > 1e-6 || abs(dehaze) > 1e-6 || abs(center_amount) > 1e-6;
            let needs_structure = abs(structure) > 1e-6 || abs(dehaze) > 1e-6;
            let needs_emboss = abs(emboss) > 1e-6;
            let out_of_field = f.x < 0 || f.y < 0 || f.x >= fdims.x || f.y >= fdims.y;
            if (out_of_field) {
                near_lo = vec2<i32>(i32(op.p2.x), i32(op.p2.y)) - chunk.origin;
                near_hi = vec2<i32>(i32(op.p2.x + op.p2.z) - 1, i32(op.p2.y + op.p2.w) - 1) - chunk.origin;
                return vec4<f32>(details_inline(src.rgb, p, sharpness, clarity, dehaze, structure, center_amount, emboss, canvas_size, abs_pos), src.a);
            }
            let b = textureLoad(field_tex, f, 0);
            var emboss_light = 0.0;
            if (needs_emboss) {
                let hi = fdims - vec2<i32>(1, 1);
                let fl = clamp(f + vec2<i32>(-1, 0), vec2<i32>(0, 0), hi);
                let fr = clamp(f + vec2<i32>(1, 0), vec2<i32>(0, 0), hi);
                let ft = clamp(f + vec2<i32>(0, -1), vec2<i32>(0, 0), hi);
                let fb = clamp(f + vec2<i32>(0, 1), vec2<i32>(0, 0), hi);
                let hl = textureLoad(field_tex, fl, 0).x;
                let hr = textureLoad(field_tex, fr, 0).x;
                let ht = textureLoad(field_tex, ft, 0).x;
                let hb = textureLoad(field_tex, fb, 0).x;
                emboss_light = details_emboss_lighting(hl, hr, ht, hb);
            }
            let rgb = details_finish(src.rgb, b.x, b.y, b.z, emboss_light, sharpness, clarity, dehaze, structure,
                center_amount, emboss, needs_micro, needs_clarity, needs_structure, needs_emboss, canvas_size, abs_pos);
            return vec4<f32>(rgb, src.a);
        }
        case 29: {                                                          // Line art from the field
            // (C3's c2LineArtFieldKernel + webApplyLineArtField): p3 = field rect in document
            // pixels, one pointwise read per pixel, so no ring and no chunk seam.
            let intensity = op.p0.x / 100.0;
            if (intensity <= 0.0) { return src; }
            let f = doc_px(p) - vec2<i32>(i32(op.p3.x), i32(op.p3.y));
            if (f.x < 0 || f.y < 0 || f.x >= i32(op.p3.z) || f.y >= i32(op.p3.w)) { return src; }
            return line_art_ink(src.rgb, clamp(textureLoad(field_tex, f, 0).r, 0.0, 1.0), src);
        }
        default: { return src; }
    }
}

// C3's `c2LineArtFieldKernel`: the edge field (`maxDiff`) of one region, computed once into a
// texture that `case 29` above then reads pointwise. This is the pass that makes line art live:
// the ring is hundreds of taps per pixel, which the CPU cannot afford inside a frame (about 0.5 s
// at the default thickness, measured), and a GPU renders it in a few milliseconds.
//
// `tex_a` is that region's composited artwork (the layers below the adjustment, already extended
// by the ring's reach). The taps clamp to it, as `line_art::field` clamps to its buffer.
// `op.p0.z` = thickness; `op.p0.w` = the ring's normalising weight sum (`line_art::ring`, passed in
// so the pass doesn't recompute it per pixel).
@fragment
fn fs_line_field(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let size = vec2<i32>(textureDimensions(tex_a));
    let c0 = textureLoad(tex_a, p, 0);
    if (c0.a <= 0.0) { return vec4(0.0); }
    let thickness = op.p0.z;
    let reach = max(thickness, 0.1);
    let soft = max(1.35, reach * 0.42);
    let outer = reach + soft;
    // C3's `sampleRadius = 10`, the same cap `line_art::radius` applies.
    let radius = min(i32(ceil(outer)), 10);
    let c = c0.rgb;
    let center_luma = luma709(c);
    let edge = size - vec2<i32>(1, 1);
    let outer_squared = outer * outer;
    var acc = 0.0;
    for (var oy = -radius; oy <= radius; oy = oy + 1) {
        for (var ox = -radius; ox <= radius; ox = ox + 1) {
            if (ox == 0 && oy == 0) { continue; }
            let d2 = f32(ox * ox + oy * oy);
            if (d2 >= outer_squared) { continue; }
            let wt = line_weight(sqrt(d2), thickness);
            if (wt <= 0.0) { continue; }
            let q = clamp(p + vec2<i32>(ox, oy), vec2<i32>(0, 0), max(vec2<i32>(0, 0), edge));
            let nb = textureLoad(tex_a, q, 0).rgb;
            let dl = abs(luma709(nb) - center_luma);
            let dc = length(nb - c);
            acc = acc + max(min(dl * 2.4, 1.0), min(dc * 1.45, 1.0)) * wt;
        }
    }
    return vec4(clamp(acc / max(op.p0.w, 0.00001), 0.0, 1.0), 0.0, 0.0, 0.0);
}

// Mix an adjusted result B back over the original A with blend mode, opacity and mask.
// Both ordinary and clipped adjustments use this pass, retaining the original alpha.
@fragment
fn fs_adjmix(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let b = textureLoad(tex_a, p, 0);
    let k = op.opacity * mask_value(doc_px(p));
    if (k <= 0.0) { return b; }
    let a = textureLoad(tex_b, p, 0);
    if (op.mode == M_DISSOLVE) {
        return select(b, vec4(a.rgb, b.a), dissolve_noise(doc_px(p)) < k);
    }
    // Fill below 100% in one of the special eight (compose::blend_back, psblend::blend_rgb_fill):
    // the result pulled toward the mode's neutral colour; Hard Mix (cb - f(1 - cs)) / (1 - f).
    let f = clamp(op.fill, 0.0, 1.0);
    let special = f < 1.0 && fill_is_special(op.mode);
    var cs = a.rgb;
    if (special) {
        var neutral = 0.0;
        if (op.mode == 5 || op.mode == 6) { neutral = 1.0; }
        if (op.mode == 16 || op.mode == 17) { neutral = 0.5; }
        cs = vec3(neutral) + (a.rgb - vec3(neutral)) * f;
    }
    var bl = blend_rgb(op.mode, b.rgb, cs);
    if (special && op.mode == 19) { bl = clamp((b.rgb - f * (vec3(1.0) - a.rgb)) / (1.0 - f), vec3(0.0), vec3(1.0)); }
    // Keep bounded adjustment results exact at full coverage over HDR backdrops.
    return vec4(b.rgb * (1.0 - k) + bl * k, b.a);
}

// Pass-through group coverage mixes premultiplied colour, then returns straight alpha.
@fragment
fn fs_lerp(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let a = textureLoad(tex_a, p, 0);
    let b = textureLoad(tex_b, p, 0);
    if ((op.flags & F_QUANT) != 0u) {
        return floor(a * op.p0.x + 0.5) / op.p0.x;
    }
    if ((op.flags & F_CHANNELS) != 0u) {
        return a + (b - a) * op.p0;
    }
    if ((op.flags & F_ADD_DIFF) != 0u) {
        // compose: pass-through group + (with clipped − without), premultiplied.
        let c = textureLoad(tex_c, p, 0);
        var pm = vec4(a.rgb * a.a, a.a) + vec4(b.rgb * b.a, b.a) - vec4(c.rgb * c.a, c.a);
        let al = clamp(pm.a, 0.0, 1.0);
        if (al <= 0.0) { return vec4(0.0); }
        return vec4(clamp(pm.rgb / al, vec3(0.0), vec3(1.0)), al);
    }
    if ((op.flags & F_BLEND_IF) != 0u) {
        // compose::apply_blend_if: "This Layer" is C (the layer's own content with its masks, or an
        // adjustment's result before Opacity, #9542), B when p4.y is set; "Underlying Layer" is A.
        var this_px = b;
        if (op.p4.y < 0.5) {
            this_px = textureLoad(tex_c, p, 0);
        }
        let k = blend_if_weight(this_px, a);
        if (k >= 1.0) {
            return b;
        }
        let alpha = a.a + (b.a - a.a) * k;
        if (alpha <= 0.0) { return vec4(0.0); }
        return vec4(clamp((a.rgb * a.a + (b.rgb * b.a - a.rgb * a.a) * k) / alpha, vec3(0.0), vec3(1.0)), alpha);
    }
    let k = op.opacity * mask_value(doc_px(p));
    let wa = a.a * (1.0 - k);
    let wb = b.a * k;
    let alpha = wa + wb;
    if (alpha <= 0.0) { return vec4(0.0); }
    return vec4((a.rgb * wa + b.rgb * wb) / alpha, alpha);
}

// ---- Blend If (photocraft_doc::BlendRange, compose::blend_if_weight) ---------------------------

// 0 at or below `lo`, 1 at or above `hi`; a hard step at `lo` when unsplit.
fn bi_ramp(lo: f32, hi: f32, x: f32) -> f32 {
    if (hi <= lo) {
        return select(0.0, 1.0, x >= lo);
    }
    return clamp((x - lo) / (hi - lo), 0.0, 1.0);
}

// How much of value `v` (0..255) shows through range `e` (0 = Gray, then the channels) on side
// `s` (0 = this layer, 1 = underlying). The ranges are packed by `plan::blend_if_params`.
fn bi_weight(e: u32, s: u32, v: f32) -> f32 {
    var f = array<vec4<f32>, 4>(op.p0, op.p1, op.p2, op.p3);
    let i = (e * 2u + s) * 2u;
    let black = f[i / 4u][i % 4u];
    let white = f[(i + 1u) / 4u][(i + 1u) % 4u];
    let b_lo = floor(black / 256.0);
    let b_hi = black - b_lo * 256.0;
    let w_lo = floor(white / 256.0);
    let w_hi = white - w_lo * 256.0;
    return bi_ramp(b_lo, b_hi, v) * bi_ramp(255.0 - w_hi, 255.0 - w_lo, 255.0 - v);
}

// The product of every range over the layer's own colour and the colour beneath it (a side
// without content, alpha 0, doesn't count). `p4.x` marks a one-channel document.
fn blend_if_weight(this_px: vec4<f32>, under: vec4<f32>) -> f32 {
    var k = 1.0;
    for (var s = 0u; s < 2u; s = s + 1u) {
        let px = select(this_px, under, s == 1u);
        if (px.a <= 0.0) {
            continue;
        }
        // compose::blend_if_level: a value on a level's 16-bit step (Photoshop's 0..32768,
        // round(c × 32768 / 255)) is that level, as Photoshop compares Blend If (#9521); every
        // 8-bit level is on its own step, a few millionths of GPU drift included.
        let x = clamp(px.rgb, vec3(0.0), vec3(1.0));
        let raw = x * 255.0;
        let level = round(raw);
        let v = select(raw, level, round(x * 32768.0) == round(level * 32768.0 / 255.0));
        if (op.p4.x > 0.5) {
            k = k * bi_weight(0u, s, v.r) * bi_weight(1u, s, v.r);
        } else {
            // compose::blend_if_gray: (30 R + 59 G + 11 B) / 100, rounded half down on whole levels.
            let sum = 30.0 * v.r + 59.0 * v.g + 11.0 * v.b;
            let gray = select(sum / 100.0, floor((sum + 49.0) / 100.0), all(v == round(v)));
            k = k * bi_weight(0u, s, gray) * bi_weight(1u, s, v.r) * bi_weight(2u, s, v.g) * bi_weight(3u, s, v.b);
        }
        if (k <= 0.0) {
            return 0.0;
        }
    }
    return k;
}

// ---- layer effects (compose::effects::composite_with_effects) -------------------------------

const INSIDE_EPS: f32 = 0.5 / 255.0;

// Effect map value at document pixel `d` (`outside` beyond the map's region, like
// `FxMaps::crop`).
fn map_value(d: vec2<i32>, outside: f32) -> f32 {
    let q = d - op.map_origin;
    if (inside(q, op.map_size)) {
        return textureLoad(map_tex, q, 0).r;
    }
    return outside;
}

fn wrap(i: i32, n: i32) -> i32 {
    return ((i % n) + n) % n;
}

// One bilinear, wrapping, premultiplied tap at tile coordinates (u, v) (Tile::sample_premul).
fn pattern_tap(u0: f32, v0: f32) -> vec4<f32> {
    let u = u0 - 0.5;
    let v = v0 - 0.5;
    let x0 = floor(u);
    let y0 = floor(v);
    let fx = u - x0;
    let fy = v - y0;
    let tw = i32(op.p4.y);
    let th = i32(op.p4.z);
    let ix = i32(x0);
    let iy = i32(y0);
    var acc = vec4(0.0);
    let wy = array<f32, 2>(1.0 - fy, fy);
    let wx = array<f32, 2>(1.0 - fx, fx);
    for (var j = 0; j < 2; j++) {
        if (wy[j] == 0.0) { continue; }
        for (var i = 0; i < 2; i++) {
            if (wx[i] == 0.0) { continue; }
            acc += textureLoad(pat_tex, vec2(wrap(ix + i, tw), wrap(iy + j, th)), 0) * (wx[i] * wy[j]);
        }
    }
    return acc;
}

// compose::pattern::Tile::sample_area through Placement::map. p3 = (origin, cos, sin),
// p4 = (1 / scale, tile w, tile h); `pat_tex` holds premultiplied RGBA. Below 100 % a pixel
// averages n x n taps over its footprint (n = ceil(1 / scale), at most 8), like the CPU.
fn pattern_sample(d: vec2<i32>) -> vec4<f32> {
    var n = 1;
    if (op.p4.x > 1.0) { n = i32(min(ceil(op.p4.x), 8.0)); }
    let c = op.p3.z;
    let s = op.p3.w;
    var acc = vec4(0.0);
    for (var j = 0; j < n; j++) {
        for (var i = 0; i < n; i++) {
            let ox = (f32(i) + 0.5) / f32(n) - 0.5;
            let oy = (f32(j) + 0.5) / f32(n) - 0.5;
            let dx = f32(d.x) + 0.5 + ox - op.p3.x;
            let dy = f32(d.y) + 0.5 + oy - op.p3.y;
            acc += pattern_tap((dx * c - dy * s) * op.p4.x, (dx * s + dy * c) * op.p4.x);
        }
    }
    acc = acc / f32(n * n);
    if (acc.a <= 0.0) { return vec4(0.0); }
    return vec4(acc.rgb / acc.a, min(acc.a, 1.0));
}

// Effect paint colour at `d`: p2.z = 0 solid (`color`), 1 gradient (stops in `lut_tex`),
// 2 pattern (4, a glow's gradient, is resolved in `fs_fxpaint`).
fn fx_color(d: vec2<i32>) -> vec4<f32> {
    let kind = i32(op.p2.z);
    if (kind == 1) {
        let t = gradient_t(d);
        return vec4(lut(0, t), lut(1, t), lut(2, t), lut(3, t));
    }
    if (kind == 2) {
        return pattern_sample(d);
    }
    return op.color;
}

// effects::paint: blend an effect's colour `s` (alpha = colour alpha × coverage × opacity) into
// `dst` at document pixel `d`. Dissolve takes the effect fully or not at all (effects::dissolves_in).
fn fx_composite(d: vec2<i32>, dst: vec4<f32>, s: vec4<f32>) -> vec4<f32> {
    if (op.mode == M_DISSOLVE) {
        if (dissolve_noise(d) < s.a) { return composite(M_NORMAL, dst, vec4(s.rgb, 1.0), 1.0); }
        return dst;
    }
    return composite(op.mode, dst, s, 1.0);
}

// Effect chain steps (`kind`): 0 A at `opacity` × alpha; 1 an opaque copy of A (a clipping base
// for clipped layers' effects); 2 A's colour with alpha `opacity` inside B's shape (the layer
// before its interior effects); 3 A with its alpha × B's alpha (the shape's own alpha); 4 the
// vector stroke C over A, relative to the shape B, at `opacity`; 5 A's colour with alpha
// `opacity` × A's alpha relative to B's (the layer within a filled shape's outline); 6 the
// outside-stroke coverage seed (0, A's alpha); 7 A with alpha joined with the effect shape (map).
@fragment
fn fs_fxinit(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let c = textureLoad(tex_a, p, 0);
    switch op.kind {
        case 1: { return vec4(c.rgb, 1.0); }
        case 2: { return vec4(c.rgb, select(0.0, op.opacity, c.a > INSIDE_EPS)); }
        case 3: { return vec4(c.rgb, c.a * min(textureLoad(tex_b, p, 0).a, 1.0)); }
        case 4: {
            let a = textureLoad(tex_b, p, 0).a;
            let s = textureLoad(tex_c, p, 0);
            if (s.a <= 0.0 || a <= INSIDE_EPS) { return c; }
            return fx_composite(doc_px(p), c, vec4(s.rgb, op.opacity * min(s.a / a, 1.0)));
        }
        case 5: {
            let a = textureLoad(tex_b, p, 0).a;
            if (a <= INSIDE_EPS) { return vec4(c.rgb, 0.0); }
            return vec4(c.rgb, op.opacity * min(c.a / a, 1.0));
        }
        case 6: { return vec4(0.0, c.a, 0.0, 0.0); }
        case 7: { return vec4(c.rgb, max(c.a, map_value(doc_px(p), 0.0))); }
        default: { return vec4(c.rgb, c.a * op.opacity); }
    }
}

// effects::outline_share: an outside stroke's share of an edge pixel the outline covers `cov` of,
// beneath a layer of alpha `l` (disjoint areas).
fn outline_share(cov: f32, l: f32) -> f32 {
    let outside = max(1.0 - clamp(cov, 0.0, 1.0), 0.0);
    if (outside <= 1e-6) { return 0.0; }
    let rest = 1.0 - clamp(l, 0.0, 1.0);
    if (rest <= 1e-6) { return 1.0; }
    return min(outside / rest, 1.0);
}

// effects::paint: composite `colour × coverage × opacity` into A. B is the layer (its alpha `a`
// is the effect shape). Coverage `kind`: 0 the effect map, 1 full; then F_KNOCKOUT m × (1 − a k)
// (k = `p4.w`),
// F_GATE inside ? m : 0, F_REL inside ? min(m / a, 1) : 0, F_STROKE_OUT inside ? (vector ? 0 : 1)
// : m.
@fragment
fn fs_fxpaint(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let d = doc_px(p);
    let dst = textureLoad(tex_a, p, 0);
    let a = textureLoad(tex_b, p, 0).a;
    let inside_shape = a > INSIDE_EPS;
    var m = 1.0;
    if (op.kind == 0) { m = map_value(d, op.p2.w); }
    if ((op.flags & F_KNOCKOUT) != 0u) { m = m * (1.0 - a * op.p4.w); }
    if ((op.flags & F_GATE) != 0u && !inside_shape) { m = 0.0; }
    if ((op.flags & F_REL) != 0u) {
        if (inside_shape) { m = min(m / a, 1.0); } else { m = 0.0; }
    }
    if ((op.flags & F_STROKE_OUT) != 0u && inside_shape) {
        m = select(1.0, 0.0, (op.flags & F_VECTOR) != 0u);
    }
    if (i32(op.p2.z) == 4) {
        // effects::paint_glow: the gradient at 1 - strength, opaque from strength 1 / gain (p0.x).
        let k = min(m * op.p0.x, 1.0) * op.opacity;
        if (k <= 0.0) { return dst; }
        let t = 1.0 - clamp(m, 0.0, 1.0);
        return fx_composite(d, dst, vec4(lut(0, t), lut(1, t), lut(2, t), lut(3, t) * k));
    }
    let k = m * op.opacity;
    if (k <= 0.0) { return dst; }
    let c = fx_color(d);
    return fx_composite(d, dst, vec4(c.rgb, c.a * k));
}

// Outside strokes (A = the exterior result before them, B = the layer, C = coverage so far in
// `.r` and, along a filled shape's outline (F_OUTLINE), the layer's alpha in `.g`, D
// (`layer_tex`) = accumulated premultiplied colour). Each stroke takes its band × opacity not yet
// covered above it; `kind` 0 accumulates that share of the stroke blended over A at full
// coverage, `kind` 1 the coverage.
@fragment
fn fs_fxstroke(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let d = doc_px(p);
    let a = textureLoad(tex_b, p, 0).a;
    let outline = (op.flags & F_OUTLINE) != 0u;
    let first = (op.flags & F_FIRST) != 0u;
    var cover = 0.0;
    var lay_a = 0.0;
    let vector = (op.flags & F_VECTOR) != 0u;
    if (!first || outline || !vector) {
        let cv = textureLoad(tex_c, p, 0);
        cover = cv.r;
        lay_a = cv.g;
    }
    var k = map_value(d, 0.0);
    if (outline) {
        k = k * outline_share(a, lay_a);
    } else if (a > INSIDE_EPS) {
        // Pixel layers: the stroke shows beneath only through the part the shape leaves
        // (`effects.rs`): (1 - a) / (1 - layer alpha), none beneath a fully covered pixel.
        if (vector) {
            k = 0.0;
        } else {
            k = k * outline_share(a, lay_a);
        }
    }
    var cov = k * op.opacity;
    if (op.mode == M_DISSOLVE) {
        // effects.rs: a Dissolve stroke covers each pixel fully or not at all.
        cov = select(0.0, 1.0, cov > 0.0 && dissolve_noise(d) < cov);
    }
    let share = cov * (1.0 - cover);
    if (op.kind == 1) { return vec4(cover + share, lay_a, 0.0, 0.0); }
    var acc = vec4(0.0);
    if (!first) { acc = textureLoad(layer_tex, p, 0); }
    if (share > 0.0) {
        let base = textureLoad(tex_a, p, 0);
        var bl = base;
        if (i32(op.p2.z) != 3) {
            let c = fx_color(d);
            bl = composite(op.mode, base, vec4(c.rgb, c.a), 1.0);
        }
        acc += share * vec4(bl.rgb * bl.a, bl.a);
    }
    return acc;
}

// Resolve outside strokes: A = exterior result, B = accumulated colour, C = coverage.
@fragment
fn fs_fxstrokeend(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let w = textureLoad(tex_a, p, 0);
    let cover = textureLoad(tex_c, p, 0).r;
    if (cover <= 0.0) { return w; }
    let acc = textureLoad(tex_b, p, 0);
    let k = 1.0 - min(cover, 1.0);
    let alpha = w.a * k + acc.a;
    if (alpha <= 0.0) { return w; }
    return vec4((w.rgb * w.a * k + acc.rgb) / alpha, min(alpha, 1.0));
}

fn mix_premul(a: vec4<f32>, b: vec4<f32>, k: f32) -> vec4<f32> {
    let alpha = a.a + (b.a - a.a) * k;
    if (alpha <= 0.0) { return vec4(0.0); }
    return vec4((a.rgb * a.a + (b.rgb * b.a - a.rgb * a.a) * k) / alpha, alpha);
}

// The layer with its interior effects (B) over the exterior result (A) in the layer's mode, then
// layer opacity against the backdrop C. F_ATOP: C is a clipping base: effects were painted over
// it as if opaque and the base keeps its alpha.
@fragment
fn fs_fxmerge(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    var w = textureLoad(tex_a, p, 0);
    var l = textureLoad(tex_b, p, 0);
    let c = textureLoad(tex_c, p, 0);
    if ((op.flags & F_LAYER_SHAPE) != 0u) {
        // fs_fxinit INIT_INSIDE then INIT_ALPHA, on the shape in B.
        l = vec4(l.rgb, select(0.0, op.p0.x, l.a > INSIDE_EPS) * min(l.a, 1.0));
    }
    if (l.a > 0.0 && (op.flags & F_NO_LAYER) == 0u) { w = composite_g(op.mode, w, l, 1.0, (op.flags & F_TEXT_GAMMA) != 0u); }
    let atop = (op.flags & F_ATOP) != 0u;
    var before = c;
    if (atop) { before = vec4(c.rgb, 1.0); }
    var o: vec4<f32>;
    if (op.mode == M_DISSOLVE) {
        // Match the CPU effects compositor: opacity gates the completed stack, not
        // its individual colours or alpha. Use document coordinates across chunks.
        o = select(before, w, dissolve_noise(doc_px(p)) < op.opacity);
    } else {
        o = mix_premul(before, w, op.opacity);
    }
    if (atop) {
        if (c.a > 0.0) { return vec4(o.rgb, c.a); }
        return c;
    }
    return o;
}

// The cached stack above a boundary (`suffix.rs`) applied to its backdrop A. That stack is
// affine in the premultiplied backdrop x: with F0, F1 and F2 (B, C, layer_tex) the stack rendered
// over transparent, opaque black and opaque white, it gives F0 + (F1 - F0) x.a + (F2 - F1) x.rgb.
@fragment
fn fs_suffix(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let x = textureLoad(tex_a, p, 0);
    let f0 = textureLoad(tex_b, p, 0);
    let f1 = textureLoad(tex_c, p, 0);
    let f2 = textureLoad(layer_tex, p, 0);
    let c0 = f0.rgb * f0.a;
    let c1 = f1.rgb * f1.a;
    let c2 = f2.rgb * f2.a;
    let a = f0.a + (f1.a - f0.a) * x.a;
    if (a <= 0.0) { return vec4(0.0); }
    return vec4((c0 + (c1 - c0) * x.a + (c2 - c1) * (x.rgb * x.a)) / a, a);
}

// ---- effect maps (compose::effects::build_maps) ----------------------------------------------
//
// Targets cover the effect region (`chunk` = region origin and size); reads outside it return 0,
// like `Map::get`. Each kernel mirrors one step of the CPU map builders. The shape and its
// distance fields come from the CPU (`compose::layer_shape`, `compose::effects::distance_field`).

fn ra(p: vec2<i32>) -> f32 {
    if (inside(p, chunk.size)) { return textureLoad(tex_a, p, 0).r; }
    return 0.0;
}
fn mout(v: f32) -> vec4<f32> { return vec4(v, 0.0, 0.0, 1.0); }

// Map::shifted by whole pixels: p0 = (dx, dy, outside, invert (1 - a before shifting)).
@fragment
fn fs_mshift(in: VOut) -> @location(0) vec4<f32> {
    let s = local(in.pos) - vec2<i32>(i32(op.p0.x), i32(op.p0.y));
    if (!inside(s, chunk.size)) { return mout(op.p0.z); }
    var v = textureLoad(tex_a, s, 0).r;
    if (op.p0.w > 0.5) { v = 1.0 - v; }
    return mout(v);
}

// effects::dilate: inside (distance < 0) min(A + r, 1), else max(A, clamp(r + 0.5 - dist_outside));
// B = distances, p0.x = r.
@fragment
fn fs_mdilate(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let a = textureLoad(tex_a, p, 0).r;
    let d = textureLoad(tex_b, p, 0).r;
    if (d < 0.0) { return mout(min(a + op.p0.x, 1.0)); }
    return mout(max(a, clamp(op.p0.x + 0.5 - d, 0.0, 1.0)));
}

// effects::blur, one separable pass: p0 = (vertical, radius); weights in LUT row 0; zero outside
// the region.
@fragment
fn fs_mblur(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let r = i32(op.p0.y);
    var step = vec2(1, 0);
    var n = chunk.size.x;
    var c = p.x;
    if (op.p0.x > 0.5) {
        step = vec2(0, 1);
        n = chunk.size.y;
        c = p.y;
    }
    var acc = 0.0;
    for (var k = 0; k <= 2 * r; k++) {
        let i = c + k - r;
        if (i >= 0 && i < n) {
            acc += textureLoad(tex_a, p + step * (k - r), 0).r * textureLoad(lut_tex, vec2(k, 0), 0).r;
        }
    }
    return mout(acc);
}

// Precise glow from a distance map (`effects::glow_map`): p0 = (solid, soft). Coverage is 0.5 at
// the edge falling to 0 at `size + 1` px centre to centre (the field is 0.5 px short of that),
// solid within the spread / choke.
@fragment
fn fs_mglow(in: VOut) -> @location(0) vec4<f32> {
    let d = textureLoad(tex_a, local(in.pos), 0).r + 0.5;
    var m = 0.5 * clamp(1.0 - (d - op.p0.x) / op.p0.y, 0.0, 1.0);
    if (d <= op.p0.x) { m = 1.0; }
    return mout(m);
}

// Last step of a coverage map: p0 = (|A - B| (satin), 1 - v (1: before the contour, 2: after it,
// as a centre-source inner glow), contour (LUT row 0), × shape (`layer_tex`)).
@fragment
fn fs_mfinish(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    var v = textureLoad(tex_a, p, 0).r;
    if (op.p0.x > 0.5) { v = abs(v - textureLoad(tex_b, p, 0).r); }
    if (op.p0.y > 0.5 && op.p0.y < 1.5) { v = 1.0 - v; }
    if (op.p0.z > 0.5) { v = lut(0, v); }
    if (op.p0.y > 1.5) { v = 1.0 - v; }
    if (op.p0.w > 0.5) { v = v * textureLoad(layer_tex, p, 0).r; }
    return mout(v);
}

// Chiselled bevel height from A = dist_inside, B = dist_outside (`effects::bevel_chisel_h`):
// p0 = (paint (0 outer, 1 both / emboss, 2 inner), size, Chisel Soft).
@fragment
fn fs_mbevelh(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let din = textureLoad(tex_a, p, 0).r;
    let dout = textureLoad(tex_b, p, 0).r;
    let size = op.p0.y;
    var h: f32;
    // The ramp spans size + 1 px, from half a pixel beyond the edge (`effects::bevel_chisel_h`).
    let ramp = size + 1.0;
    let soft = op.p0.z > 0.5;
    switch i32(op.p0.x) {
        case 0: {
            if (soft) {
                h = select((size + 2.0) / ramp, 1.0 - clamp((dout + 0.5) / ramp, 0.0, 1.0), dout > 0.0);
            } else {
                let top = (size + 2.0) / ramp;
                h = select(top, clamp((size + 1.5 - dout) / ramp, 0.0, top), dout > 0.0);
            }
        }
        case 1: {
            let half = size / 2.0 + 0.5;
            if (din > 0.0) {
                h = 0.5 + 0.5 * clamp(din / half, 0.0, 1.0);
            } else {
                h = 0.5 - 0.5 * clamp(dout / half, 0.0, 1.0);
            }
        }
        default: {
            if (soft) {
                h = select(0.0, clamp((din + 1.5) / ramp, 0.0, (size + 2.0) / ramp), din > 0.0);
            } else {
                h = select(0.0, clamp((din + 0.5) / ramp, 0.0, 1.0), din > 0.0);
            }
        }
    }
    return mout(h);
}

// Bevel shading of the blurred height map A over shape S (`layer_tex`): p0 = light vector,
// sin(altitude); p1 = (depth, outer, shadow (else highlight), contour (LUT row 0)).
@fragment
fn fs_mbevelshade(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let s = textureLoad(layer_tex, p, 0).r;
    // effects::bevel_maps' on_bevel: the height above BEVEL_H_EPS (emboss styles: or a
    // 4-neighbour's).
    var hmax = ra(p);
    // p3.x: an outer chisel bevel, which also reaches one pixel past its ramp.
    if (op.p1.y > 1.5 || op.p3.x > 0.5) {
        hmax = max(max(hmax, max(ra(p + vec2(1, 0)), ra(p - vec2(1, 0)))), max(ra(p + vec2(0, 1)), ra(p - vec2(0, 1))));
    }
    let outside = select(0.0, 1.0, s < 1.0 - INSIDE_EPS && hmax > 1e-5);
    // p1.y: 0 inside (× alpha), 1 under the edge and outside (outer bevel), 2 / 3 emboss / pillow
    // emboss (inside where the shape is, plus the outside half, flipped for pillow, × 1 − alpha).
    if (op.p1.y < 0.5) { return mout(bevel_part(p, op.p1.x, s)); }
    if (op.p1.y < 1.5) { return mout(bevel_part(p, op.p1.x, outside)); }
    var inner = 0.0;
    if (s > INSIDE_EPS) { inner = bevel_part(p, op.p1.x, s); }
    let od = select(op.p1.x, -op.p1.x, op.p1.y > 2.5);
    return mout(inner + bevel_part(p, od, outside) * (1.0 - min(s, 1.0)));
}

// One bevel shading value (`bevel_maps`' shade_into): highlight (p1.z = 0) or shadow amount for
// height-gradient scale `depth`, times `region`, with the shading through the gloss contour.
fn bevel_part(p: vec2<i32>, depth: f32, region: f32) -> f32 {
    let gx = (ra(p + vec2(1, 0)) - ra(p - vec2(1, 0))) * 0.5 * depth;
    let gy = (ra(p + vec2(0, 1)) - ra(p - vec2(0, 1))) * 0.5 * depth;
    let n = vec3(-gx, -gy, 1.0);
    let len = sqrt(n.x * n.x + n.y * n.y + 1.0);
    let shade = (n.x * op.p0.x + n.y * op.p0.y + n.z * op.p0.z) / len;
    let se = op.p0.w;
    var k = shade - se;
    // effects::bevel_maps: the gloss contour maps the shading, a flat face's as the neutral (#7360).
    if (op.p1.w > 0.5) { k = lut(0, shade) - lut(0, se); }
    var v = 0.0;
    if (op.p1.z > 0.5) {
        if (k <= 0.0) { v = clamp(-k / max(se, 1e-3), 0.0, 1.0) * region; }
    } else if (k > 0.0) {
        v = clamp(k / max(1.0 - se, 1e-3), 0.0, 1.0) * region;
    }
    return v;
}

// Bevel texture (`effects::bevel_height`): A + k × luminance of the pattern (× its alpha; 1 −
// that when inverted); p0 = (k, invert), placement in p3 / p4 as for pattern paints.
@fragment
fn fs_mbeveltex(in: VOut) -> @location(0) vec4<f32> {
    let p = local(in.pos);
    let c = pattern_sample(doc_px(p));
    var l = (0.299 * c.r + 0.587 * c.g + 0.114 * c.b) * c.a;
    if (op.p0.y > 0.5) { l = 1.0 - l; }
    return mout(textureLoad(tex_a, p, 0).r + op.p0.x * l);
}

// Stroke band from a distance map: clamp(width + 0.5 - d), p0.x = width.
@fragment
fn fs_mstroke(in: VOut) -> @location(0) vec4<f32> {
    let d = textureLoad(tex_a, local(in.pos), 0).r;
    return mout(clamp(op.p0.x + 0.5 - d, 0.0, 1.0));
}
