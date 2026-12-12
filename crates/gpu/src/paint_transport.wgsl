// One mixing dab as C3 runs it (`renderMixStampPixel`, `Sources/Shaders/SimpleShaders.metal`): the
// picture is moved by the distance the pen travelled into this dab, sampled out of the stroke's
// snapshot, laid over the working pixel by `coverage · strength`, biased towards the colour the tip
// picked up — and then the dab's paint is deposited against the opacity ceiling, with the stroke's
// own base restored wherever this stroke does not cover.
//
// The alpha rules are C3's, and they are what keeps a faint passage from clearing what is under it:
// below 0.5 the destination alpha is locked, an empty pixel takes at most half coverage, and a dab
// may never drag in more opacity than the tip actually lifted.

struct Params {
    // region: its origin in the document, then its size in pixels
    region: vec4<f32>,
    // bbox: the dab's rectangle in the document, x0 y0 x1 y1
    bbox: vec4<f32>,
    // travel: the shift in document pixels, the transport amount, the alpha the tip lifted
    travel: vec4<f32>,
    // bias: the straight colour to bias towards, and the bias weight
    bias: vec4<f32>,
    // paint: the straight colour this dab deposits, and its flow
    paint: vec4<f32>,
    // misc: the opacity ceiling, laying (1 = no transport), coverage start, smudge only
    misc: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: Params;
@group(0) @binding(1) var<storage, read_write> pixels: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> coverage: array<f32>;
@group(0) @binding(3) var<storage, read> snapshot: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read> sampleTile: array<vec4<f32>>;

fn ramp(a: f32) -> f32 {
    let t = clamp(a / 0.02, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// C3's `displacementTransportResult`: `dst` and `moved` are straight RGBA.
fn pc_transport(dst: vec4<f32>, moved: vec4<f32>, amount: f32, carried: f32) -> vec4<f32> {
    let a = clamp(amount, 0.0, 1.0);
    if (a <= 0.0001) {
        return dst;
    }
    let dst_pm = vec4<f32>(dst.rgb * dst.a, dst.a);
    let moved_pm = vec4<f32>(moved.rgb * moved.a, moved.a);
    let weight = a * ramp(a);
    var mixed = mix(dst_pm, moved_pm, vec4<f32>(weight));
    // A faint stroke keeps its own alpha: the colour may be swapped, the transparency may not move.
    if (dst.a > 0.002 && dst.a < 0.5) {
        let aim = select(dst.rgb, moved.rgb, moved.a > 0.01);
        return vec4<f32>(mix(dst.rgb, aim, weight), dst.a);
    }
    // Denser pixels and the blank: opacity may be dragged in, but never more than the tip lifted,
    // and never more than the pixel already had.
    var cap = clamp(carried, 0.0, 1.0);
    if (dst.a > 0.002) {
        cap = min(cap, dst.a);
    }
    let reach = min(moved.a, cap) * ramp(a);
    let ceiling = max(dst.a, reach);
    if (mixed.a > ceiling + 0.0001) {
        let straight = select(moved.rgb, mixed.rgb / mixed.a, mixed.a > 0.0001);
        mixed = vec4<f32>(straight * ceiling, ceiling);
    } else if (dst.a <= 0.002 && mixed.a < reach - 0.0001) {
        // An empty pixel takes colour dragged in at half opacity or less; a solid patch of paint is
        // never pulled into the blank to leave a halo.
        if (reach > 0.5) {
            return dst;
        }
        let straight = select(moved.rgb, mixed.rgb / mixed.a, mixed.a > 0.0001);
        mixed = vec4<f32>(straight * reach, reach);
    }
    if (mixed.a > 1e-6) {
        return vec4<f32>(mixed.rgb / mixed.a, mixed.a);
    }
    return vec4<f32>(0.0, 0.0, 0.0, 0.0);
}

// C3's `displacementTint`: the straight colour moves towards `colour`, the alpha never changes.
fn pc_tint(dst: vec4<f32>, colour: vec3<f32>, weight: f32) -> vec4<f32> {
    let w = clamp(weight, 0.0, 1.0);
    if (dst.a <= 0.0001 || w <= 0.0001) {
        return dst;
    }
    return vec4<f32>(mix(clamp(dst.rgb, vec3<f32>(0.0), vec3<f32>(1.0)), clamp(colour, vec3<f32>(0.0), vec3<f32>(1.0)), w), dst.a);
}

// C3's deposit: the paint approaches the ceiling as the flow builds, and the stroke's own base comes
// back wherever this stroke does not cover, so a low-opacity passage cannot paint the layer away.
fn pc_deposit(dst: vec4<f32>, base: vec4<f32>, colour: vec3<f32>, cov: f32, flow: f32, ceiling: f32) -> vec4<f32> {
    let rate = clamp(cov * flow, 0.0, 1.0);
    let top = clamp(ceiling, 0.0, 1.0);
    if (rate <= 0.0 || top <= 0.0) {
        return dst;
    }
    let previous = dst.a;
    let delta = max(top - previous, 0.0) * rate;
    let stroke = clamp(previous + delta, 0.0, 1.0);
    let source = min(stroke, top * rate);
    var replace = source;
    if (previous > 0.0001) {
        replace = clamp((source - delta) / previous, 0.0, 1.0);
    }
    let here = vec4<f32>(dst.rgb * dst.a, dst.a);
    let under = vec4<f32>(base.rgb * base.a, base.a);
    let painted = vec4<f32>(colour * source, source);
    let out = here * (1.0 - replace) + painted + under * (replace - source);
    let alpha = clamp(out.a, 0.0, 1.0);
    if (alpha > 1e-6) {
        return vec4<f32>(out.rgb / alpha, alpha);
    }
    return vec4<f32>(0.0, 0.0, 0.0, 0.0);
}

// Bilinear straight-RGBA tap out of the frame's sample tile, clamped at the region's edges.
fn pc_sample(at: vec2<f32>, origin: vec2<i32>, size: vec2<i32>) -> vec4<f32> {
    let local = at - vec2<f32>(origin);
    let p = clamp(local, vec2<f32>(0.0), vec2<f32>(f32(size.x - 1), f32(size.y - 1)));
    let base = vec2<i32>(floor(p));
    let next = min(base + vec2<i32>(1, 1), size - vec2<i32>(1, 1));
    let f = p - vec2<f32>(base);
    let stride = u32(size.x);
    let c00 = sampleTile[u32(base.y) * stride + u32(base.x)];
    let c10 = sampleTile[u32(base.y) * stride + u32(next.x)];
    let c01 = sampleTile[u32(next.y) * stride + u32(base.x)];
    let c11 = sampleTile[u32(next.y) * stride + u32(next.x)];
    let top = mix(c00, c10, f.x);
    let bottom = mix(c01, c11, f.x);
    return mix(top, bottom, f.y);
}

// The stroke's own base (the layer before the stroke), for the deposit's uncovered part.
fn pc_base(at: vec2<f32>, origin: vec2<i32>, size: vec2<i32>) -> vec4<f32> {
    let local = at - vec2<f32>(origin);
    let p = clamp(local, vec2<f32>(0.0), vec2<f32>(f32(size.x - 1), f32(size.y - 1)));
    let base = vec2<i32>(floor(p));
    let next = min(base + vec2<i32>(1, 1), size - vec2<i32>(1, 1));
    let f = p - vec2<f32>(base);
    let stride = u32(size.x);
    let c00 = snapshot[u32(base.y) * stride + u32(base.x)];
    let c10 = snapshot[u32(base.y) * stride + u32(next.x)];
    let c01 = snapshot[u32(next.y) * stride + u32(base.x)];
    let c11 = snapshot[u32(next.y) * stride + u32(next.x)];
    let top = mix(c00, c10, f.x);
    let bottom = mix(c01, c11, f.x);
    return mix(top, bottom, f.y);
}

@compute @workgroup_size(8, 8)
fn pc_mix(@builtin(global_invocation_id) id: vec3<u32>) {
    let origin = vec2<i32>(i32(u.region.x), i32(u.region.y));
    let size = vec2<i32>(i32(u.region.z), i32(u.region.w));
    let bbox = vec4<i32>(i32(u.bbox.x), i32(u.bbox.y), i32(u.bbox.z), i32(u.bbox.w));
    let at = bbox.xy + vec2<i32>(id.xy);
    if (at.x >= bbox.z || at.y >= bbox.w) {
        return;
    }
    let mask = i32(u.misc.z) + (at.y - bbox.y) * (bbox.z - bbox.x) + (at.x - bbox.x);
    let c = coverage[mask];
    if (c <= 0.0) {
        return;
    }
    let center = vec2<f32>(at) + vec2<f32>(0.5);
    let index = u32((at.y - origin.y) * size.x + (at.x - origin.x));
    let here = pixels[index];
    var out = here;
    if (u.misc.y <= 0.5) {
        let moved = pc_sample(center - u.travel.xy, origin, size);
        let laid = pc_transport(here, moved, c * u.travel.z, u.travel.w);
        out = pc_tint(laid, u.bias.rgb, c * u.bias.a);
    }
    if (u.misc.w <= 0.5) {
        let base = pc_base(center, origin, size);
        // What the dab lays is the brush colour mixed with what the tip picked up: the bias weight
        // is the mixing ratio (SAI's 混色), not a filter over the finished pixel. Depositing the
        // pure brush colour here is what made all three algorithms look like a plain stroke and
        // left the canvas colour with nowhere to show.
        var laid = u.paint.rgb;
        if (u.bias.a > 0.0) {
            laid = mix(laid, u.bias.rgb, clamp(u.bias.a, 0.0, 1.0));
        }
        out = pc_deposit(out, base, laid, c, u.paint.a, u.misc.x);
    }
    pixels[index] = out;
}
