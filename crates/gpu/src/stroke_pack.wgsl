//! Pack a page tile's stroke lanes into one texture the CPU reads back in a single copy.
//!
//! A tile keeps coverage and paint in two `Rgba16Float` textures, eight bytes per pixel each, but
//! the commit only needs coverage and paint's rgb: sixteen bytes per pixel, half of them padding.
//! Reading both textures as they are moves twice the bytes over the bus for nothing; this pass
//! writes `(paint.rgb, coverage)` per pixel, which the readback copies as eight bytes, or coverage
//! alone (two bytes) for a single-colour stroke.
//!
//! `@builtin(position)` is the pack target's pixel, `u.pack` moves it into document space and
//! `u.tile` is the page tile's document origin, as in the overlay pass.

struct U {
    // Page tile origin x, y, tile width, tile height.
    tile: vec4<f32>,
    // Pack target origin in the document, reserved.
    pack: vec4<f32>,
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

fn tile_pixel(pos: vec2<f32>) -> vec2<i32> {
    let doc = pos + u.pack.xy;
    let local = doc - u.tile.xy;
    return vec2<i32>(floor(local));
}

@fragment
fn fs_cover(input: VOut) -> @location(0) f32 {
    let t = tile_pixel(input.pos.xy);
    let size = vec2<i32>(u.tile.zw);
    if (t.x < 0 || t.y < 0 || t.x >= size.x || t.y >= size.y) {
        return 0.0;
    }
    return textureLoad(cov_tex, t, 0).r;
}

@fragment
fn fs_lanes(input: VOut) -> @location(0) vec4<f32> {
    let t = tile_pixel(input.pos.xy);
    let size = vec2<i32>(u.tile.zw);
    if (t.x < 0 || t.y < 0 || t.x >= size.x || t.y >= size.y) {
        return vec4<f32>(0.0);
    }
    let cov = textureLoad(cov_tex, t, 0).r;
    let paint = textureLoad(paint_tex, t, 0).rgb;
    // Paint keeps its own three channels so the payload decodes exactly like the paint lane it
    // replaces; coverage rides in alpha.
    return vec4<f32>(paint, cov);
}
