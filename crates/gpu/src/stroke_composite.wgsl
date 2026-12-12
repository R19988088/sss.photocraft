//! Composite a stroke surface over the layer's pre-stroke pixels, on the GPU.
//!
//! `paint_surface.wgsl` builds `cov = ceil·v` and `paint = ceil·colour·v`. This pass turns them
//! into the same `source-over` the CPU's `over_native` writes for the plain path:
//!
//!   k    = clamp(cov, 0, 1)              (the lane holds `opacity · Σ(D·v)`)
//!   src  = paint / cov                     (straight colour × v)
//!   sa   = k · brush alpha
//!   out  = src·sa over dst                 (premultiplied, then straight again)
//!
//! No sampler: source and destination pixel grids are the same size, so every read is an exact
//! `textureLoad`. `params.zw` is the surface-space origin of the output rect.

struct U {
    // ceil, opacity, output origin x, output origin y.
    params: vec4<f32>,
    // The brush colour's own alpha (x); the rest is reserved for the format variants.
    extra: vec4<f32>,
};

@group(0) @binding(0) var pre_tex: texture_2d<f32>;
@group(0) @binding(1) var cov_tex: texture_2d<f32>;
@group(0) @binding(2) var paint_tex: texture_2d<f32>;
@group(0) @binding(3) var<uniform> u: U;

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
    let xy = vec2<i32>(input.pos.xy) + vec2<i32>(u.params.zw);
    let dst = textureLoad(pre_tex, xy, 0);
    let cov = textureLoad(cov_tex, xy, 0).r;
    let paint = textureLoad(paint_tex, xy, 0).rgb;
    // The lane is the accumulated `opacity · Σ(D·v)`: it grows without ever coming back down, and
    // the stroke's opacity caps it — a 30 % brush stays at 30 % however many dabs overlap.
    let k = min(clamp(cov, 0.0, 1.0), u.params.y);
    if (k <= 0.0) {
        return dst;
    }
    // The brush colour's alpha weights the source, as `src[a] * k` does on the CPU. The output
    // alpha is that weight over the layer's own alpha, so a translucent brush thins the layer.
    let sa = clamp(k * u.extra.x, 0.0, 1.0);
    if (sa <= 0.0) {
        return dst;
    }
    // The paint lane holds colour × coverage: dividing by the coverage gives the dab's straight
    // colour. (Dividing by `ceil` would leave a `v` factor and darken every soft edge.)
    let src = paint / max(cov, 1e-6);
    let dst_p = vec4<f32>(dst.rgb * dst.a, dst.a);
    let out_p = vec4<f32>(src * sa, sa) + dst_p * (1.0 - sa);
    return vec4<f32>(out_p.rgb / max(out_p.a, 1e-6), out_p.a);
}
