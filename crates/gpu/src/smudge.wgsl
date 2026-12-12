// ProCraft's smudge, carried into PhotoCraft's dab stream. The brush keeps a square window of
// cells it carries paint in; each dab re-reads that window from the layer through its own warp,
// keeps `pull` of what the dab before carried, and lays the window back through the tip's shape.
//
// The maths is ProCraft's (`procraft-0.0.8-beta/crates/gpu/src/shaders/smudge.wgsl`): `carry_cell`
// is `cs_carry` here, `carried` is `carried_at`, and `deposit`'s smudging branch is `cs_deposit`'s.
// Its grain, paper, plots, wet passes and selections are left out: PhotoCraft's deposit is the
// brush's own paint, mixed in by `bias`.
//
// Two rules from that file are what make a stroke feel like paint being pushed rather than colour
// being stamped:
//   · a dab never reads the layer for its whole footprint — it reads `side × side` cells once, and
//     lays those back bilinearly, so the paint a dab picked up travels with the brush;
//   · what the dab before carried survives where the window still covers it, by `pull`, so the
//     carried paint stays coherent from dab to dab instead of being re-read from the layer.

struct Params {
    // region: the buffer's origin in the document, then its size in pixels
    region: vec4<f32>,
    // bbox: this dab's rectangle, x0 y0 x1 y1 (document pixels)
    bbox: vec4<f32>,
    // tip: its centre, its radius, and its roundness
    tip: vec4<f32>,
    // look: its angle, its hardness, its alpha, and how much of what is carried it lays
    look: vec4<f32>,
    // drag: the warp's shift, the pull (how much the dab before carried is kept), the cells kept
    drag: vec4<f32>,
    // paint: the brush colour mixed into what is carried, and how much of it
    paint: vec4<f32>,
    // window: its middle on the canvas, the document pixels a cell is, the cells a side it reaches
    window: vec4<f32>,
    // misc: the grid's side, laying (1: lays paint only), the coverage table's first index, the
    // brush colour's opacity
    misc: vec4<f32>,
    // bias: the straight colour the deposit leans towards, and its weight
    bias: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: Params;
@group(0) @binding(1) var<storage, read_write> pixels: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> carried: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> coverage: array<f32>;

fn grid_side() -> i32 {
    return i32(u.misc.x);
}

fn middle() -> i32 {
    return grid_side() / 2;
}

fn window_side() -> u32 {
    return u32(2.0 * u.window.w + 1.0);
}

// this dab's cell `id` across its window, as a cell of the grid
fn window_cell(id: vec2<u32>) -> vec2<i32> {
    return vec2<i32>(id) + vec2<i32>(middle() - i32(u.window.w));
}

// where cell `c` of the grid is in the carried buffer
fn cell_index(c: vec2<i32>) -> u32 {
    return u32(c.y) * u32(grid_side()) + u32(c.x);
}

fn carried_at_cell(i: u32) -> vec4<f32> {
    return carried[i];
}

// the layer at a document position (pixel centres at +0.5), bilinear, clamped at the region's edges
fn picked_at(q: vec2<f32>) -> vec4<f32> {
    let origin = u.region.xy;
    let size = vec2<i32>(i32(u.region.z), i32(u.region.w));
    let local = q - origin - vec2<f32>(0.5);
    let p = clamp(local, vec2<f32>(0.0), vec2<f32>(f32(size.x - 1), f32(size.y - 1)));
    let i = vec2<i32>(floor(p));
    let f = p - vec2<f32>(i);
    let next = min(i + vec2<i32>(1, 1), size - vec2<i32>(1, 1));
    let stride = u32(size.x);
    let c00 = pixels[u32(i.y) * stride + u32(i.x)];
    let c10 = pixels[u32(i.y) * stride + u32(next.x)];
    let c01 = pixels[u32(next.y) * stride + u32(i.x)];
    let c11 = pixels[u32(next.y) * stride + u32(next.x)];
    return mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
}

// Where a cell `d` from the middle picks up from, through this dab's warp (ProCraft's kind 3: the
// picture shifts by the pen's travel, more towards the middle of the tip than its rim).
fn warped(d: vec2<f32>) -> vec2<f32> {
    let r = length(d) / max(u.tip.z, 1e-3);
    if (r > 1.0) {
        return d;
    }
    return d - u.drag.xy * (1.0 - r);
}

// What the brush carries at its window's cell `id` once this dab has picked up: the layer through
// the warp, kept `pull` of the way towards what the dab before carried where the window still
// covers that cell, then the brush colour mixed in.
@compute @workgroup_size(8, 8)
fn cs_carry(@builtin(global_invocation_id) id: vec3<u32>) {
    let side = window_side();
    if (id.x >= side || id.y >= side) {
        return;
    }
    let c = window_cell(id.xy);
    let at = u.window.xy + warped((vec2<f32>(c - vec2<i32>(middle())) + vec2<f32>(0.5)) * u.window.z);
    let under = picked_at(at);
    let off = abs(c - vec2<i32>(middle()));
    var out = under;
    if (max(off.x, off.y) <= i32(u.drag.w)) {
        out = mix(under, carried_at_cell(cell_index(c)), clamp(u.drag.z, 0.0, 1.0));
    }
    if (u.paint.a > 0.0) {
        let strength = clamp(u.misc.w, 0.0, 1.0);
        out = mix(out, vec4<f32>(u.paint.rgb * strength, strength), clamp(u.paint.a, 0.0, 1.0));
    }
    carried[cell_index(c)] = out;
}

// what the brush lays at document pixel `p`: the window sampled bilinearly
fn carried_at(p: vec2<i32>) -> vec4<f32> {
    let g = grid_side();
    let at = (vec2<f32>(p) + vec2<f32>(0.5) - u.window.xy) / max(u.window.z, 1e-3) + f32(middle()) - 0.5;
    let i = vec2<i32>(floor(at));
    let f = at - vec2<f32>(i);
    let least = middle() - i32(u.window.w);
    let most = middle() + i32(u.window.w);
    let x0 = clamp(i.x, least, most);
    let x1 = clamp(i.x + 1, least, most);
    let y0 = clamp(i.y, least, most);
    let y1 = clamp(i.y + 1, least, most);
    let top = mix(
        carried_at_cell(u32(y0) * u32(g) + u32(x0)),
        carried_at_cell(u32(y0) * u32(g) + u32(x1)),
        f.x,
    );
    let bottom = mix(
        carried_at_cell(u32(y1) * u32(g) + u32(x0)),
        carried_at_cell(u32(y1) * u32(g) + u32(x1)),
        f.x,
    );
    return mix(top, bottom, f.y);
}

// the tip's coverage at stamp-frame point `t` (its rim at 1)
fn tip_mask(t: vec2<f32>) -> f32 {
    let r = length(t) * u.tip.z;
    let rim = clamp(u.tip.z - r + 0.5, 0.0, 1.0);
    let soft = 1.0 - smoothstep(min(u.look.y, 0.999) * u.tip.z, u.tip.z + 0.5, r);
    return min(rim, soft);
}

// One dab's deposit: what it carried, laid over the pixel by the tip's shape and alpha, then the
// brush colour (the straight colour `bias` holds) taken up by the coverage and its weight. The
// paint the pixel already had is never taken away: the deposit only moves the colour it has.
@compute @workgroup_size(8, 8)
fn cs_deposit(@builtin(global_invocation_id) id: vec3<u32>) {
    let bbox = vec4<i32>(i32(u.bbox.x), i32(u.bbox.y), i32(u.bbox.z), i32(u.bbox.w));
    let at = bbox.xy + vec2<i32>(id.xy);
    if (at.x >= bbox.z || at.y >= bbox.w) {
        return;
    }
    let origin = vec2<i32>(i32(u.region.x), i32(u.region.y));
    let size = vec2<i32>(i32(u.region.z), i32(u.region.w));
    let local = at - origin;
    if (local.x < 0 || local.y < 0 || local.x >= size.x || local.y >= size.y) {
        return;
    }
    let index = u32(local.y) * u32(size.x) + u32(local.x);
    let table = i32(u.misc.z) + (at.y - bbox.y) * (bbox.z - bbox.x) + (at.x - bbox.x);
    let cover = coverage[table];
    if (cover <= 0.0) {
        return;
    }
    let here = pixels[index];
    let off = vec2<f32>(at) + vec2<f32>(0.5) - u.tip.xy;
    let co = cos(u.look.x);
    let si = sin(u.look.x);
    let turned = vec2<f32>(off.x * co + off.y * si, -off.x * si + off.y * co);
    let t = vec2<f32>(turned.x / max(u.tip.z, 1e-3), turned.y / (max(u.tip.z, 1e-3) * max(u.tip.w, 1e-3)));
    let shape = tip_mask(t);
    if (shape <= 0.0) {
        return;
    }
    var out = here;
    if (u.misc.y <= 0.5) {
        // the picture moves: the window is what this dab lays
        let moved = carried_at(at);
        let amount = clamp(shape * clamp(u.look.z, 0.0, 1.0) * clamp(u.look.w, 0.0, 1.0), 0.0, 1.0);
        out = mix(here, moved, amount);
    }
    // the paint: the brush colour, or what the tip picked up, by the tip's own alpha and amount —
    // the same numbers ProCraft's `deposit` takes, with no second coverage multiplying them
    let rate = clamp(clamp(u.bias.a, 0.0, 1.0) * clamp(u.look.w, 0.0, 1.0), 0.0, 1.0);
    if (rate > 0.0) {
        let colour = clamp(u.bias.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        out = vec4<f32>(mix(out.rgb, colour, rate), out.a);
    }
    pixels[index] = out;
}
