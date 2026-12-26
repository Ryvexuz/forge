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
    let from = uv - 0.5;
    let c = cos(angle);
    let s = sin(angle);
    return vec2<f32>(c * from.x - s * from.y, s * from.x + c * from.y) + 0.5;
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
        "// Four numbers from 0 to 1 that look like chance (Jarzynski and Olano 2020).
fn graph_chance(cell: vec3<i32>) -> vec4<f32> {
    var v = vec4<u32>(bitcast<vec3<u32>>(cell), 1013904223u);
    v = v * 1664525u + 1013904223u;
    v = v + v.yzxy * v.wxyz;
    v = v ^ (v >> vec4<u32>(16u));
    v = v + v.yzxy * v.wxyz;
    return vec4<f32>(v >> vec4<u32>(8u)) * (1.0 / 16777216.0);
}",
    ),
    (
        "noise",
        &["chance"],
        "// The value, something for each cell, and how far the edge of the cell is.
fn graph_soft_once(p: vec3<f32>) -> f32 {
    let cell = vec3<i32>(floor(p));
    let f = fract(p);
    let s = f * f * (3.0 - 2.0 * f);
    var sum = 0.0;
    for (var i = 0; i < 8; i = i + 1) {
        let corner = vec3<i32>(i & 1, (i >> 1u) & 1, i >> 2u);
        let w = mix(1.0 - s, s, vec3<f32>(corner));
        sum = sum + w.x * w.y * w.z * graph_chance(cell + corner).x;
    }
    return sum;
}
fn graph_billow_once(p: vec3<f32>) -> f32 {
    let cell = vec3<i32>(floor(p));
    let f = fract(p);
    let s = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    var sum = 0.0;
    for (var i = 0; i < 8; i = i + 1) {
        let corner = vec3<i32>(i & 1, (i >> 1u) & 1, i >> 2u);
        let w = mix(1.0 - s, s, vec3<f32>(corner));
        let way = graph_chance(cell + corner).xyz * 2.0 - 1.0;
        sum = sum + w.x * w.y * w.z * dot(way, f - vec3<f32>(corner));
    }
    return clamp(sum * 0.9 + 0.5, 0.0, 1.0);
}
fn graph_flat_billow_once(p: vec2<f32>) -> f32 {
    let cell = vec2<i32>(floor(p));
    let f = fract(p);
    let s = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    var sum = 0.0;
    for (var i = 0; i < 4; i = i + 1) {
        let corner = vec2<i32>(i & 1, i >> 1u);
        let w = mix(1.0 - s, s, vec2<f32>(corner));
        let way = graph_chance(vec3<i32>(cell + corner, 0)).xy * 2.0 - 1.0;
        sum = sum + w.x * w.y * dot(way, f - vec2<f32>(corner));
    }
    return clamp(sum * 1.1 + 0.5, 0.0, 1.0);
}
fn graph_cells_once(p: vec3<f32>) -> vec3<f32> {
    let cell = vec3<i32>(floor(p));
    let f = fract(p);
    var near = 8.0;
    var second = 8.0;
    var own = 0.0;
    for (var i = 0; i < 27; i = i + 1) {
        let to = vec3<i32>(i % 3, (i / 3) % 3, i / 9) - 1;
        let chance = graph_chance(cell + to);
        let gap = vec3<f32>(to) + chance.xyz - f;
        let d = dot(gap, gap);
        if (d < near) {
            second = near;
            near = d;
            own = chance.w;
        } else if (d < second) {
            second = d;
        }
    }
    return vec3<f32>(min(sqrt(near), 1.0), own, sqrt(second) - sqrt(near));
}
fn graph_flat_cells_once(p: vec2<f32>) -> vec3<f32> {
    let cell = vec2<i32>(floor(p));
    let f = fract(p);
    var near = 8.0;
    var second = 8.0;
    var own = 0.0;
    for (var i = 0; i < 9; i = i + 1) {
        let to = vec2<i32>(i % 3, i / 3) - 1;
        let chance = graph_chance(vec3<i32>(cell + to, 0));
        let gap = vec2<f32>(to) + chance.xy - f;
        let d = dot(gap, gap);
        if (d < near) {
            second = near;
            near = d;
            own = chance.w;
        } else if (d < second) {
            second = d;
        }
    }
    return vec3<f32>(min(sqrt(near), 1.0), own, sqrt(second) - sqrt(near));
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
