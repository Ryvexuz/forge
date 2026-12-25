// Light that reaches a surface, and what a surface does with it. Shared by everything in the scene
// pass.
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var clamped: sampler;
@group(0) @binding(2) var tiled: sampler;
@group(0) @binding(3) var shadow_cmp: sampler_comparison;
@group(0) @binding(4) var shadows: texture_depth_2d_array;
@group(0) @binding(5) var noise: texture_2d<f32>;
@group(0) @binding(6) var split_sum: texture_2d<f32>;
@group(0) @binding(7) var occlusion: texture_2d<f32>;
@group(0) @binding(8) var mirror_cube: texture_cube<f32>;   // rougher in each level
@group(0) @binding(9) var matte_cube: texture_cube<f32>;
@group(0) @binding(10) var behind: texture_2d<f32>;         // the scene without what lets light through
@group(0) @binding(11) var panorama: texture_2d<f32>;

@group(1) @binding(3) var volume: texture_3d<f32>;

const PI: f32 = 3.14159265;

// ---- Air ----------------------------------------------------------------------------------------

// A world direction in the space of the panorama.
fn turned(dir: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(g.surround.x * dir.x - g.surround.y * dir.z, dir.y,
        g.surround.y * dir.x + g.surround.x * dir.z);
}

// The surroundings as a mirror of the given roughness shows them, and in alpha how much of that
// is the ground below the horizon, whose light is not in it.
fn mirrored(dir: vec3<f32>, roughness: f32) -> vec4<f32> {
    let level = clamp(roughness, 0.0, 1.0) * f32(textureNumLevels(mirror_cube) - 1u);
    let light = textureSampleLevel(mirror_cube, clamped, turned(dir), level);
    return vec4<f32>(light.rgb * g.surround.z, light.a);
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
    let dir = ray / max(dist, 0.001);
    if (g.surround.w > 0.5) {
        return mix(color, mirrored(dir, 0.6).rgb, amount);
    }
    return mix(color, to_linear(air(dir).rgb), amount);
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
    let light = textureSampleLevel(matte_cube, clamped, turned(dir), 0.0);
    return (light.rgb * (g.surround.z * open) + g.ground.rgb * light.a) * g.ground.w;
}

// The surroundings as a mirror of the given roughness would show them.
fn reflected(dir: vec3<f32>, roughness: f32, open: f32) -> vec3<f32> {
    let light = mirrored(dir, roughness);
    return (light.rgb * open + g.ground.rgb * light.a) * g.ground.w;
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
// The same terms as domains/render/render/shaders/pbr.wgsl, and on top of them the light that
// bounces between the facets of a rough surface (Fdez-Agüera 2019, Turquin 2019).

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

// Reflection at an angle, from that head on and that at grazing incidence.
fn schlick_to(f0: vec3<f32>, f90: f32, cosine: f32) -> vec3<f32> {
    let x = clamp(1.0 - cosine, 0.0, 1.0);
    let x2 = x * x;
    return f0 + (f90 - f0) * (x2 * x2 * x);
}

fn schlick(f0: vec3<f32>, cosine: f32) -> vec3<f32> {
    return schlick_to(f0, 1.0, cosine);
}

// Scale and bias on F0 for light from everywhere, and the share that fibres reflect.
fn split_at(roughness: f32, n_dot_v: f32) -> vec3<f32> {
    return textureSampleLevel(split_sum, clamped,
        vec2<f32>(roughness, n_dot_v) * (31.0 / 32.0) + 0.5 / 32.0, 0.0).rgb;
}

// How much brighter a highlight is than one bounce off the facets makes it.
fn regained(f0: vec3<f32>, table: vec2<f32>) -> vec3<f32> {
    return 1.0 + f0 * (1.0 / max(table.x + table.y, 0.05) - 1.0);
}

// Share of even light that leaves after more than one bounce.
fn scattered_again(f0: vec3<f32>, table: vec2<f32>) -> vec3<f32> {
    let lost = 1.0 - table.x - table.y;
    let mean = f0 + (1.0 - f0) / 21.0;
    return (f0 * table.x + table.y) * mean * lost / (1.0 - mean * lost);
}

// Crevices shut out reflections sooner than the wide light on matte surfaces (Lagarde and de
// Rousiers 2014).
fn narrowed(n_dot_v: f32, open: f32, roughness: f32) -> f32 {
    return clamp(pow(n_dot_v + open, exp2(-16.0 * roughness - 1.0)) - 1.0 + open, 0.0, 1.0);
}

struct Lit {
    normal: vec3<f32>,
    view: vec3<f32>,
    n_dot_v: f32,
    albedo: vec3<f32>,
    f0: vec3<f32>,
    f90: f32,
    alpha: f32,
};

// Radiance towards the eye per unit of irradiance from `l`. `boost` comes from `regained`.
fn reflect_light(s: Lit, l: vec3<f32>, boost: vec3<f32>) -> vec3<f32> {
    let n_dot_l = dot(s.normal, l);
    if (n_dot_l <= 0.0) {
        return vec3<f32>(0.0);
    }
    let h = normalize(l + s.view);
    let f = schlick_to(s.f0, s.f90, abs(dot(s.view, h)));
    let shine = ggx_d(clamp(dot(s.normal, h), 0.0, 1.0), s.alpha)
        * smith_v(n_dot_l, s.n_dot_v, s.alpha);
    return ((1.0 - f) * s.albedo / PI + f * boost * shine) * n_dot_l;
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
