//! Draw a live stroke page over the already composited document, for the one case where a layer
//! override is exact: the stroke's layer is the topmost visible layer, Normal, opacity 1, fill 1,
//! no mask, no clipping, no effects. The caller checks that and otherwise keeps the CPU preview.
//!
//! The display pass is over the final pixels, so a straight `source-over` of the stroke's colour
//! and alpha is the same as compositing the stroke into the layer first. The output is
//! premultiplied and blended `(one, one − src alpha)`; `@builtin(position)` is the display tile's
//! pixel, `u.display` moves it into document space, `u.tile` is the page tile's document origin.

struct U {
    // Page tile origin x, y, tile width, tile height.
    tile: vec4<f32>,
    // Display tile origin in the document, opacity, colour alpha, reserved.
    display: vec4<f32>,
    // The stroke's ceiling and reserved values.
    extra: vec4<f32>,
};

@group(0) @binding(0) var cov_tex: texture_2d<f32>;
@group(0) @binding(1) var paint_tex: texture_2d<f32>;
@group(0) @binding(2) var<uniform> u: U;

struct VOut {
    @builtin(position) pos: vec4<f32>,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> VOut {
    var corners = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var out: VOut;
    out.pos = vec4<f32>(corners[vi], 0.0, 1.0);
    return out;
}

@fragment
fn fs(input: VOut) -> @location(0) vec4<f32> {
    let doc = input.pos.xy + u.display.xy;
    let local = doc - u.tile.xy;
    let t = vec2<i32>(local);
    let size = vec2<i32>(u.tile.zw);
    if (t.x < 0 || t.y < 0 || t.x >= size.x || t.y >= size.y) {
        discard;
    }
    let cov = textureLoad(cov_tex, t, 0).r;
    let paint = textureLoad(paint_tex, t, 0).rgb;
    let k = min(clamp(cov, 0.0, 1.0), u.display.z);
    let sa = clamp(k * u.display.w, 0.0, 1.0);
    if (sa <= 0.0) {
        discard;
    }
    let src = paint / max(cov, 1e-6);
    return vec4<f32>(src * sa, sa);
}
