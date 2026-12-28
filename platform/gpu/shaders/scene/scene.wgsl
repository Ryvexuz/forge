struct Surface {
    base: vec4<f32>,        // w: texture layer, or -1
    accent: vec4<f32>,      // w: 1 / tile size
    emissive: vec4<f32>,    // w: texture height it shows below, or 2 for everywhere
    traits: vec4<f32>,      // roughness, metalness, relief, 1 for world projection
    rule: vec4<f32>,        // height start, 1 / height range, slope start, 1 / slope range
    ragged: vec4<f32>,
};

struct Material {
    surfaces: array<Surface, 4>,
    info: vec4<f32>,        // covers, translucency, opacity
};

@group(1) @binding(0) var<storage, read> materials: array<Material>;
@group(1) @binding(1) var colors: texture_2d_array<f32>;
@group(1) @binding(2) var details: texture_2d_array<f32>;

// ---- Meshes -------------------------------------------------------------------------------------

struct MeshIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec2<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) row_x: vec4<f32>,
    @location(5) row_y: vec4<f32>,
    @location(6) row_z: vec4<f32>,
    @location(7) material: u32,     // and in the last eight bits the layers of decals that it takes
};

struct MeshOut {
    // The depth pass has to land on exactly the same values.
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) @interpolate(perspective, centroid) normal: vec3<f32>,      // as in model.wgsl
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) @interpolate(flat) material: u32,
    @location(5) @interpolate(flat) takes: u32,
};

fn place(in: MeshIn) -> vec3<f32> {
    let p = vec4<f32>(in.pos, 1.0);
    return vec3<f32>(dot(in.row_x, p), dot(in.row_y, p), dot(in.row_z, p));
}

fn unfold(e: vec2<f32>) -> vec3<f32> {
    var n = vec3<f32>(e.x, 1.0 - abs(e.x) - abs(e.y), e.y);
    let t = max(-n.y, 0.0);
    n.x = n.x - select(-t, t, n.x >= 0.0);
    n.z = n.z - select(-t, t, n.z >= 0.0);
    return normalize(n);
}

@vertex
fn vs_mesh(in: MeshIn) -> MeshOut {
    let world = place(in);
    let n = unfold(in.normal);
    // Rows of the cofactor matrix, which keeps normals upright under uneven scale.
    let x = in.row_x.xyz;
    let y = in.row_y.xyz;
    let z = in.row_z.xyz;
    let turned = vec3<f32>(dot(cross(y, z), n), dot(cross(z, x), n), dot(cross(x, y), n));
    var out: MeshOut;
    out.clip = g.view_proj * vec4<f32>(world, 1.0);
    out.world = world;
    out.normal = turned * sign(dot(x, cross(y, z)));
    out.uv = in.uv;
    out.color = vec4<f32>(in.color.rgb * in.color.rgb, in.color.a);
    out.material = in.material & 0xffffffu;
    out.takes = in.material >> 24u;
    return out;
}

@vertex
fn vs_depth(in: MeshIn) -> @invariant @builtin(position) vec4<f32> {
    return g.view_proj * vec4<f32>(place(in), 1.0);
}

// The shape of a mesh for its outline: first all of it, then what is seen.
@fragment
fn fs_mark_all() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0, 0.0, 0.0, 0.0);
}

@fragment
fn fs_mark_seen(@builtin(position) clip: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, seen_here(clip), 0.0, 0.0);
}

struct Texel {
    color: vec4<f32>,       // a: height
    detail: vec4<f32>,      // normal x and y, roughness, metalness
};

fn texel(layer: i32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> Texel {
    var out: Texel;
    let step = g.past.y;
    out.color = textureSampleGrad(colors, tiled, uv, layer, dx * step, dy * step);
    let d = textureSampleGrad(details, tiled, uv, layer, dx * step, dy * step);
    out.detail = vec4<f32>(d.xy * 2.0 - 1.0039216, d.zw);
    return out;
}

// Where a fragment is, and how fast that changes across the screen.
struct Site {
    pos: vec3<f32>,
    pos_dx: vec3<f32>,
    pos_dy: vec3<f32>,
    normal: vec3<f32>,
    uv: vec2<f32>,
    uv_dx: vec2<f32>,
    uv_dy: vec2<f32>,
    patchy: f32,            // broad noise, about 0.5
};

struct Look {
    color: vec3<f32>,
    height: f32,
    bend: vec3<f32>,
    roughness: f32,
    metalness: f32,
    cavity: f32,
    emissive: vec3<f32>,
};

// Adds one world-projected copy of a texture, looking only at the axes that matter.
fn project(sum: ptr<function, Texel>, bend: ptr<function, vec3<f32>>, layer: i32, at: Site,
    sides: vec3<f32>, scale: f32, share: f32) {
    let p = at.pos * scale;
    let dx = at.pos_dx * scale;
    let dy = at.pos_dy * scale;
    if (sides.y > 0.0) {
        let t = texel(layer, p.xz, dx.xz, dy.xz);
        let w = sides.y * share;
        (*sum).color = (*sum).color + t.color * w;
        (*sum).detail = (*sum).detail + t.detail * w;
        *bend = *bend + vec3<f32>(t.detail.x, 0.0, t.detail.y) * w;
    }
    if (sides.x > 0.0) {
        let t = texel(layer, p.zy, dx.zy, dy.zy);
        let w = sides.x * share;
        (*sum).color = (*sum).color + t.color * w;
        (*sum).detail = (*sum).detail + t.detail * w;
        *bend = *bend + vec3<f32>(0.0, t.detail.y, t.detail.x) * w;
    }
    if (sides.z > 0.0) {
        let t = texel(layer, p.xy, dx.xy, dy.xy);
        let w = sides.z * share;
        (*sum).color = (*sum).color + t.color * w;
        (*sum).detail = (*sum).detail + t.detail * w;
        *bend = *bend + vec3<f32>(t.detail.x, t.detail.y, 0.0) * w;
    }
}

fn view_surface(s: Surface, at: Site) -> Look {
    var out: Look;
    out.color = mix(s.base.rgb, s.accent.rgb, clamp((at.patchy - 0.5) * 2.4 + 0.5, 0.0, 1.0));
    out.height = 0.5;
    out.bend = vec3<f32>(0.0);
    out.roughness = s.traits.x;
    out.metalness = s.traits.y;
    out.cavity = 1.0;
    out.emissive = s.emissive.rgb;
    let layer = i32(s.base.w);
    if (layer < 0) {
        return out;
    }

    var t: Texel;
    var bend = vec3<f32>(0.0);
    if (s.traits.w > 0.5) {
        t.color = vec4<f32>(0.0);
        t.detail = vec4<f32>(0.0);
        // Squared twice, so most fragments need a single axis.
        var sides = at.normal * at.normal;
        sides = sides * sides;
        sides = max(sides / (sides.x + sides.y + sides.z) - 0.08, vec3<f32>(0.0));
        sides = sides / (sides.x + sides.y + sides.z);
        // The fine copy hands over to the wide one as it shrinks below what a pixel can show.
        let footprint = max(length(at.pos_dx), length(at.pos_dy)) * s.accent.w;
        let fine = 0.62 * (1.0 - smoothstep(0.02, 0.10, footprint));
        if (fine > 0.0) {
            project(&t, &bend, layer, at, sides, s.accent.w, fine);
        }
        project(&t, &bend, layer, at, sides, s.accent.w * 0.217, 1.0 - fine);
        bend = bend * 1.35;
    } else {
        t = texel(layer, at.uv * s.accent.w, at.uv_dx * s.accent.w, at.uv_dy * s.accent.w);
        // Tangents from how position and coordinates change across the screen.
        let across = cross(at.pos_dy, at.normal);
        let down = cross(at.normal, at.pos_dx);
        let tangent = across * at.uv_dx.x + down * at.uv_dy.x;
        let other = across * at.uv_dx.y + down * at.uv_dy.y;
        // Mirrored coordinates and faces seen from behind turn the frame over.
        let turn = select(-1.0, 1.0, dot(cross(at.pos_dx, at.pos_dy), at.normal) > 0.0);
        let scale = turn * inverseSqrt(max(max(dot(tangent, tangent), dot(other, other)), 1e-30));
        bend = (tangent * t.detail.x + other * t.detail.y) * scale;
    }
    out.color = out.color * t.color.rgb;
    out.height = t.color.a;
    out.bend = bend * s.traits.z;
    out.roughness = out.roughness * t.detail.z;
    out.metalness = out.metalness * t.detail.w;
    out.cavity = mix(1.0, smoothstep(-0.15, 0.5, t.color.a), min(s.traits.z, 1.0));
    out.emissive = out.emissive
        * (1.0 - smoothstep(s.emissive.w * 0.35, s.emissive.w, t.color.a));
    return out;
}

fn cover_weight(s: Surface, at: Site) -> f32 {
    let height = at.pos.y + (at.patchy - 0.5) * s.ragged.x;
    let slope = 1.0 - at.normal.y;
    let up = clamp((height - s.rule.x) * s.rule.y, 0.0, 1.0);
    let lean = clamp((slope - s.rule.z) * s.rule.w, 0.0, 1.0);
    return up * up * (3.0 - 2.0 * up) * lean * lean * (3.0 - 2.0 * lean);
}

@fragment
fn fs_mesh(in: MeshOut) -> @location(0) vec4<f32> {
    let vertex_normal = normalize(in.normal);
    var at: Site;
    at.pos = in.world;
    at.pos_dx = dpdx(in.world);
    at.pos_dy = dpdy(in.world);
    at.normal = vertex_normal;
    at.uv = in.uv;
    at.uv_dx = dpdx(in.uv);
    at.uv_dy = dpdy(in.uv);
    at.patchy = 0.65 * textureSample(noise, tiled, in.world.xz / 61.0).r
        + 0.35 * textureSample(noise, tiled, in.world.zx / 17.0 + in.world.y * 0.03).r;

    // Start at the topmost cover that hides everything below it.
    let info = materials[in.material].info;
    let covers = i32(info.x);
    var weights = array<f32, 4>(1.0, 0.0, 0.0, 0.0);
    var first = 0;
    for (var i = 1; i <= covers; i = i + 1) {
        weights[i] = cover_weight(materials[in.material].surfaces[i], at);
        if (weights[i] >= 0.999) {
            first = i;
        }
    }
    var look = view_surface(materials[in.material].surfaces[first], at);
    for (var i = first + 1; i <= covers; i = i + 1) {
        let w = weights[i];
        if (w > 0.001) {
            // The taller surface wins where two meet, which breaks the border along their relief.
            let over = view_surface(materials[in.material].surfaces[i], at);
            let rise = (over.height - look.height) * 5.0 * w * (1.0 - w);
            let k = clamp((w - 0.5) * 2.2 + 0.5 + rise, 0.0, 1.0) * smoothstep(0.0, 0.15, w);
            look.color = mix(look.color, over.color, k);
            look.height = mix(look.height, over.height, k);
            look.bend = mix(look.bend, over.bend, k);
            look.roughness = mix(look.roughness, over.roughness, k);
            look.metalness = mix(look.metalness, over.metalness, k);
            look.cavity = mix(look.cavity, over.cavity, k);
            look.emissive = mix(look.emissive, over.emissive, k);
        }
    }

    var b: Bare;
    b.base = look.color * in.color.rgb;
    b.metalness = look.metalness;
    b.roughness = look.roughness;
    b.soft = 0.0;
    b.open = in.color.a * look.cavity;
    b.sun = 1.0;
    b.even = 1.0;
    b.thin = info.y;
    // Meshes are drawn from both sides, so the normal turns towards the eye. Leaves keep theirs.
    let flat = cross(at.pos_dy, at.pos_dx);
    let side = select(1.0, -1.0, dot(flat, vertex_normal) * dot(flat, toward_eye(in.world)) < 0.0
        && info.y <= 0.0);
    b.face = vertex_normal * side;
    b.normal = normalize(b.face + look.bend);
    var m = Marked(b.base, b.metalness, b.roughness, b.normal, look.emissive * in.color.rgb);
    // Where light passes through there is no surface for them to lie on.
    if (info.z >= 1.0) {
        mark(&m, in.world, at.pos_dx, at.pos_dy, b.face, in.takes);
        b.base = m.base;
        b.metalness = m.metalness;
        b.roughness = m.roughness;
        b.normal = m.normal;
    }
    b.glow = m.glow;
    let color = shaded(b, in.world, in.clip);
    return vec4<f32>(stored(hazed(color, once_more(in.world)) * info.z, in.clip.xy), info.z);
}

// ---- Grass --------------------------------------------------------------------------------------

struct BladeOut {
    // As in moved.wgsl.
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,      // w: how far up
    @location(3) even: vec4<f32>,       // w: how much of the sun gets there
    @location(4) lamplight: vec3<f32>,
};

// What grass.wgsl found.
struct BladeIn {
    @location(0) root: vec3<f32>,
    @location(1) shape: vec4<f32>,
    @location(2) tint: vec4<f32>,
    @location(3) size: vec2<f32>,
    @location(4) light: vec2<u32>,
};

fn blade_out(index: u32, in: BladeIn) -> BladeOut {
    let vertex = blade_vertex(index, blade_rows);
    let lean = blade_lean(in.root, in.shape, g.eye.w);
    let across = blade_across(in.shape);
    let along = blade_along(in.shape, vertex.x, lean);
    var out: BladeOut;
    out.world = blade_at(in.root, in.shape, in.size, vertex, lean);
    out.clip = g.view_proj * vec4<f32>(out.world, 1.0);
    // As round as a blade that folds along its middle looks.
    out.normal = normalize(cross(across, along)) + across * (0.6 * sign(vertex.y));
    out.color = vec4<f32>(in.tint.rgb * in.tint.rgb, vertex.x);
    out.even = vec4<f32>(unpack_bright(in.light.x), in.shape.w);
    out.lamplight = unpack_bright(in.light.y);
    return out;
}

@vertex
fn vs_blade(@builtin(vertex_index) index: u32, in: BladeIn) -> BladeOut {
    return blade_out(index, in);
}

fn blade_color(in: BladeOut) -> vec3<f32> {
    let along = in.color.w;
    let albedo = in.color.rgb * mix(0.5, 1.0, along);
    if (is_flat()) {
        return albedo;
    }
    let view = toward_eye(in.world);
    var n = normalize(in.normal);
    n = n * select(-1.0, 1.0, dot(n, view) >= 0.0);
    // The blades around take light from the lower part.
    let open = mix(0.12, 1.0, along * (2.0 - along));
    // Light that went through the blades around lights both sides, much as if they lay flat.
    let soft = normalize(n + vec3<f32>(0.0, 0.8, 0.0));
    let slant = dot(soft, g.sun_dir.xyz);
    let through = max(-dot(n, g.sun_dir.xyz), 0.0);
    let sun = g.sun_color.rgb * (in.even.w * open);
    // What comes through is more yellow than what comes back.
    var color = albedo * (sun * (max(slant, 0.0) / PI)
        + sun * vec3<f32>(1.0, 1.0, 0.5) * (0.75 * through / PI)
        + in.even.rgb * open + in.lamplight * open);
    // A shine like that of wax.
    let half_way = normalize(view + g.sun_dir.xyz);
    let n_dot_l = max(dot(n, g.sun_dir.xyz), 0.0);
    let n_dot_v = max(dot(n, view), 0.05);
    // One that shows a pixel or two would flash as it turns.
    let alpha = min(0.22 + 12.0 * widened(looks_away(distance(g.eye.xyz, in.world))) * g.right.w, 0.6);
    color = color + sun * (n_dot_l * ggx_d(n, half_way, alpha) * smith_v(n_dot_l, n_dot_v, alpha)
        * schlick(vec3<f32>(0.035), dot(view, half_way)).g * along);
    return hazed(color, in.world);
}

@fragment
fn fs_blade(in: BladeOut) -> @location(0) vec4<f32> {
    return vec4<f32>(stored(blade_color(in), in.clip.xy), 1.0);
}

struct SmallBladeOut {
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) color: vec3<f32>,
};

// A blade that is few pixels wide is lit where its vertices are.
@vertex
fn vs_blade_small(@builtin(vertex_index) index: u32, in: BladeIn) -> SmallBladeOut {
    let blade = blade_out(index, in);
    return SmallBladeOut(blade.clip, blade_color(blade));
}

@fragment
fn fs_blade_small(in: SmallBladeOut) -> @location(0) vec4<f32> {
    return vec4<f32>(stored(in.color, in.clip.xy), 1.0);
}

// ---- Sprites ------------------------------------------------------------------------------------

struct SpriteOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs_sprite(
    @builtin(vertex_index) index: u32,
    @location(0) at: vec4<f32>,
    @location(1) color: vec4<f32>,
) -> SpriteOut {
    let uv = vec2<f32>(f32(index & 1u), f32(index / 2u)) * 2.0 - 1.0;
    let dist = max(length(g.eye.xyz - at.xyz), 0.01);
    // Pulled towards the eye, so the disc clears the surface it sits on.
    let toward = select(min(at.w * 0.6, dist * 0.5), at.w * 0.6, is_parallel());
    let shrink = select(1.0 - toward / dist, 1.0, is_parallel());
    let pos = at.xyz + toward_eye(at.xyz) * toward
        + (normalize(g.right.xyz) * uv.x + normalize(g.up.xyz) * uv.y) * at.w * shrink;
    // Fade out before a sprite can fill the view of a camera passing through it.
    let near = select(smoothstep(at.w * 0.8, at.w * 0.8 + 1.5, dist), 1.0, is_parallel());
    var rgb = color.rgb;
    if (color.a > 0.0) {
        let up = vec3<f32>(0.0, 1.0, 0.0);
        let sun = g.sun_color.rgb * (sunlight(at.xyz, up, -1.0) * 0.55 / PI);
        let even = surrounding(at.xyz, up, up, up, Indirect(vec3<f32>(0.0), 1.0));
        rgb = rgb * select(sun + even, vec3<f32>(1.0), is_flat()) * color.a;
    }
    var out: SpriteOut;
    out.clip = g.view_proj * vec4<f32>(pos, 1.0);
    out.uv = uv;
    out.color = vec4<f32>(rgb, color.a) * near;
    return out;
}

// Premultiplied: without cover it adds light.
@fragment
fn fs_sprite(in: SpriteOut) -> @location(0) vec4<f32> {
    let fall = clamp(1.0 - dot(in.uv, in.uv), 0.0, 1.0);
    return in.color * (fall * fall);
}

// ---- Sky ----------------------------------------------------------------------------------------

struct SkyOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) ray: vec3<f32>,
};

@vertex
fn vs_sky(@builtin(vertex_index) index: u32) -> SkyOut {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u)) * 2.0 - 1.0;
    var out: SkyOut;
    // Depth is reversed and infinite, so zero is behind everything.
    out.clip = vec4<f32>(uv, 0.0, 1.0);
    out.ray = g.forward.xyz;
    if (!is_parallel()) {
        out.ray = out.ray + g.right.xyz * (uv.x - g.shift.x) + g.up.xyz * (uv.y - g.shift.y);
    }
    return out;
}

// A number by chance for each cell, from 0 to 1 (Jarzynski and Olano 2020).
fn by_chance(cell: vec3<i32>) -> vec4<f32> {
    var v = vec4<u32>(vec3<u32>(cell + 4096), 7u) * 1664525u + 1013904223u;
    v = v + v.yzxy * v.wxyz;
    v = v ^ (v >> vec4<u32>(16u));
    v = v + v.yzxy * v.wxyz;
    return vec4<f32>(v >> vec4<u32>(8u)) / 16777216.0;
}

// The light of the stars that one sees with bare eyes, about 9000 of them all around. They are points, so each
// spreads its light over a pixel or two however large the picture is. They lie as by chance alone: there are
// many more cells than stars, which can be anywhere in theirs. Those dimmer than `least` do not show.
fn stars(dir: vec3<f32>, least: f32) -> vec3<f32> {
    let side = 88.0;
    let each = 9000.0 / (4.0 * PI * side * side);
    // The side of a cube around the eye, and the place on it.
    let far = abs(dir);
    var face = 0;
    var at = dir.yz / far.x;
    if (far.y > far.x && far.y >= far.z) {
        face = 1;
        at = dir.xz / far.y;
    } else if (far.z > far.x) {
        face = 2;
        at = dir.xy / far.z;
    }
    let front = dir[face] > 0.0;
    let spread = max(g.right.w * 0.8, 0.0004);
    var light = vec3<f32>(0.0);
    let cell = floor(at * side - 0.5);
    for (var i = 0; i < 4; i = i + 1) {
        let c = cell + vec2<f32>(f32(i & 1), f32(i >> 1u));
        let dice = by_chance(vec3<i32>(vec2<i32>(c), face * 2 + i32(front)));
        let place = (c + dice.xy) / side;
        // Cells far from the middle of a side look smaller, and so fewer have one.
        let long = 1.0 + dot(place, place);
        let few = each / (long * sqrt(long));
        if (dice.z >= few) {
            continue;
        }
        var to = vec3<f32>(select(-1.0, 1.0, front), place);
        if (face == 1) {
            to = to.yxz;
        } else if (face == 2) {
            to = to.yzx;
        }
        let off = distance(normalize(to), dir) / spread;
        if (off > 3.0) {
            continue;
        }
        // With each magnitude, which is 2.5 times as dim, there are 3.2 times as many, as in the real sky.
        let bright = 0.008 * pow(max(dice.z / few, 1e-4), -0.787);
        let warm = mix(vec3<f32>(1.0, 0.78, 0.6), vec3<f32>(0.72, 0.84, 1.0), dice.w);
        light = light + warm * (bright * smoothstep(0.7, 1.4, bright / least) * exp(-off * off));
    }
    // One that covers more of the picture gives each part of it less.
    let share = 0.0006 / spread;
    return light * share * share * g.glow.w;
}

// How many times as bright the moon looks at night.
const MOONSHINE: f32 = 9.0;

// The face of the moon at this place on it, from -1 to 1 across and up, seen `wide` pixels wide. It is below the
// tables of the sky, and beside it smaller ones, which do not flicker when they are far away.
fn moon_face(at: vec2<f32>, wide: f32) -> f32 {
    let size = vec2<f32>(textureDimensions(panorama));
    let level = clamp(floor(log2(128.0 / max(wide, 1.0)) + 0.5), 0.0, 4.0);
    let side = 128.0 * exp2(-level);
    let corner = vec2<f32>(select(128.0, 0.0, level < 0.5),
        2.0 * SEEN.y + select(128.0 - 2.0 * side, 0.0, level < 0.5));
    let place = clamp((0.5 + 0.5 * vec2<f32>(at.x, -at.y)) * side, vec2<f32>(0.5), vec2<f32>(side - 0.5));
    return textureSampleLevel(panorama, tiled, (corner + place) / size, 0.0).r;
}

// Its light, with how much of the pixel it covers. `edge` is how wide that is.
fn moon(dir: vec3<f32>, edge: f32) -> vec4<f32> {
    let toward = g.moon[0].xyz;
    let half = g.moon[0].w;
    let off = distance(dir, toward);
    if (half <= 0.0 || off > half + edge) {
        return vec4<f32>(0.0);
    }
    let side = normalize(cross(toward, vec3<f32>(0.0, 1.0, 1e-4)));
    let up = cross(side, toward);
    var at = vec2<f32>(dot(dir, side), dot(dir, up)) / half;
    at = at / max(length(at), 1.0);
    let front = sqrt(max(1.0 - dot(at, at), 0.0));
    // Its dust sends light back the way it came, so that a full one is as bright at its edge as in the middle.
    var lit = 1.0;
    if (g.moon[1].w < 0.5) {
        let sun = select(g.moon[2].xyz, g.sun_dir.xyz, g.moon[4].w < 0.5);
        let high = max(dot(side * at.x + up * at.y - toward * front, sun), 0.0);
        lit = 2.0 * high / max(high + front, 1e-3);
    }
    let face = g.moon[1].rgb * (moon_face(at, 2.0 * half / edge) * lit);
    return vec4<f32>(face, 1.0 - smoothstep(half - edge, half + edge, off));
}

@fragment
fn fs_sky(in: SkyOut) -> @location(0) vec4<f32> {
    let dir = normalize(in.ray);
    if (g.surround.w > 0.5) {
        let to = turned(dir);
        let edge = 0.5 / f32(textureDimensions(panorama).y);
        let at = vec2<f32>(atan2(to.z, to.x) / (2.0 * PI) + 0.5,
            clamp(0.5 - asin(clamp(to.y, -1.0, 1.0)) / PI, edge, 1.0 - edge));
        let light = textureSampleLevel(panorama, tiled, at, 0.0).rgb * g.surround.z;
        let mist = mist_at(g.eye.xyz + dir * 2.0 * MIST_FAR);
        return vec4<f32>(stored(light * mist.a + mist.rgb, in.clip.xy), 1.0);
    }
    let sky = air(dir);
    var shown = sky.rgb;
    var cover = 0.0;
    if (!has_clouds() && g.cloud.w > 0.0 && dir.y > 0.015) {
        // Noise on a curved shell, which bounds foreshortening near the horizon.
        let k = 1.0 / (dir.y + 0.16);
        let at = dir.xz * k;
        let drift = g.air.yz * 0.0012 * g.eye.w;
        let stretch = vec2<f32>(0.060, 0.105);
        let shape = textureSampleLevel(noise, tiled, at * stretch + drift, 1.0).r;
        let curl = textureSampleLevel(noise, tiled,
            at * vec2<f32>(0.17, 0.26) + drift * 1.7 + shape * 0.05, 1.0).r;
        let wisp = textureSampleLevel(noise, tiled, at * vec2<f32>(0.42, 0.66) + drift * 2.3, 0.0).r;
        let toward = g.sun_dir.xz / max(length(g.sun_dir.xz), 0.01) * 0.012;
        let lit_side = textureSampleLevel(noise, tiled, at * stretch + drift + toward, 1.0).r;
        let mass = shape * 0.62 + curl * 0.28 + wisp * 0.10;
        let edge = 0.78 - 0.6 * g.cloud.w;
        cover = smoothstep(edge, edge + 0.24, mass) * smoothstep(0.015, 0.16, dir.y);
        let bright = clamp(0.80 + (shape - lit_side) * 4.0, 0.45, 1.1);
        shown = mix(shown, cloud(sky.a) * bright,
            cover * 0.78);
    }
    var color = to_linear(shown);
    var through = 1.0 - 0.9 * cover;
    var face = vec4<f32>(0.0);
    if (is_computed() && dir.y > -g.below.w) {
        face = moon(dir, max(g.right.w, 0.0002));
        // Eyes and film that are used to the dark see it as something that shines, by day it is as bright as a cloud.
        let day = 100.0 * dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
        let dark = 1.0 / (1.0 + day * day);
        color = color + face.rgb * (face.a * through * (1.0 + MOONSHINE * dark));
    }
    if (is_computed() && g.glow.w > 0.0 && dir.y > -g.below.w) {
        // Eyes see fewer of them the brighter the sky is: those of magnitude 6 in a dark night, and with the sun six
        // degrees below the horizon those of magnitude 1. Low down the air takes most of them.
        let least = 1.3 * pow(max(dot(color, vec3<f32>(0.2126, 0.7152, 0.0722)), 1e-8) / 5e-5, 0.6);
        if (least < 16.0) {
            // None shine through the dark part of the moon.
            color = color + stars(dir, least) * (smoothstep(0.0, 0.25, dir.y) * through * (1.0 - face.a));
        }
    }
    if (has_clouds()) {
        var clouds: vec4<f32>;
        if (g.clouds[4].z > 0.0) {
            // Not where the pixel is, which moves a little when pictures add up.
            let ndc = vec2<f32>(dot(dir, g.right.xyz) / dot(g.right.xyz, g.right.xyz),
                -dot(dir, g.up.xyz) / dot(g.up.xyz, g.up.xyz)) / dot(dir, g.forward.xyz);
            clouds = textureSampleLevel(cloud_look, clamped, ndc * 0.5 + 0.5, 0.0);
        } else {
            clouds = clouds_along(dir);
        }
        color = color * clouds.a + clouds.rgb;
        through = clouds.a;
    }

    if (is_computed()) {
        // As large as it is. The land hides it.
        let off = distance(dir, select(g.sun_dir.xyz, g.moon[2].xyz, g.moon[4].w > 0.5));
        let edge = max(g.right.w, 0.0002);
        let disc = 1.0 - smoothstep(g.haze.w - edge, g.haze.w + edge, off);
        let rim = sqrt(max(1.0 - off * off / (g.haze.w * g.haze.w), 0.0));
        let above = f32(dir.y > -g.below.w);
        color = color + g.moon[4].rgb * (disc * above * (0.4 + 0.6 * rim) * through);
    } else if (g.sun_color.w > 0.0) {
        // The disc is larger than life. Its light is what the bloom picks up.
        let off = distance(dir, g.sun_dir.xyz);
        let edge = max(g.right.w * 1.5, 0.0004);
        let disc = 1.0 - smoothstep(0.0227 - edge, 0.0227 + edge, off);
        let corona = pow(clamp(1.0 - off / 0.16, 0.0, 1.0), 3.0);
        let core = to_linear(mix(g.glow.rgb, vec3<f32>(1.0), 0.6)) * g.sun_color.w;
        color = color + core * (disc + corona * 0.06) * (1.0 - 0.75 * cover);
    }
    let mist = mist_at(g.eye.xyz + dir * 2.0 * MIST_FAR);
    return vec4<f32>(stored(color * mist.a + mist.rgb, in.clip.xy), 1.0);
}
