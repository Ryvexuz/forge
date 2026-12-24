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

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var clamped: sampler;
@group(0) @binding(2) var tiled: sampler;
@group(0) @binding(3) var shadow_cmp: sampler_comparison;
@group(0) @binding(4) var shadows: texture_depth_2d_array;
@group(0) @binding(5) var noise: texture_2d<f32>;
@group(0) @binding(6) var split_sum: texture_2d<f32>;
@group(0) @binding(7) var occlusion: texture_2d<f32>;

@group(1) @binding(0) var<storage, read> materials: array<Material>;
@group(1) @binding(1) var colors: texture_2d_array<f32>;
@group(1) @binding(2) var details: texture_2d_array<f32>;
@group(1) @binding(3) var volume: texture_3d<f32>;

const PI: f32 = 3.14159265;

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(2.2));
}

// ---- Air ----------------------------------------------------------------------------------------

// Cloudless sky along a unit direction in display space. Alpha is the scatter towards the sun.
fn air(dir: vec3<f32>) -> vec4<f32> {
    let y = dir.y;
    let mu = dot(dir, g.sun_dir.xyz);
    let r = y * select(2.6, 9.0, y >= 0.0);
    var band = 1.0 / (1.0 + r * r);
    band = band * band;
    let thin = 1.0 - max(y, 0.0);
    let above = mix(g.zenith.rgb, g.horizon.rgb, thin * thin * thin);
    let base = select(g.below.rgb, above, y >= 0.0);
    let half_mu = 0.5 + 0.5 * mu;
    let scatter = half_mu * half_mu * half_mu * half_mu;
    let m2 = max(mu, 0.0) * max(mu, 0.0);
    let m8 = m2 * m2 * m2 * m2;
    let m16 = m8 * m8;
    let m64 = m16 * m16 * m16 * m16;
    let warm = g.glow.w * (scatter * (0.20 + 0.45 * band) + 0.20 * m8 + 0.30 * m64);
    return vec4<f32>(mix(mix(base, g.haze.rgb, band), g.glow.rgb, clamp(warm, 0.0, 1.0)), scatter);
}

// Fades a lit colour into the sky behind it, so far ground meets the horizon without an edge.
fn hazed(color: vec3<f32>, pos: vec3<f32>) -> vec3<f32> {
    let ray = pos - g.eye.xyz;
    let dist = length(ray);
    let x = max(dist - g.fog.x, 0.0) * g.fog.y;
    let thick = 1.0 - exp(-1.15 * x - 0.55 * x * x);
    let amount = g.fog.z * thick / (1.0 + g.fog.w * max(pos.y - g.air.x, 0.0));
    if (amount < 0.002) {
        return color;
    }
    return mix(color, to_linear(air(ray / max(dist, 0.001)).rgb), amount);
}

// ---- Shadows ------------------------------------------------------------------------------------

// A tent over five by five texels in nine bilinear fetches. It moves smoothly under the receiver,
// so edges stay soft without noise.
fn shadow_tent(at: vec2<f32>, depth: f32, layer: i32) -> f32 {
    let size = 1.0 / g.texels.w;
    let uv = at * size;
    let base = floor(uv + 0.5);
    let f = uv + 0.5 - base;
    let origin = (base - 0.5) * g.texels.w;
    let w0 = 4.0 - 3.0 * f;
    let w2 = 1.0 + 3.0 * f;
    let o0 = ((3.0 - 2.0 * f) / w0 - 2.0) * g.texels.w;
    let o1 = ((3.0 + f) / 7.0) * g.texels.w;
    let o2 = (f / w2 + 2.0) * g.texels.w;
    var wx = array<f32, 3>(w0.x, 7.0, w2.x);
    var wy = array<f32, 3>(w0.y, 7.0, w2.y);
    var ox = array<f32, 3>(o0.x, o1.x, o2.x);
    var oy = array<f32, 3>(o0.y, o1.y, o2.y);
    var lit = 0.0;
    for (var j = 0; j < 3; j = j + 1) {
        for (var i = 0; i < 3; i = i + 1) {
            let tap = origin + vec2<f32>(ox[i], oy[j]);
            lit = lit + wx[i] * wy[j]
                * textureSampleCompareLevel(shadows, shadow_cmp, tap, layer, depth);
        }
    }
    return lit / 144.0;
}

// Share of the sun that reaches a point. The finest cascade that holds the point decides, and
// neighbouring cascades blend over a narrow border.
fn sunlight(pos: vec3<f32>, normal: vec3<f32>) -> f32 {
    let cosine = clamp(dot(normal, g.sun_dir.xyz), 0.0, 1.0);
    let lift = 1.2 + 2.6 * sqrt(1.0 - cosine * cosine);
    var lit = 0.0;
    var open = 1.0;
    for (var i = 0; i < 3; i = i + 1) {
        let at = (g.shadow[i] * vec4<f32>(pos + normal * (g.texels[i] * lift), 1.0)).xyz;
        let border = min(min(at.x, 1.0 - at.x), min(at.y, 1.0 - at.y));
        if (border > 0.005 && at.z < 1.0) {
            let weight = open * smoothstep(0.005, 0.045, border);
            lit = lit + weight * shadow_tent(at.xy, at.z, i);
            open = open - weight;
            if (open < 0.01) {
                break;
            }
        }
    }
    return lit + open;
}

// The same from a single fetch, for things too small to show a soft edge.
fn sunlight_at(pos: vec3<f32>) -> f32 {
    for (var i = 0; i < 3; i = i + 1) {
        let at = (g.shadow[i] * vec4<f32>(pos + g.sun_dir.xyz * (g.texels[i] * 1.5), 1.0)).xyz;
        if (min(min(at.x, 1.0 - at.x), min(at.y, 1.0 - at.y)) > 0.01 && at.z < 1.0) {
            return textureSampleCompareLevel(shadows, shadow_cmp, at.xy, i, at.z);
        }
    }
    return 1.0;
}

// ---- Ambient ------------------------------------------------------------------------------------

struct Indirect {
    bounce: vec3<f32>,
    open: f32,
};

fn baked(pos: vec3<f32>, normal: vec3<f32>) -> Indirect {
    var out: Indirect;
    out.bounce = vec3<f32>(0.0);
    out.open = 1.0;
    if (g.volume_size.w > 0.5) {
        // Half a cell off the surface keeps samples inside walls out of the blend.
        let cell = (pos - g.volume_origin.xyz) * g.volume_origin.w + normal * 0.5 + 0.5;
        let grid = textureSampleLevel(volume, clamped, cell / g.volume_size.xyz, 0.0);
        out.bounce = grid.rgb;
        out.open = grid.a;
    }
    return out;
}

// Light from the whole hemisphere around a direction, as reflected by a white surface.
fn hemisphere(dir: vec3<f32>, open: f32) -> vec3<f32> {
    let above = to_linear(mix(g.horizon.rgb, g.zenith.rgb, 0.45 * max(dir.y, 0.0)));
    return mix(g.ground.rgb, above * open, 0.5 + 0.5 * dir.y) * g.ground.w;
}

// The sky as a mirror of the given roughness would show it.
fn reflected(dir: vec3<f32>, roughness: f32, open: f32) -> vec3<f32> {
    let above = vec3<f32>(dir.x, abs(dir.y), dir.z);
    let sharp = to_linear(air(above).rgb) * g.ground.w * open;
    let edge = 0.03 + 0.5 * roughness;
    let ground = g.ground.rgb * g.ground.w;
    let mirror = mix(ground, sharp, smoothstep(-edge, edge, dir.y));
    return mix(mirror, hemisphere(dir, open), smoothstep(0.15, 0.95, roughness));
}

// Screen-space occlusion was found at half size. Taking only the texels at this depth keeps it
// from bleeding across edges.
fn crevices(clip: vec4<f32>, view_z: f32) -> f32 {
    if (g.finish.y <= 0.0) {
        return 1.0;
    }
    let limit = vec2<i32>(textureDimensions(occlusion)) - 1;
    let at = clip.xy * 0.5 - 0.5;
    let base = vec2<i32>(floor(at));
    let f = at - floor(at);
    var sum = 0.0;
    var total = 0.0;
    for (var i = 0; i < 4; i = i + 1) {
        let step = vec2<i32>(i & 1, i >> 1u);
        let texel = textureLoad(occlusion, clamp(base + step, vec2<i32>(0), limit), 0).rg;
        let near = select(1.0 - f, f, step == vec2<i32>(1));
        let gap = abs(texel.g - view_z) / (0.02 * view_z + 0.02);
        let weight = (near.x * near.y + 0.01) / (1.0 + gap * gap * gap);
        sum = sum + texel.r * weight;
        total = total + weight;
    }
    return mix(1.0, sum / max(total, 1e-5), g.finish.y);
}

// ---- Reflection ---------------------------------------------------------------------------------
// The same terms as domains/render/render/shaders/pbr.wgsl.

fn ggx_d(n_dot_h: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let d = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    return a2 / (PI * d * d);
}

fn smith_v(n_dot_l: f32, n_dot_v: f32, alpha: f32) -> f32 {
    let a2 = alpha * alpha;
    let lv = sqrt(n_dot_v * n_dot_v * (1.0 - a2) + a2);
    let ll = sqrt(n_dot_l * n_dot_l * (1.0 - a2) + a2);
    return 0.5 / max(n_dot_l * lv + n_dot_v * ll, 1e-7);
}

fn schlick(f0: vec3<f32>, cosine: f32) -> vec3<f32> {
    let x = clamp(1.0 - cosine, 0.0, 1.0);
    let x2 = x * x;
    return f0 + (1.0 - f0) * (x2 * x2 * x);
}

struct Lit {
    normal: vec3<f32>,
    view: vec3<f32>,
    n_dot_v: f32,
    albedo: vec3<f32>,
    f0: vec3<f32>,
    alpha: f32,
};

// Radiance towards the eye per unit of irradiance from `l`.
fn reflect_light(s: Lit, l: vec3<f32>) -> vec3<f32> {
    let n_dot_l = dot(s.normal, l);
    if (n_dot_l <= 0.0) {
        return vec3<f32>(0.0);
    }
    let h = normalize(l + s.view);
    let f = schlick(s.f0, abs(dot(s.view, h)));
    let shine = ggx_d(clamp(dot(s.normal, h), 0.0, 1.0), s.alpha)
        * smith_v(n_dot_l, s.n_dot_v, s.alpha);
    return ((1.0 - f) * s.albedo / PI + f * shine) * n_dot_l;
}

// Irradiance from one local light, and the direction towards it.
fn local_light(light: Light, pos: vec3<f32>) -> vec4<f32> {
    let d = light.position.xyz - pos;
    let dist2 = dot(d, d);
    let inv_range = 1.0 / light.position.w;
    let x = dist2 * inv_range * inv_range;
    let window = clamp(1.0 - x * x, 0.0, 1.0);
    let l = d / sqrt(max(dist2, 1e-6));
    let cone = clamp((dot(-l, light.axis.xyz) - light.color.w) * light.axis.w, 0.0, 1.0);
    return vec4<f32>(l, window * window * cone * cone / max(dist2, light.size.x * light.size.x));
}

// ---- Meshes -------------------------------------------------------------------------------------

struct MeshIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec2<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) row_x: vec4<f32>,
    @location(5) row_y: vec4<f32>,
    @location(6) row_z: vec4<f32>,
    @location(7) material: u32,
};

struct MeshOut {
    // The depth pass has to land on exactly the same values.
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) @interpolate(flat) material: u32,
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
    out.material = in.material;
    return out;
}

@vertex
fn vs_depth(in: MeshIn) -> @invariant @builtin(position) vec4<f32> {
    return g.view_proj * vec4<f32>(place(in), 1.0);
}

struct Texel {
    color: vec4<f32>,       // a: height
    detail: vec4<f32>,      // normal x and y, roughness, metalness
};

fn texel(layer: i32, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> Texel {
    var out: Texel;
    out.color = textureSampleGrad(colors, tiled, uv, layer, dx, dy);
    let d = textureSampleGrad(details, tiled, uv, layer, dx, dy);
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

    let to_eye = g.eye.xyz - in.world;
    let dist = length(to_eye);
    var s: Lit;
    s.view = to_eye / max(dist, 1e-4);
    // Meshes are drawn from both sides, so the normal turns towards the eye. Leaves keep theirs.
    let side = select(1.0, -1.0, dot(cross(at.pos_dy, at.pos_dx), vertex_normal)
        * dot(cross(at.pos_dy, at.pos_dx), s.view) < 0.0 && info.y <= 0.0);
    let base_normal = vertex_normal * side;
    s.normal = normalize(base_normal + look.bend);
    s.n_dot_v = max(dot(s.normal, s.view), 1e-3);
    let base = look.color * in.color.rgb;
    let metal = clamp(look.metalness, 0.0, 1.0);
    s.albedo = base * (1.0 - metal);
    s.f0 = mix(vec3<f32>(0.04), base, metal);
    // Normals that turn quickly across a pixel hold more highlight than one sample can catch, so
    // spread it instead of letting it sparkle (Tokuyoshi and Kaplanyan 2019).
    let nx = dpdx(s.normal);
    let ny = dpdy(s.normal);
    let spread = min(0.25 * (dot(nx, nx) + dot(ny, ny)), 0.18);
    let rough = clamp(look.roughness, 0.0, 1.0);
    s.alpha = max(sqrt(clamp(rough * rough * rough * rough + spread, 0.0, 1.0)), 1e-4);
    let roughness = sqrt(s.alpha);

    var lit = 0.0;
    let facing = dot(base_normal, g.sun_dir.xyz);
    let thin = info.y;
    if (facing > -0.05 || thin > 0.0) {
        lit = sunlight(in.world, base_normal * select(1.0, -1.0, facing < 0.0));
    }
    let sun = g.sun_color.rgb * lit;
    var color = sun * reflect_light(s, g.sun_dir.xyz);
    // Light through leaves is spread evenly and takes their colour twice.
    let behind = clamp(0.35 - 0.65 * dot(s.normal, g.sun_dir.xyz), 0.0, 1.0);
    color = color + sun * s.albedo * sqrt(max(base, vec3<f32>(0.0))) * (thin * behind / PI);
    for (var i = 0; i < i32(g.air.w); i = i + 1) {
        let light = local_light(g.lights[i], in.world);
        if (light.w > 0.0) {
            // A source with some size widens the highlight (Karis 2013). Dividing by the growth
            // keeps its energy.
            var wide = s;
            let away = distance(g.lights[i].position.xyz, in.world);
            wide.alpha = clamp(s.alpha + g.lights[i].size.x / (2.0 * away + 0.01), s.alpha, 1.0);
            color = color + g.lights[i].color.rgb * light.w * reflect_light(wide, light.xyz);
        }
    }

    let indirect = baked(in.world, base_normal);
    let open = in.color.a * look.cavity * crevices(in.clip, dot(-to_eye, g.forward.xyz));
    let fresnel = schlick(s.f0, s.n_dot_v);
    let around = hemisphere(s.normal, indirect.open) + indirect.bounce;
    color = color + s.albedo * (1.0 - fresnel) * around * open;
    let table = textureSampleLevel(split_sum, clamped,
        vec2<f32>(roughness, s.n_dot_v) * (31.0 / 32.0) + 0.5 / 32.0, 0.0).rg;
    // Crevices shut out reflections sooner than the wide light above (Lagarde and de Rousiers).
    let shut = clamp(pow(s.n_dot_v + open, exp2(-16.0 * roughness - 1.0)) - 1.0 + open, 0.0, 1.0);
    let mirror = reflected(reflect(-s.view, s.normal), roughness, indirect.open);
    color = color + mirror * (s.f0 * table.x + table.y) * shut;

    color = color + look.emissive * in.color.rgb;
    return vec4<f32>(stored(hazed(color, in.world) * info.z, in.clip.xy), info.z);
}

// ---- Grass --------------------------------------------------------------------------------------

struct BladeOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec3<f32>,
};

// A tapering blade of five vertices. It is lit at the root and the tip, which is ample for
// something a few pixels wide.
@vertex
fn vs_blade(
    @builtin(vertex_index) index: u32,
    @location(0) root: vec3<f32>,
    @location(1) shape: vec4<f32>,
    @location(2) tint: vec4<f32>,
) -> BladeOut {
    let along = f32(index / 2u) * 0.5;
    let edge = select(1.0, -1.0, (index & 1u) == 0u) * (1.0 - along);
    let to_eye = g.eye.xyz - root;
    let dist = length(to_eye);
    // Every blade has its own reach, so a meadow thins with distance instead of ending.
    let reach = 16.0 + 26.0 * fract(shape.x * 7.31 + shape.w * 3.17);
    if (dist > reach) {
        // Behind the far side of the clip volume, so nothing more is spent on it.
        var none: BladeOut;
        none.clip = vec4<f32>(0.0, 0.0, -1.0, 1.0);
        none.color = vec3<f32>(0.0);
        return none;
    }
    let grow = smoothstep(reach, reach * 0.72, dist);
    let yaw = shape.x * 6.2832;
    let across = vec3<f32>(cos(yaw), 0.0, sin(yaw));
    let tall = shape.y * grow;
    let gust = sin(g.eye.w * 1.7 + root.x * 0.35 + root.z * 0.22)
        + 0.5 * sin(g.eye.w * 3.9 + root.x * 1.3 - root.z * 0.9);
    let lean = vec3<f32>(-across.z, 0.0, across.x) * (shape.z * 2.0 - 1.0) * 0.6
        + vec3<f32>(g.air.y, 0.0, g.air.z) * (0.1 * gust + 0.05);
    // Never much thinner than a pixel, so far blades do not sparkle.
    let width = max(0.012 + 0.022 * shape.y, dist * g.right.w * 0.55) * step(0.001, grow);
    let bend = along * along;
    let pos = root + across * edge * width
        + vec3<f32>(lean.x * bend, along - 0.25 * bend * dot(lean, lean), lean.z * bend) * tall;

    let up = normalize(vec3<f32>(lean.x * along * 0.5, 1.0, lean.z * along * 0.5));
    let lit = sunlight_at(root + vec3<f32>(0.0, tall * 0.6, 0.0));
    let tip = tint.rgb * tint.rgb;
    let albedo = tip * mix(0.28, 1.0, along);
    let back = pow(max(dot(-to_eye / max(dist, 0.01), g.sun_dir.xyz), 0.0), 2.0);
    let indirect = baked(root, vec3<f32>(0.0, 1.0, 0.0));
    let sun = g.sun_color.rgb * (lit / PI)
        * (max(dot(up, g.sun_dir.xyz), 0.0) * 0.75 + back * along * 0.9) * (0.4 + 0.6 * along);
    var color = sun + (hemisphere(up, indirect.open) + indirect.bounce) * (0.45 + 0.55 * along);
    for (var i = 0; i < i32(g.air.w); i = i + 1) {
        let light = local_light(g.lights[i], root);
        color = color + g.lights[i].color.rgb * (light.w * (0.3 + 0.7 * max(light.y, 0.0)) / PI);
    }

    var out: BladeOut;
    out.clip = g.view_proj * vec4<f32>(pos, 1.0);
    out.color = hazed(color * albedo, pos);
    return out;
}

@fragment
fn fs_blade(in: BladeOut) -> @location(0) vec4<f32> {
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
    let ray = g.eye.xyz - at.xyz;
    let dist = max(length(ray), 0.01);
    // Pulled towards the eye, so the disc clears the surface it sits on.
    let toward = min(at.w * 0.6, dist * 0.5);
    let shrink = 1.0 - toward / dist;
    let pos = at.xyz + ray / dist * toward
        + (normalize(g.right.xyz) * uv.x + normalize(g.up.xyz) * uv.y) * at.w * shrink;
    // Fade out before a sprite can fill the view of a camera passing through it.
    let near = smoothstep(at.w * 0.8, at.w * 0.8 + 1.5, dist);
    var rgb = color.rgb;
    if (color.a > 0.0) {
        let up = vec3<f32>(0.0, 1.0, 0.0);
        let sun = g.sun_color.rgb * (sunlight(at.xyz, up) * 0.55 / PI);
        rgb = rgb * (sun + hemisphere(up, 1.0)) * color.a;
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
    out.ray = g.forward.xyz + g.right.xyz * uv.x + g.up.xyz * uv.y;
    return out;
}

@fragment
fn fs_sky(in: SkyOut) -> @location(0) vec4<f32> {
    let dir = normalize(in.ray);
    let sky = air(dir);
    var shown = sky.rgb;
    var cover = 0.0;
    if (g.cloud.w > 0.0 && dir.y > 0.015) {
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
        shown = mix(shown, mix(g.cloud.rgb, g.glow.rgb, 0.45 * sky.a * g.glow.w) * bright,
            cover * 0.78);
    }
    var color = to_linear(shown);

    if (g.sun_color.w > 0.0) {
        // The disc is larger than life. Its light is what the bloom picks up.
        let off = distance(dir, g.sun_dir.xyz);
        let edge = max(g.right.w * 1.5, 0.0004);
        let disc = 1.0 - smoothstep(0.0227 - edge, 0.0227 + edge, off);
        let corona = pow(clamp(1.0 - off / 0.16, 0.0, 1.0), 3.0);
        let core = to_linear(mix(g.glow.rgb, vec3<f32>(1.0), 0.6)) * g.sun_color.w;
        color = color + core * (disc + corona * 0.06) * (1.0 - 0.75 * cover);
    }
    return vec4<f32>(stored(color, in.clip.xy), 1.0);
}
