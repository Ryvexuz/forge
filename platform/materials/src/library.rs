//! What nodes call. Only the parts that a material uses get into its text.

/// Each with its name and those that it uses itself.
const PARTS: &[(&str, &[&str], &str)] = &[
    (
        "clock",
        &[],
        "fn graph_clock(seconds: f32) -> vec3<f32> {
    return vec3<f32>(seconds, 0.5 + 0.5 * sin(seconds * 6.2831853), fract(seconds));
}",
    ),
    (
        "turned",
        &[],
        "fn graph_turned(uv: vec2<f32>, degrees: f32) -> vec2<f32> {
    let angle = degrees * 0.017453293;
    let p = uv - 0.5;
    let c = cos(angle);
    let s = sin(angle);
    return vec2<f32>(c * p.x - s * p.y, s * p.x + c * p.y) + 0.5;
}",
    ),
    (
        "unit",
        &[],
        "fn graph_unit(v: vec3<f32>) -> vec3<f32> {
    return v * inverseSqrt(max(dot(v, v), 1e-20));
}",
    ),
    (
        "rim",
        &[],
        "fn graph_rim(normal: vec3<f32>, view: vec3<f32>, power: f32, least: f32) -> f32 {
    let away = clamp(1.0 - abs(dot(normal, view)), 0.0, 1.0);
    return least + (1.0 - least) * pow(away, max(power, 0.001));
}",
    ),
    (
        "three_sides",
        &["unit"],
        "fn graph_shares(normal: vec3<f32>, sharpness: f32) -> vec3<f32> {
    let w = pow(abs(normal), vec3<f32>(max(sharpness, 0.01)));
    return w / max(w.x + w.y + w.z, 1e-6);
}
fn graph_three_sides(x: vec4<f32>, y: vec4<f32>, z: vec4<f32>, normal: vec3<f32>, sharpness: f32) -> vec4<f32> {
    let w = graph_shares(normal, sharpness);
    return x * w.x + y * w.y + z * w.z;
}
// Each relief bends the normal in the plane that its picture lies in.
fn graph_relief_of_three(x: vec3<f32>, y: vec3<f32>, z: vec3<f32>, n: vec3<f32>, sharpness: f32,
    strength: f32) -> vec3<f32> {
    let w = graph_shares(n, sharpness);
    let tx = (x.xy * 2.0 - 1.0) * strength;
    let ty = (y.xy * 2.0 - 1.0) * strength;
    let tz = (z.xy * 2.0 - 1.0) * strength;
    // Up in a picture is down in its coordinates.
    let bent = vec3<f32>(0.0, -tx.y, tx.x) * w.x + vec3<f32>(ty.x, 0.0, -ty.y) * w.y
        + vec3<f32>(tz.x, -tz.y, 0.0) * w.z;
    return graph_unit(n + bent);
}",
    ),
    (
        "page",
        &[],
        "fn graph_page(uv: vec2<f32>, columns: f32, rows: f32, frame: f32) -> vec2<f32> {
    let across = max(floor(columns), 1.0);
    let down = max(floor(rows), 1.0);
    let which = floor(frame) - across * down * floor(floor(frame) / (across * down));
    let row = floor(which / across);
    return (vec2<f32>(which - row * across, row) + fract(uv)) / vec2<f32>(across, down);
}",
    ),
    (
        "chance",
        &[],
        "// One number for each cell. Neighbours only add to it, so that corners cost little.
const GRAPH_NEXT: vec3<u32> = vec3<u32>(0x9e3779b1u, 0x85ebca77u, 0xc2b2ae3du);
fn graph_cell(p: vec3<f32>) -> u32 {
    let at = bitcast<vec3<u32>>(vec3<i32>(floor(p))) * GRAPH_NEXT;
    return at.x + at.y + at.z;
}
// Bits that look like chance, with multipliers that Chris Wellons and TheIronBorn found.
fn graph_chance(cell: u32) -> u32 {
    var v = (cell ^ (cell >> 16u)) * 0x21f0aaadu;
    v = (v ^ (v >> 15u)) * 0x735a2d97u;
    return v ^ (v >> 15u);
}
// Three numbers from 0 to 1 out of them.
fn graph_three(bits: u32) -> vec3<f32> {
    return vec3<f32>(vec3<u32>(bits, bits >> 11u, bits >> 22u) & vec3<u32>(2047u, 2047u, 1023u))
        * vec3<f32>(1.0 / 2047.0, 1.0 / 2047.0, 1.0 / 1023.0);
}",
    ),
    (
        "noise",
        &["chance"],
        "// The value, something for each cell, and how far the edge of the cell is.
fn graph_soft_corner(cell: u32) -> f32 {
    return f32(graph_chance(cell) >> 8u) * (1.0 / 16777216.0);
}
fn graph_soft_side(cell: u32, s: vec2<f32>) -> f32 {
    let low = mix(graph_soft_corner(cell), graph_soft_corner(cell + GRAPH_NEXT.x), s.x);
    let up = cell + GRAPH_NEXT.y;
    let high = mix(graph_soft_corner(up), graph_soft_corner(up + GRAPH_NEXT.x), s.x);
    return mix(low, high, s.y);
}
fn graph_soft_once(p: vec3<f32>) -> f32 {
    let cell = graph_cell(p);
    let f = fract(p);
    let s = f * f * (3.0 - 2.0 * f);
    return mix(graph_soft_side(cell, s.xy), graph_soft_side(cell + GRAPH_NEXT.z, s.xy), s.z);
}
fn graph_billow_corner(cell: u32, to: vec3<f32>) -> f32 {
    return dot(graph_three(graph_chance(cell)) * 2.0 - 1.0, to);
}
fn graph_billow_side(cell: u32, f: vec3<f32>, s: vec2<f32>) -> f32 {
    let low = mix(graph_billow_corner(cell, f),
        graph_billow_corner(cell + GRAPH_NEXT.x, f - vec3<f32>(1.0, 0.0, 0.0)), s.x);
    let up = cell + GRAPH_NEXT.y;
    let high = mix(graph_billow_corner(up, f - vec3<f32>(0.0, 1.0, 0.0)),
        graph_billow_corner(up + GRAPH_NEXT.x, f - vec3<f32>(1.0, 1.0, 0.0)), s.x);
    return mix(low, high, s.y);
}
fn graph_billow_once(p: vec3<f32>) -> f32 {
    let cell = graph_cell(p);
    let f = fract(p);
    let s = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let sum = mix(graph_billow_side(cell, f, s.xy),
        graph_billow_side(cell + GRAPH_NEXT.z, f - vec3<f32>(0.0, 0.0, 1.0), s.xy), s.z);
    return clamp(sum * 0.9 + 0.5, 0.0, 1.0);
}
fn graph_flat_billow_once(p: vec2<f32>) -> f32 {
    let f = fract(p);
    let s = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let sum = graph_billow_side(graph_cell(vec3<f32>(p, 0.0)), vec3<f32>(f, 0.0), s);
    return clamp(sum * 1.1 + 0.5, 0.0, 1.0);
}
// How far the nearest two points are, and what the cell of the nearest one is.
struct GraphNear { near: f32, second: f32, cell: u32 }
fn graph_nearer(so_far: GraphNear, d: f32, cell: u32) -> GraphNear {
    if (d < so_far.near) {
        return GraphNear(d, so_far.near, cell);
    }
    return GraphNear(so_far.near, min(so_far.second, d), so_far.cell);
}
fn graph_cells_of(found: GraphNear) -> vec3<f32> {
    let own = f32((found.cell * 0x9e3779b1u) >> 8u) * (1.0 / 16777216.0);
    return vec3<f32>(min(sqrt(found.near), 1.0), own, sqrt(found.second) - sqrt(found.near));
}
fn graph_cells_once(p: vec3<f32>) -> vec3<f32> {
    let cell = graph_cell(p);
    let f = fract(p);
    var found = GraphNear(8.0, 8.0, 0u);
    // The one in the middle is the first, for it says how far others have to be looked at.
    for (var i = 0; i < 27; i = i + 1) {
        let k = (i + 13) % 27;
        let to = vec3<i32>(k % 3, (k / 3) % 3, k / 9) - 1;
        let gap = vec3<f32>(to) - f;
        let least = max(max(gap, -1.0 - gap), vec3<f32>(0.0));
        if (dot(least, least) < found.second) {
            let next = bitcast<vec3<u32>>(to) * GRAPH_NEXT;
            let bits = graph_chance(cell + next.x + next.y + next.z);
            let way = gap + graph_three(bits);
            found = graph_nearer(found, dot(way, way), bits);
        }
    }
    return graph_cells_of(found);
}
fn graph_flat_cells_once(p: vec2<f32>) -> vec3<f32> {
    let cell = graph_cell(vec3<f32>(p, 0.0));
    let f = fract(p);
    var found = GraphNear(8.0, 8.0, 0u);
    for (var i = 0; i < 9; i = i + 1) {
        let to = vec2<i32>(i % 3, i / 3) - 1;
        let next = bitcast<vec2<u32>>(to) * GRAPH_NEXT.xy;
        let bits = graph_chance(cell + next.x + next.y);
        let way = vec2<f32>(to) - f + graph_three(bits).xy;
        found = graph_nearer(found, dot(way, way), bits);
    }
    return graph_cells_of(found);
}
fn graph_layers(detail: f32) -> i32 {
    return i32(clamp(detail, 1.0, 6.0));
}
fn graph_soft(p: vec3<f32>, detail: f32, rough: f32) -> vec3<f32> {
    var sum = vec2<f32>(0.0);
    var at = p;
    var share = 1.0;
    for (var i = 0; i < graph_layers(detail); i = i + 1) {
        sum = sum + vec2<f32>(graph_soft_once(at), 1.0) * share;
        at = at * 2.03 + 17.3;
        share = share * rough;
    }
    return vec3<f32>(sum.x / sum.y, 0.0, 0.0);
}
fn graph_billow(p: vec3<f32>, detail: f32, rough: f32) -> vec3<f32> {
    var sum = vec2<f32>(0.0);
    var at = p;
    var share = 1.0;
    for (var i = 0; i < graph_layers(detail); i = i + 1) {
        sum = sum + vec2<f32>(graph_billow_once(at), 1.0) * share;
        at = at * 2.03 + 17.3;
        share = share * rough;
    }
    return vec3<f32>(sum.x / sum.y, 0.0, 0.0);
}
fn graph_flat_billow(p: vec3<f32>, detail: f32, rough: f32) -> vec3<f32> {
    var sum = vec2<f32>(0.0);
    var at = p.xy;
    var share = 1.0;
    for (var i = 0; i < graph_layers(detail); i = i + 1) {
        sum = sum + vec2<f32>(graph_flat_billow_once(at), 1.0) * share;
        at = at * 2.03 + 17.3;
        share = share * rough;
    }
    return vec3<f32>(sum.x / sum.y, 0.0, 0.0);
}
fn graph_cells(p: vec3<f32>, detail: f32, rough: f32) -> vec3<f32> {
    var out = graph_cells_once(p);
    var sum = vec2<f32>(out.x, 1.0);
    var share = rough;
    for (var i = 1; i < graph_layers(detail); i = i + 1) {
        sum = sum + vec2<f32>(graph_cells_once(p * exp2(f32(i))).x, 1.0) * share;
        share = share * rough;
    }
    out.x = sum.x / sum.y;
    return out;
}
fn graph_flat_cells(p: vec3<f32>, detail: f32, rough: f32) -> vec3<f32> {
    var out = graph_flat_cells_once(p.xy);
    var sum = vec2<f32>(out.x, 1.0);
    var share = rough;
    for (var i = 1; i < graph_layers(detail); i = i + 1) {
        sum = sum + vec2<f32>(graph_flat_cells_once(p.xy * exp2(f32(i))).x, 1.0) * share;
        share = share * rough;
    }
    out.x = sum.x / sum.y;
    return out;
}",
    ),
    (
        "checker",
        &[],
        "fn graph_checker(p: vec2<f32>) -> f32 {
    let sum = floor(p.x) + floor(p.y);
    return sum - 2.0 * floor(sum * 0.5);
}",
    ),
    (
        "line",
        &[],
        "fn graph_line(x: f32, width: f32, soft: f32) -> f32 {
    let away = abs(fract(x + 0.5) - 0.5);
    return 1.0 - smoothstep(width * 0.5 - 1e-4, width * 0.5 + max(soft, 1e-4), away);
}",
    ),
    ("divided", &[], ""),
    ("ease", &[], ""),
    (
        "by_height",
        &[],
        "fn graph_by_height(a: f32, b: f32, share: f32, soft: f32) -> f32 {
    let ha = a + (1.0 - share) * 2.0;
    let hb = b + share * 2.0;
    let edge = max(ha, hb) - max(soft, 1e-4);
    let wa = max(ha - edge, 0.0);
    let wb = max(hb - edge, 0.0);
    return wb / (wa + wb);
}",
    ),
    (
        "on_top",
        &["unit"],
        "fn graph_on_top(normal: vec3<f32>, way: vec3<f32>, amount: f32, soft: f32, uneven: f32) -> f32 {
    // All of it at 1, and nothing at 0.
    let facing = dot(normal, graph_unit(way)) * 0.5 + 0.5 + uneven;
    let edge = (1.0 - amount) * (1.0 + soft);
    return smoothstep(edge - max(soft, 1e-4), edge, facing);
}",
    ),
    (
        "bump",
        &["unit"],
        "// Mikkelsen 2010: a normal from how a height changes across the screen.
fn graph_bump(place: vec3<f32>, normal: vec3<f32>, height: f32) -> vec3<f32> {
    let px = dpdx(place);
    let py = dpdy(place);
    let rx = cross(py, normal);
    let ry = cross(normal, px);
    let size = dot(px, rx);
    let slope = (rx * dpdx(height) + ry * dpdy(height)) * sign(size);
    return graph_unit(abs(size) * normal - slope);
}",
    ),
];

/// The names of the types by how many numbers they have.
const TYPES: [&str; 4] = ["f32", "vec2<f32>", "vec3<f32>", "vec4<f32>"];

pub(crate) fn type_of(count: usize) -> &'static str {
    TYPES[count.clamp(1, 4) - 1]
}

/// The text of a part and what it needs besides.
pub(crate) fn part(name: &str) -> Option<(String, &'static [&'static str])> {
    let (_, needs, text) = PARTS.iter().find(|(known, ..)| *known == name)?;
    let text = match name {
        // WGSL has no functions for several types, but functions of the same name are not allowed
        // either. So these are there for each type under names of their own.
        "divided" => each(|name| {
            format!(
                "fn graph_one_over_{name}(v: TYPE) -> TYPE {{\n    \
                 return select(1.0 / v, TYPE(0.0), v == TYPE(0.0));\n}}"
            )
        }),
        "ease" => each(|name| {
            format!(
                "fn graph_ease_{name}(v: TYPE) -> TYPE {{\n    \
                 let t = clamp(v, TYPE(0.0), TYPE(1.0));\n    return t * t * (3.0 - 2.0 * t);\n}}"
            )
        }),
        _ => (*text).to_owned(),
    };
    Some((text, needs))
}

fn each(make: impl Fn(usize) -> String) -> String {
    let all = TYPES.iter().enumerate();
    let all: Vec<String> = all
        .map(|(at, kind)| make(at + 1).replace("TYPE", kind))
        .collect();
    all.join("\n")
}
