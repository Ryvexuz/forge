// Models with glTF materials. A pipeline is made for each set of features, so a plain material
// does not pay for the others.
override features: u32 = 0u;
const RELIEF: u32 = 1u;         // has a normal map
const TANGENTS: u32 = 2u;       // and tangents to go with it
const BLENDED: u32 = 4u;
const UNLIT: u32 = 8u;
const COAT: u32 = 16u;
const SHEEN: u32 = 32u;
const GRAIN: u32 = 64u;
const FILM: u32 = 128u;
const THROUGH: u32 = 256u;
const LEAF: u32 = 512u;         // scatters light to its other side
const FLAT: u32 = 1024u;        // a picture of something that is not flat
const GRAPH: u32 = 2048u;       // made of nodes, see graph.wgsl
// Maps that a material has. Those that it lacks are white, and need not be read.
const METAL_ROUGH: u32 = 4096u;
const OCCLUSION: u32 = 8192u;
const EMISSIVE: u32 = 16384u;
const SPECULAR: u32 = 32768u;
const SPECULAR_COLOR: u32 = 65536u;
const SMOOTH: u32 = 131072u;    // so much so that it has rays of its own for what it mirrors, see glance.wgsl
// Both sides of a triangle are its front.
const TWINS: u32 = 262144u;

fn has(feature: u32) -> bool {
    return (features & feature) != 0u;
}

@group(2) @binding(0) var<uniform> finish: Finish;
@group(2) @binding(1) var base_map: texture_2d<f32>;
@group(2) @binding(2) var metal_rough_map: texture_2d<f32>;
@group(2) @binding(3) var normal_map: texture_2d<f32>;
@group(2) @binding(4) var occlusion_map: texture_2d<f32>;
@group(2) @binding(5) var emissive_map: texture_2d<f32>;
@group(2) @binding(6) var specular_map: texture_2d<f32>;
@group(2) @binding(7) var specular_color_map: texture_2d<f32>;
@group(2) @binding(8) var coat_map: texture_2d<f32>;
@group(2) @binding(9) var coat_rough_map: texture_2d<f32>;
@group(2) @binding(10) var coat_normal_map: texture_2d<f32>;
@group(2) @binding(11) var sheen_map: texture_2d<f32>;
@group(2) @binding(12) var sheen_rough_map: texture_2d<f32>;
@group(2) @binding(13) var through_map: texture_2d<f32>;
@group(2) @binding(14) var thickness_map: texture_2d<f32>;
@group(2) @binding(15) var grain_map: texture_2d<f32>;
@group(2) @binding(16) var film_map: texture_2d<f32>;
@group(2) @binding(17) var film_thickness_map: texture_2d<f32>;
@group(2) @binding(18) var leaf_map: texture_2d<f32>;
@group(2) @binding(19) var leaf_color_map: texture_2d<f32>;
@group(2) @binding(20) var base_way: sampler;
@group(2) @binding(21) var metal_rough_way: sampler;
@group(2) @binding(22) var normal_way: sampler;
@group(2) @binding(23) var occlusion_way: sampler;
@group(2) @binding(24) var emissive_way: sampler;
@group(2) @binding(25) var specular_way: sampler;
@group(2) @binding(26) var specular_color_way: sampler;
@group(2) @binding(27) var coat_way: sampler;
@group(2) @binding(28) var coat_rough_way: sampler;
@group(2) @binding(29) var coat_normal_way: sampler;
@group(2) @binding(30) var sheen_way: sampler;
@group(2) @binding(31) var sheen_rough_way: sampler;
@group(2) @binding(32) var through_way: sampler;
@group(2) @binding(33) var thickness_way: sampler;
@group(2) @binding(34) var grain_way: sampler;
@group(2) @binding(35) var film_way: sampler;
@group(2) @binding(36) var film_thickness_way: sampler;
@group(2) @binding(37) var leaf_way: sampler;
@group(2) @binding(38) var leaf_color_way: sampler;

struct ModelIn {
    @location(0) pos: vec3<f32>,
    @location(1) frame: vec2<u32>,
    @location(2) uv: vec4<f32>,
    @location(3) color: vec4<f32>,
    @location(4) row_x: vec4<f32>,
    @location(5) row_y: vec4<f32>,
    @location(6) row_z: vec4<f32>,
    @location(7) tint: vec4<f32>,       // w: the layers of decals that it takes
    @location(8) glow: vec4<f32>,       // light, or a plant when w is above zero, see sway.wgsl
};

struct ModelOut {
    // The depth pass has to land on exactly the same values.
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    // At an outline the middle of a pixel can lie beside the triangle. Taken there, a normal would turn away
    // from the eye, and mirror the sky.
    @location(1) @interpolate(perspective, centroid) normal: vec3<f32>,
    @location(2) @interpolate(perspective, centroid) tangent: vec4<f32>,
    @location(3) uv: vec4<f32>,
    @location(4) color: vec4<f32>,
    @location(5) @interpolate(flat) scale: f32,
    @location(6) @interpolate(flat) glow: vec3<f32>,
    @location(7) @interpolate(flat) takes: u32,     // and above the first eight bits what tells it from others
    // Only nodes ask for these.
    @location(8) local: vec3<f32>,
    @location(9) @interpolate(flat) origin: vec3<f32>,
    @location(10) @interpolate(flat) tint: vec3<f32>,
};

fn place(pos: vec3<f32>, x: vec4<f32>, y: vec4<f32>, z: vec4<f32>) -> vec3<f32> {
    let p = vec4<f32>(pos, 1.0);
    return vec3<f32>(dot(x, p), dot(y, p), dot(z, p));
}

@vertex
fn vs_model(in: ModelIn) -> ModelOut {
    let base = vec3<f32>(in.row_x.w, in.row_y.w, in.row_z.w);
    var world = swayed(place(in.pos, in.row_x, in.row_y, in.row_z), base, in.glow,
        vec3<f32>(g.eye.w, g.air.yz));
    let x = in.row_x.xyz;
    let y = in.row_y.xyz;
    let z = in.row_z.xyz;
    let n = unpack_direction(in.frame.x);
    let t = unpack_tangent(in.frame.y);
    let size = dot(x, cross(y, z));
    var out: ModelOut;
    // Rows of the cofactor matrix, which keeps normals upright under uneven scale.
    out.normal = normalize(vec3<f32>(dot(cross(y, z), n), dot(cross(z, x), n), dot(cross(x, y), n))
        * sign(size));
    out.tangent = vec4<f32>(normalize(vec3<f32>(dot(x, t.xyz), dot(y, t.xyz), dot(z, t.xyz))),
        t.w * sign(size));
    out.uv = in.uv;
    out.color = vec4<f32>(in.color.rgb * in.color.rgb * in.tint.rgb, in.color.a);
    out.scale = pow(abs(size), 1.0 / 3.0);
    out.glow = select(in.glow.rgb, vec3<f32>(0.0), in.glow.w > 0.0);
    thing = thing_of(in.glow);
    out.takes = u32(in.tint.a) | (thing << 8u);
    out.local = in.pos;
    out.origin = base;
    out.tint = in.tint.rgb;
    if (has(GRAPH)) {
        out.color = vec4<f32>(in.color.rgb * in.color.rgb, in.color.a);
        world = world + moved_by(in.uv, out.color, world, in.pos, base, out.normal, out.tangent,
            graph_eye(), g.eye.w);
    }
    out.clip = g.view_proj * vec4<f32>(world, 1.0);
    out.world = world;
    return out;
}

// ---- Layers -------------------------------------------------------------------------------------

// Spreads highlights that change faster than a pixel can show. As in scene.wgsl.
fn steady(rough: f32, n: vec3<f32>) -> f32 {
    let nx = dpdx(n);
    let ny = dpdy(n);
    let spread = min(0.25 * (dot(nx, nx) + dot(ny, ny)), 0.18);
    let r2 = rough * rough;
    return max(sqrt(clamp(r2 * r2 + spread, 0.0, 1.0)), 1e-4);
}

// Highlight that is stretched along the grain (Burley 2012, Heitz 2014).
fn grain_shine(s: Lit, l: vec3<f32>, h: vec3<f32>, t: vec3<f32>, b: vec3<f32>, along: f32,
    n_dot_l: f32) -> f32 {
    let f = vec3<f32>(dot(t, h) * s.alpha, dot(b, h) * along, dot(s.normal, h) * along * s.alpha);
    let a2 = along * s.alpha;
    let w2 = a2 / max(dot(f, f), 1e-12);
    let d = a2 * w2 * w2 / PI;
    let v = n_dot_l * length(vec3<f32>(along * dot(t, s.view), s.alpha * dot(b, s.view), s.n_dot_v));
    let m = s.n_dot_v * length(vec3<f32>(along * dot(t, l), s.alpha * dot(b, l), n_dot_l));
    return d * 0.5 / max(v + m, 1e-7);
}

// Fibres that stand up from cloth (Estevez and Kulla 2017, with Neubelt's visibility).
fn sheen_shine(n_dot_l: f32, n_dot_v: f32, n_dot_h: f32, rough: f32) -> f32 {
    let inv = 1.0 / max(rough * rough, 1e-3);
    let sin2 = max(1.0 - n_dot_h * n_dot_h, 0.0078125);
    let d = (2.0 + inv) * pow(sin2, inv * 0.5) / (2.0 * PI);
    return d / max(4.0 * (n_dot_l + n_dot_v - n_dot_l * n_dot_v), 1e-4);
}

// Colours of a thin film (Belcour and Barla 2017), as the glTF extension writes them.
fn film_color(eta: f32, cosine: f32, nanometres: f32, f0: vec3<f32>) -> vec3<f32> {
    // Without a film its index is that of air.
    let ior = mix(1.0, eta, smoothstep(0.0, 30.0, nanometres));
    let sin2 = (1.0 - cosine * cosine) / (ior * ior);
    if (sin2 >= 1.0) {
        return vec3<f32>(1.0);
    }
    let inside = sqrt(1.0 - sin2);
    let r0 = pow((ior - 1.0) / (ior + 1.0), 2.0);
    let r12 = schlick(vec3<f32>(r0), cosine).x;
    let t121 = 1.0 - r12;
    let below = (1.0 + sqrt(min(f0, vec3<f32>(0.9999)))) / (1.0 - sqrt(min(f0, vec3<f32>(0.9999))));
    let step = (below - ior) / (below + ior);
    let r23 = schlick(step * step, inside);
    let turn = select(0.0, PI, ior < 1.0) + PI
        + select(vec3<f32>(0.0), vec3<f32>(PI), below < vec3<f32>(ior));
    let path = 2.0 * ior * nanometres * inside;
    let r123 = clamp(r12 * r23, vec3<f32>(1e-5), vec3<f32>(0.9999));
    let rs = t121 * t121 * r23 / (1.0 - r123);
    var sum = r12 + rs;
    var c = rs - t121;
    let root = sqrt(r123);
    for (var m = 1; m <= 2; m = m + 1) {
        c = c * root;
        sum = sum + c * 2.0 * film_wave(f32(m) * path, f32(m) * turn);
    }
    return max(sum, vec3<f32>(0.0));
}

fn film_wave(path: f32, turn: vec3<f32>) -> vec3<f32> {
    let phase = 2.0 * PI * path * 1e-9;
    let val = vec3<f32>(5.4856e-13, 4.4201e-13, 5.2481e-13);
    let pos = vec3<f32>(1.6810e+06, 1.7953e+06, 2.2084e+06);
    let vars = vec3<f32>(4.3278e+09, 9.3046e+09, 6.6121e+09);
    var xyz = val * sqrt(2.0 * PI * vars) * cos(pos * phase + turn) * exp(-phase * phase * vars);
    xyz.x = xyz.x + 9.7470e-14 * sqrt(2.0 * PI * 4.5282e+09)
        * cos(2.2399e+06 * phase + turn.x) * exp(-4.5282e+09 * phase * phase);
    xyz = xyz / 1.0685e-7;
    return mat3x3<f32>(3.2404542, -0.9692660, 0.0556434, -1.5371385, 1.8760108, -0.2040259,
        -0.4985314, 0.0415560, 1.0572252) * xyz;
}

// The scene behind a surface, softened by its roughness. Four bilinear fetches make a cubic
// spline, without which the coarse levels would show as squares.
fn behind_at(uv: vec2<f32>, level: f32) -> vec4<f32> {
    let low = floor(level);
    return mix(behind_level(uv, low), behind_level(uv, low + 1.0), level - low);
}

fn behind_level(uv: vec2<f32>, wanted: f32) -> vec4<f32> {
    let level = min(wanted, f32(textureNumLevels(behind) - 1u));
    let size = vec2<f32>(textureDimensions(behind, i32(level)));
    let at = uv * size - 0.5;
    let f = fract(at);
    let base = floor(at) + 0.5;
    let f2 = f * f;
    let f3 = f2 * f;
    let w0 = (1.0 - 3.0 * f + 3.0 * f2 - f3) / 6.0;
    let w1 = (4.0 - 6.0 * f2 + 3.0 * f3) / 6.0;
    let w3 = f3 / 6.0;
    let g0 = w0 + w1;
    let g1 = 1.0 - g0;
    let p0 = (base - 1.0 + w1 / g0) / size;
    let p1 = (base + 1.0 + w3 / g1) / size;
    return g0.y * (g0.x * textureSampleLevel(behind, clamped, p0, level)
            + g1.x * textureSampleLevel(behind, clamped, vec2<f32>(p1.x, p0.y), level))
        + g1.y * (g0.x * textureSampleLevel(behind, clamped, vec2<f32>(p0.x, p1.y), level)
            + g1.x * textureSampleLevel(behind, clamped, p1, level));
}

// Light that the material gives off by itself. Nodes say that for themselves.
fn emitted(uv: vec4<f32>) -> vec3<f32> {
    if (has(GRAPH)) {
        return vec3<f32>(0.0);
    }
    var light = finish.emissive.rgb;
    if (has(EMISSIVE)) {
        light = light * textureSampleBias(emissive_map, emissive_way, map_at(finish.maps[4], uv), g.shift.w).rgb;
    }
    return light;
}

// Which way a normal map bends a surface that faces `smooth_normal`.
fn relief_of(in: ModelOut, smooth_normal: vec3<f32>, side: f32, uv: vec2<f32>, texel: vec3<f32>, scale: f32) -> vec3<f32> {
    if (has(TANGENTS)) {
        return bent(smooth_normal,
            Grid(in.tangent.xyz * side, cross(in.normal, in.tangent.xyz) * (in.tangent.w * side)), texel, scale);
    }
    return bent(smooth_normal, grid_from(in.world, uv, smooth_normal), texel, scale);
}

// Tells what a smooth surface wants to mirror, for one pixel in four.
@fragment
fn fs_glance(in: ModelOut, @builtin(front_facing) fore: bool) -> @location(0) vec4<u32> {
    let front = fore || has(TWINS);
    let base = finish.base * in.color
        * textureSampleBias(base_map, base_way, map_at(finish.maps[0], in.uv), g.shift.w);
    let side = on_this_side(in.normal, toward_eye(in.world), front);
    let smooth_normal = normalize(in.normal) * side;
    var normal = smooth_normal;
    var roughness = 0.0;
    var once = 0.0;
    let view = toward_eye(in.world);
    if (has(COAT)) {
        roughness = clamp(finish.coat.y * textureSampleBias(coat_rough_map, coat_rough_way,
            map_at(finish.maps[8], in.uv), g.shift.w).g, 0.0, 1.0);
        let uv = map_at(finish.maps[9], in.uv);
        let texel = textureSampleBias(coat_normal_map, coat_normal_way, uv, g.shift.w).rgb;
        let turned = relief_of(in, smooth_normal, side, uv, texel, finish.coat.z);
        normal = select(smooth_normal, turned, finish.coat.z != 0.0);
        roughness = sqrt(steady(roughness, normal));
        let table = split_at(roughness, clamp(dot(normal, view), 1e-3, 1.0)).xy;
        once = finish.coat.x * (0.04 * table.x + table.y);
    } else {
        var metal_rough = vec4<f32>(1.0);
        if (has(METAL_ROUGH)) {
            metal_rough = textureSampleBias(metal_rough_map, metal_rough_way, map_at(finish.maps[1], in.uv), g.shift.w);
        }
        if (has(RELIEF)) {
            let uv = map_at(finish.maps[2], in.uv);
            let texel = textureSampleBias(normal_map, normal_way, uv, g.shift.w).rgb;
            normal = relief_of(in, smooth_normal, side, uv, texel, finish.core.z);
        }
        let metal = clamp(finish.core.x * metal_rough.b, 0.0, 1.0);
        roughness = sqrt(steady(clamp(finish.core.y * metal_rough.g, 0.0, 1.0), normal));
        let table = split_at(roughness, clamp(dot(normal, view), 1e-3, 1.0)).xy;
        let plain = max(finish.specular.r, max(finish.specular.g, finish.specular.b)) * finish.specular.w;
        let f0 = mix(plain, max(base.r, max(base.g, base.b)), metal);
        once = f0 * table.x + mix(finish.specular.w, 1.0, metal) * table.y;
    }
    // Half as many pixels along each side bend normals twice as much from one to the next, so it looks rougher than in
    // the scene. What it looks for there has to match.
    let hidden = in.clip.z + fwidth(in.clip.z) + 0.01 * in.clip.z
        < textureLoad(nearest_stored, vec2<i32>(in.clip.xy), 0).r;
    if (hidden || base.a < finish.emissive.w || roughness > GLANCE_ROUGH || once < 0.015) {
        discard;
    }
    return vec4<u32>(pack_direction(smooth_normal), pack_direction(normal), bitcast<u32>(1.0 / in.clip.w),
        pack2x16float(vec2<f32>(roughness, once)));
}

// As `shown_in`, where a pass may have looked for it already.
fn shown_on(clip: vec4<f32>, pos: vec3<f32>, face: vec3<f32>, normal: vec3<f32>, dir: vec3<f32>, view: vec3<f32>,
    roughness: f32, once: vec3<f32>) -> Shown {
    if (!has(SMOOTH) || lacks(GLANCES)) {
        return shown_in(pos, face, dir, view, roughness, once);
    }
    let most = max(once.r, max(once.g, once.b));
    let found = glanced(clip, normal, roughness);
    let sharp = (1.0 - smoothstep(0.8 * GLANCE_ROUGH, GLANCE_ROUGH, roughness)) * smoothstep(0.015, 0.035, most);
    var out = Shown(Mirrored(found.rgb, found.w * sharp * g.mirrors.x, 1.0), Sighted(vec4<f32>(0.0), 0.0), 0.0);
    if (is_bounced() && out.scene.share < 1.0) {
        out.share = by_sight(roughness, most);
        if (out.share > 0.01) {
            out.sight = sighted(pos, face, dir, view);
        }
    }
    return out;
}

@fragment
fn fs_model(in: ModelOut, @builtin(front_facing) fore: bool) -> @location(0) vec4<f32> {
    let front = fore || has(TWINS);
    let side = on_this_side(in.normal, toward_eye(in.world), front);
    var glow = in.glow;
    var base = finish.base * in.color
        * textureSampleBias(base_map, base_way, map_at(finish.maps[0], in.uv), g.shift.w);
    var made: Graph;
    if (has(GRAPH)) {
        sharper = g.shift.w;
        thing = in.takes >> 8u;
        depths = g.sun_dir.w;
        sunward = g.sun_dir.xyz;
        let seen = seen_from(graph_eye(), in.world);
        made = graph_surface(At(in.uv.xy, in.uv.zw, in.color, in.world, in.local, in.origin,
            normalize(in.normal) * side, in.tangent, seen.xyz, seen.w, g.eye.w,
            select(0.0, 1.0, front)));
        base = vec4<f32>(max(made.color, vec3<f32>(0.0)) * in.tint, made.alpha);
        glow = glow + max(made.glow, vec3<f32>(0.0));
    }
    // The depth pass cuts the holes of everything else.
    if (has(THROUGH) && base.a < finish.emissive.w) {
        discard;
    }
    let alpha = select(1.0, clamp(base.a, 0.0, 1.0), has(BLENDED));
    // Where light passes through there is no surface for them to lie on.
    let bare = lacks(DECALS) || has(BLENDED) || has(THROUGH) || has(UNLIT);
    let dx = dpdx(in.world);
    let dy = dpdy(in.world);
    if (is_flat()) {
        if (!bare) {
            var m: Marked;
            m.base = base.rgb;
            m.normal = normalize(in.normal);
            m.glow = glow;
            mark(&m, in.world, dx, dy, m.normal * side, in.takes & 255u);
            base = vec4<f32>(m.base, base.a);
            glow = m.glow;
        }
        let own = base.rgb + glow + emitted(in.uv);
        return vec4<f32>(stored(own * alpha, in.clip.xy), alpha);
    }
    if (has(UNLIT)) {
        return vec4<f32>(stored(hazed(base.rgb + glow, in.world) * alpha, in.clip.xy), alpha);
    }

    let smooth_normal = normalize(in.normal) * side;
    let normal_uv = map_at(finish.maps[2], in.uv);
    var grid: Grid;
    if (has(TANGENTS)) {
        // Left as they are, because that is how normal maps are baked.
        grid = Grid(in.tangent.xyz * side, cross(in.normal, in.tangent.xyz) * (in.tangent.w * side));
    } else if (has(RELIEF) || has(GRAIN)) {
        grid = grid_from(in.world, normal_uv, smooth_normal);
    }
    var s: Lit;
    s.view = toward_eye(in.world);
    s.normal = smooth_normal;
    if (has(RELIEF)) {
        s.normal = bent(smooth_normal, grid,
            textureSampleBias(normal_map, normal_way, normal_uv, g.shift.w).rgb, finish.core.z);
    }
    if (has(GRAPH)) {
        s.normal = made.normal * inverseSqrt(max(dot(made.normal, made.normal), 1e-20));
    }
    s.n_dot_v = clamp(dot(s.normal, s.view), 1e-3, 1.0);

    var metal_rough = vec4<f32>(1.0);
    if (has(METAL_ROUGH)) {
        metal_rough = textureSampleBias(metal_rough_map, metal_rough_way,
            map_at(finish.maps[1], in.uv), g.shift.w);
    }
    var metal = clamp(finish.core.x * metal_rough.b, 0.0, 1.0);
    var rough = clamp(finish.core.y * metal_rough.g, 0.0, 1.0);
    if (has(GRAPH)) {
        metal = clamp(made.metallic, 0.0, 1.0);
        rough = clamp(made.roughness, 0.0, 1.0);
    }
    if (!bare) {
        var m = Marked(base.rgb, metal, rough, s.normal, glow);
        mark(&m, in.world, dx, dy, smooth_normal, in.takes & 255u);
        base = vec4<f32>(m.base, base.a);
        metal = clamp(m.metalness, 0.0, 1.0);
        rough = clamp(m.roughness, 0.0, 1.0);
        s.normal = m.normal;
        s.n_dot_v = clamp(dot(s.normal, s.view), 1e-3, 1.0);
        glow = m.glow;
    }
    glow = glow + emitted(in.uv);
    s.alpha = steady(rough, s.normal);
    let roughness = sqrt(s.alpha);
    var baked_open = 1.0;
    if (has(OCCLUSION)) {
        baked_open = mix(1.0, textureSampleBias(occlusion_map, occlusion_way,
            map_at(finish.maps[3], in.uv), g.shift.w).r, finish.core.w);
    }
    if (has(GRAPH)) {
        baked_open = clamp(made.occlusion, 0.0, 1.0);
    }
    var factor = finish.specular.w;
    if (has(SPECULAR)) {
        factor = factor * textureSampleBias(specular_map, specular_way,
            map_at(finish.maps[5], in.uv), g.shift.w).a;
    }
    var tint = finish.specular.rgb;
    if (has(SPECULAR_COLOR)) {
        tint = tint * textureSampleBias(specular_color_map, specular_color_way,
            map_at(finish.maps[6], in.uv), g.shift.w).rgb;
    }
    let plain_f0 = min(tint, vec3<f32>(1.0)) * factor;
    s.albedo = base.rgb * (1.0 - metal);
    s.f0 = mix(plain_f0, base.rgb, metal);
    s.f90 = mix(factor, 1.0, metal);

    if (has(FILM)) {
        let share = finish.film.x * textureSampleBias(film_map, film_way,
            map_at(finish.maps[15], in.uv), g.shift.w).r;
        let nanometres = mix(finish.film.z, finish.film.w, textureSampleBias(film_thickness_map,
            film_thickness_way, map_at(finish.maps[16], in.uv), g.shift.w).g);
        let colored = film_color(finish.film.y, s.n_dot_v, nanometres, s.f0);
        // The reflection head on that would look like this at the present angle.
        let x5 = pow(clamp(1.0 - s.n_dot_v, 0.0, 1.0), 5.0);
        let f0 = clamp((colored - x5) / max(1.0 - x5, 1e-3), vec3<f32>(0.0), vec3<f32>(1.0));
        s.f0 = mix(s.f0, f0, select(0.0, share, nanometres > 0.0));
    }

    var share_through = 0.0;
    // Of what is behind: its colour on the way through and how thick this is, held until the end.
    var beyond_held = vec2<u32>(0u);
    if (has(THROUGH)) {
        share_through = finish.through.w * textureSampleBias(through_map, through_way,
            map_at(finish.maps[12], in.uv), g.shift.w).r;
        let thickness = finish.body.x * in.scale * textureSampleBias(thickness_map, thickness_way,
            map_at(finish.maps[13], in.uv), g.shift.w).g;
        beyond_held = pack_color(s.albedo * share_through, thickness);
    }
    // What comes out of this side of the light that falls on the other.
    var leaf = vec3<f32>(0.0);
    if (has(LEAF)) {
        let share = finish.leaf.w * textureSampleBias(leaf_map, leaf_way, map_at(finish.maps[17], in.uv), g.shift.w).a;
        leaf = finish.leaf.rgb * textureSampleBias(leaf_color_map, leaf_color_way,
            map_at(finish.maps[18], in.uv), g.shift.w).rgb * (share * (1.0 - metal));
        s.albedo = s.albedo * (1.0 - share);
    }
    s.albedo = s.albedo * (1.0 - share_through);

    // How much of the sun a crown sends on as a share of what its colour says, with leaves that face any way and
    // shade each other. See impostor.rs.
    var crown = 0.0;
    if (has(FLAT)) {
        let seen = textureSampleBias(occlusion_map, occlusion_way, map_at(finish.maps[3], in.uv), g.shift.w);
        let e = seen.gba * 4.0 - 2.0;
        let lean = grid.t * e.x + grid.b * e.y + smooth_normal * e.z;
        // It falls off faster the further the sun is from where it shines best, and never below nothing.
        let steep = clamp(lean / max(seen.r, 1e-3), vec3<f32>(-3.0), vec3<f32>(3.0));
        let spread = vec3<f32>(1.0, 0.25, 1.0) / 3.0;
        let nearer = max(1.0 + 0.5 * dot(steep, g.sun_dir.xyz - vec3<f32>(0.0, 0.4828, 0.0)), 0.0);
        crown = clamp(seen.r * nearer * nearer / (1.0 + 0.25 * dot(steep * steep, spread)), 0.0, 1.0);
        // The mean is for the upper half of all ways, of which one that faces up sends on half of the light.
        let other = brightness(leaf) / max(brightness(s.albedo), 1e-6);
        let once = min(4.0 * seen.r / max(1.0 + s.normal.y + other * (1.0 - s.normal.y), 0.1), 1.0);
        // Leaves pass on to each other what they do not keep, as in "Practical realtime strategies for accurate
        // indirect occlusion" (Jimenez et al. 2016).
        let passed = clamp(brightness(s.albedo + leaf), 0.0, 1.0);
        let again = ((2.0404 * passed - 0.3324) * once + 0.6417 - 4.7951 * passed) * once + 2.7552 * passed + 0.6903;
        baked_open = clamp(max(once, once * again), 0.0, 1.0);
    }

    var coat = 0.0;
    var c = s;
    if (has(COAT)) {
        coat = finish.coat.x * textureSampleBias(coat_map, coat_way, map_at(finish.maps[7], in.uv), g.shift.w).r;
        let coat_rough = clamp(finish.coat.y * textureSampleBias(coat_rough_map, coat_rough_way,
            map_at(finish.maps[8], in.uv), g.shift.w).g, 0.0, 1.0);
        let coat_uv = map_at(finish.maps[9], in.uv);
        let texel = textureSampleBias(coat_normal_map, coat_normal_way, coat_uv, g.shift.w).rgb;
        c.normal = smooth_normal;
        if (finish.coat.z != 0.0) {
            var coat_grid = grid;
            if (!has(TANGENTS)) {
                coat_grid = grid_from(in.world, coat_uv, smooth_normal);
            }
            c.normal = bent(smooth_normal, coat_grid, texel, finish.coat.z);
        }
        c.n_dot_v = clamp(dot(c.normal, c.view), 1e-3, 1.0);
        c.alpha = steady(coat_rough, c.normal);
        c.albedo = vec3<f32>(0.0);
        c.f0 = vec3<f32>(0.04);
        c.f90 = 1.0;
        c.more = 0.0;
        c.gloss = 1.0;
    }

    var fuzz = vec3<f32>(0.0);
    var fuzz_rough = 0.0;
    if (has(SHEEN)) {
        fuzz = finish.sheen.rgb * textureSampleBias(sheen_map, sheen_way,
            map_at(finish.maps[10], in.uv), g.shift.w).rgb;
        fuzz_rough = clamp(finish.sheen.w * textureSampleBias(sheen_rough_map, sheen_rough_way,
            map_at(finish.maps[11], in.uv), g.shift.w).a, 0.07, 1.0);
    }

    var along = s.alpha;
    var t = vec3<f32>(0.0);
    var b = vec3<f32>(0.0);
    var mirror_normal = s.normal;
    if (has(GRAIN)) {
        let texel = textureSampleBias(grain_map, grain_way, map_at(finish.maps[14], in.uv), g.shift.w).rgb;
        let strength = clamp(finish.grain.x * texel.b, 0.0, 1.0);
        let e = select(vec2<f32>(1.0, 0.0), texel.rg * 2.0 - 1.0, finish.grain.w > 0.5);
        let turned = vec2<f32>(finish.grain.y * e.x - finish.grain.z * e.y,
            finish.grain.z * e.x + finish.grain.y * e.y);
        t = normalize(grid.t * turned.x + grid.b * turned.y);
        t = normalize(t - s.normal * dot(t, s.normal));
        b = cross(s.normal, t);
        along = mix(s.alpha, 1.0, strength * strength);
        // Tilting the normal against the grain stretches the reflected surroundings.
        let bow = cross(cross(b, s.view), b);
        let k = 1.0 - strength * (1.0 - roughness);
        mirror_normal = normalize(mix(normalize(bow), s.normal, k * k * k * k));
    }

    if (has(LEAF)) {
        // Leaves lie in all directions, whatever the normals of a crown say. Those that lie edge on hide behind
        // the others, so together they are as glossy as one that is seen like this.
        s.n_dot_v = max(s.n_dot_v, 0.45);
    }

    // ---- Lights ----
    let turn = turn_at(in.clip.xy);
    var gaps = gaps_near(in.clip, in.world);
    let glow_held = pack_color(glow, min(baked_open, gaps.open));
    let place_held = pack2x16unorm(gaps.at);
    let table = split_at(roughness, s.n_dot_v).xy;
    let mirror_dir = reflect(-s.view, mirror_normal);
    // What the surface layer sends back does not reach the matte body below it.
    let plain_once = plain_f0 * table.x + factor * table.y;
    let plain_all = plain_once + scattered_again(plain_f0, table);
    let left = 1.0 - max(plain_all.r, max(plain_all.g, plain_all.b));
    s.more = regained(table);
    s.gloss = 1.0;
    if (!has(LEAF)) {
        s.gloss = relief_seen(s.normal, smooth_normal, s.view);
    }
    var color = vec3<f32>(0.0);
    var fuzz_light = vec3<f32>(0.0);
    var coat_light = vec3<f32>(0.0);
    // The sun first, and then lamps.
    let simple = lacks(SPECIAL_LAMPS) && !has(GRAIN) && !has(COAT) && !has(SHEEN)
        && !has(LEAF);
    var walk = lamps_at(in.world);
    var i = -1;
    loop {
        var ray = sun_ray();
        var light = g.sun_color.rgb;
        if (i < 0) {
            // Only the directions in the picture say which way something flat faces.
            let side = select(smooth_normal, s.normal, has(FLAT));
            let facing = dot(side, ray.matte);
            let shines = max(light.r, max(light.g, light.b)) > 0.0;
            if (!shines || (!has(LEAF)
                && (facing <= -0.05 || !(faces(s.normal, ray) || has(COAT))))) {
                continue;
            }
            light = light * sunlight(in.world, side * select(1.0, -1.0, facing < 0.0),
                turn) * (gaps.sun * sunlit);
        } else {
            ray = local_light(lights[i], in.world, mirror_dir, sqrt(s.alpha * along));
            if (ray.power <= 0.0 || !(faces(s.normal, ray) || has(COAT) || has(LEAF))) {
                continue;
            }
            light = lights[i].color.rgb
                * (ray.power * lamplight(lights[i], in.world, smooth_normal, turn, gaps.lamps));
        }
        if (has(FLAT) && i < 0) {
            // The colour is more that of what comes through the more the sun is behind it.
            let through = leaf * (brightness(s.albedo) / max(brightness(leaf), 1e-6));
            let front = select(1.0, 0.5 + 0.5 * dot(s.normal, ray.matte), has(LEAF));
            color = color + light * mix(through, s.albedo, front) * (crown / PI);
            // What is glossy has as much of the sun as what is not.
            let straight = dot(s.normal, ray.matte);
            if (faces(s.normal, ray)) {
                let same = select(1.0, 0.5 + 0.5 * dot(s.view, ray.shine), has(LEAF));
                var gloss = s;
                gloss.albedo = vec3<f32>(0.0);
                ray.focus = ray.focus * same * same;
                color = color + light * reflect_light(gloss, ray) * min(crown / max(straight, 0.05), 1.0);
            }
        } else if (has(GRAIN)) {
            let h = normalize(ray.shine + s.view);
            let f = schlick_to(s.f0, s.f90, abs(dot(s.view, h)));
            color = color + light * (1.0 - f) * s.albedo * (max(dot(s.normal, ray.matte), 0.0) / PI);
            let lean = dot(s.normal, ray.shine);
            if (lean > 0.0) {
                color = color + light * f * gain(s)
                    * (grain_shine(s, ray.shine, h, t, b, along, lean) * lean * ray.focus);
            }
        } else if (!has(LEAF)) {
            color = color + light * reflect_light(s, ray);
        } else if (faces(s.normal, ray)) {
            // The more the light comes from ahead, the fewer leaves have it and the eye on the same
            // side, and only those are glossy.
            let same = 0.5 + 0.5 * dot(s.view, ray.shine);
            var few = ray;
            few.focus = ray.focus * same * same;
            color = color + light * reflect_light(s, few);
        }
        if (has(LEAF) && !(has(FLAT) && i < 0)) {
            color = color + light * leaf * (max(-dot(s.normal, ray.matte), 0.0) / PI);
        }
        if (has(SHEEN)) {
            let h = normalize(ray.matte + s.view);
            let n_dot_l = dot(s.normal, ray.matte);
            if (n_dot_l > 0.0) {
                fuzz_light = fuzz_light + light * n_dot_l * sheen_shine(n_dot_l, s.n_dot_v,
                    clamp(dot(s.normal, h), 0.0, 1.0), fuzz_rough);
            }
        }
        if (has(COAT)) {
            if (i >= 0) {
                ray = local_light(lights[i], in.world, reflect(-c.view, c.normal), c.alpha);
            }
            coat_light = coat_light + light * reflect_light(c, ray);
        }
        continuing {
            i = -1;
            if (!simple) {
                i = next_lamp_on(&walk);
            }
            break if i < 0;
        }
    }
    if (simple) {
        for (var k = next_lamp_on(&walk); k >= 0; k = next_lamp_on(&walk)) {
            color = color + gaps.lamps * plain_lamp(k, s, in.world, mirror_dir);
        }
    }

    // ---- Surroundings ----
    let lobe = above(leaning(mirror_dir, s, roughness, table), smooth_normal);
    let once = s.f0 * table.x + s.f90 * table.y;
    let held = hold(s, smooth_normal, roughness, table, left, 0.0);
    let color_held = pack_color(color, 0.0);
    let here = once_more(in.world);
    var shown: HeldShown;
    if (has(COAT)) {
        // The pass before has looked for what the coat mirrors.
        shown = hold_shown(shown_in(here, smooth_normal, lobe, s.view, roughness, once));
    } else {
        shown = hold_shown(shown_on(in.clip, here, smooth_normal, s.normal, lobe, s.view, roughness, once));
    }

    let face = unpack_direction(held.ways.y);
    gaps.at = unpack2x16unorm(place_held);
    let near = nearby(gaps, here, face, toward_eye(here));
    let indirect = baked(here, face);
    let r = release(held, toward_eye(here));
    s = r.s;
    let own = unpack_color(glow_held);
    let open = own.w;
    let mirrors = s.f0 * r.table.x + s.f90 * r.table.y;
    var mirror = reflected_near(release_shown(shown), near, s.normal, lobe, r.roughness, indirect,
        narrowed(s.n_dot_v, open, r.roughness));
    var around = surrounding_near(near, s.normal, indirect);
    // Behind leaves, and what a flat picture of a tree shows, there is no such surface.
    if (!has(LEAF) && !has(FLAT)) {
        mirror = over(mirror, mirrors, around * s.albedo * r.left, s, face, r.roughness);
        around = around * beside(s.normal, face, s.albedo);
    }
    let again = scattered_again(s.f0, r.table);
    var glossy = 1.0;
    if (has(LEAF)) {
        let same = 0.5 + 0.5 * dot(s.view, near.lean / max(length(near.lean), 1e-6));
        glossy = same * same;
    }
    color = unpack_color(color_held).rgb + mirror * mirrors
        + around * (again * open + s.albedo * r.left * kept_in(open, s.albedo))
        + nearby_shine(near, s, mirrors, gain(s) * glossy) * open;

    if (has(LEAF)) {
        color = color + leaf * (r.left * open)
            * surrounding_near(near, -s.normal, indirect);
    }
    // After all that needs more than a few registers.
    color = glow_lamps(color, s, here, gaps);
    if (has(LEAF)) {
        color = color + leaf * glow_matte(here, -s.normal, gaps);
    }
    if (has(COAT)) {
        coat_light = glow_lamps(coat_light, c, here, gaps);
    }
    if (has(THROUGH)) {
        let through = unpack_color(beyond_held);
        let thickness = through.w;
        let ray = refract(-s.view, s.normal, 1.0 / finish.body.y);
        let exit = here + ray * thickness;
        let seen = g.view_proj * vec4<f32>(exit, 1.0);
        let uv = seen.xy / seen.w * vec2<f32>(0.5, -0.5) + 0.5;
        // A body that hardly bends light hardly scatters it either.
        let blur = r.roughness * clamp(finish.body.y * 2.0 - 2.0, 0.0, 1.0);
        let level = log2(f32(textureDimensions(behind).x)) * blur;
        var beyond = behind_at(uv, level);
        if (beyond.a < 1.0 && g.surround.w > 0.5) {
            beyond = beyond + vec4<f32>(reflected(ray, blur, 1.0), 1.0) * (1.0 - beyond.a);
        }
        let passed = exp(-finish.through.rgb * thickness);
        color = color + beyond.rgb * passed * through.rgb * r.left;
    }
    color = color + own.rgb;

    if (has(SHEEN)) {
        let share = split_at(fuzz_rough, s.n_dot_v).z;
        color = color * (1.0 - max(fuzz.r, max(fuzz.g, fuzz.b)) * share)
            + fuzz * (fuzz_light + around * (open * share));
    }
    if (has(COAT)) {
        let coat_rough = sqrt(c.alpha);
        let shine = split_at(coat_rough, c.n_dot_v);
        let coat_mirror = reflect(-c.view, c.normal);
        let coat_lobe = above(leaning(coat_mirror, c, coat_rough, shine.xy), face);
        let once = c.f0 * shine.x + shine.y;
        let glow = reflected_near(shown_on(in.clip, here, face, c.normal, coat_lobe, c.view, coat_rough, once), near,
            c.normal, coat_lobe, coat_rough, indirect, narrowed(c.n_dot_v, open, coat_rough));
        color = color * (1.0 - coat * schlick(c.f0, c.n_dot_v))
            + coat * (coat_light + glow * once + nearby_shine(near, c, once, vec3<f32>(1.0)) * open);
    }
    return vec4<f32>(stored(hazed(color, here) * alpha, in.clip.xy), alpha);
}
