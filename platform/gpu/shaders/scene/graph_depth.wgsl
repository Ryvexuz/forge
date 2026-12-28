// Depth of model parts whose material is made of nodes, if those move points or cut holes. The
// others take cutout.wgsl.
override features: u32 = 0u;
// As in model.wgsl.
const RELIEF: u32 = 1u;
const TANGENTS: u32 = 2u;

fn has(feature: u32) -> bool {
    return (features & feature) != 0u;
}

struct Caster {
    light: mat4x4<f32>,
    air: vec4<f32>,         // seconds and wind, as `swayed` wants them; w: seconds in every map
    eye: vec4<f32>,         // of the picture that the shadow is for, as `seen_from` wants it
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(0) var<uniform> caster: Caster;

// The same as in model.wgsl, one group earlier.
@group(1) @binding(0) var<uniform> finish: Finish;
@group(1) @binding(1) var base_map: texture_2d<f32>;
@group(1) @binding(2) var metal_rough_map: texture_2d<f32>;
@group(1) @binding(3) var normal_map: texture_2d<f32>;
@group(1) @binding(4) var occlusion_map: texture_2d<f32>;
@group(1) @binding(5) var emissive_map: texture_2d<f32>;
@group(1) @binding(8) var coat_map: texture_2d<f32>;
@group(1) @binding(9) var coat_rough_map: texture_2d<f32>;
@group(1) @binding(10) var coat_normal_map: texture_2d<f32>;
@group(1) @binding(11) var sheen_map: texture_2d<f32>;
@group(1) @binding(12) var sheen_rough_map: texture_2d<f32>;
@group(1) @binding(13) var through_map: texture_2d<f32>;
@group(1) @binding(14) var thickness_map: texture_2d<f32>;
@group(1) @binding(15) var grain_map: texture_2d<f32>;
@group(1) @binding(16) var film_map: texture_2d<f32>;
@group(1) @binding(17) var film_thickness_map: texture_2d<f32>;
@group(1) @binding(18) var leaf_map: texture_2d<f32>;
@group(1) @binding(19) var leaf_color_map: texture_2d<f32>;
@group(1) @binding(20) var base_way: sampler;
@group(1) @binding(21) var metal_rough_way: sampler;
@group(1) @binding(22) var normal_way: sampler;
@group(1) @binding(23) var occlusion_way: sampler;
@group(1) @binding(24) var emissive_way: sampler;
@group(1) @binding(27) var coat_way: sampler;
@group(1) @binding(28) var coat_rough_way: sampler;
@group(1) @binding(29) var coat_normal_way: sampler;
@group(1) @binding(30) var sheen_way: sampler;
@group(1) @binding(31) var sheen_rough_way: sampler;
@group(1) @binding(32) var through_way: sampler;
@group(1) @binding(33) var thickness_way: sampler;
@group(1) @binding(34) var grain_way: sampler;
@group(1) @binding(35) var film_way: sampler;
@group(1) @binding(36) var film_thickness_way: sampler;
@group(1) @binding(37) var leaf_way: sampler;
@group(1) @binding(38) var leaf_color_way: sampler;

struct GraphIn {
    @location(0) pos: vec3<f32>,
    @location(1) frame: vec2<u32>,
    @location(2) uv: vec4<f32>,
    @location(3) color: vec4<f32>,
    @location(4) row_x: vec4<f32>,
    @location(5) row_y: vec4<f32>,
    @location(6) row_z: vec4<f32>,
    @location(8) plant: vec4<f32>,
};

struct GraphOut {
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv: vec4<f32>,
    @location(4) color: vec4<f32>,
    @location(5) local: vec3<f32>,
    @location(6) @interpolate(flat) origin: vec3<f32>,
    @location(7) @interpolate(flat) thing: u32,
};

// Word for word what `vs_model` does, or the passes would not land on the same depth.
fn placed(in: GraphIn, eye: vec4<f32>, air: vec3<f32>, seconds: f32) -> GraphOut {
    let base = vec3<f32>(in.row_x.w, in.row_y.w, in.row_z.w);
    let p = vec4<f32>(in.pos, 1.0);
    var world = swayed(vec3<f32>(dot(in.row_x, p), dot(in.row_y, p), dot(in.row_z, p)), base,
        in.plant, air);
    let x = in.row_x.xyz;
    let y = in.row_y.xyz;
    let z = in.row_z.xyz;
    let n = unpack_direction(in.frame.x);
    let t = unpack_tangent(in.frame.y);
    let size = dot(x, cross(y, z));
    var out: GraphOut;
    out.normal = normalize(vec3<f32>(dot(cross(y, z), n), dot(cross(z, x), n), dot(cross(x, y), n))
        * sign(size));
    out.tangent = vec4<f32>(normalize(vec3<f32>(dot(x, t.xyz), dot(y, t.xyz), dot(z, t.xyz))),
        t.w * sign(size));
    out.uv = in.uv;
    out.color = vec4<f32>(in.color.rgb * in.color.rgb, in.color.a);
    out.local = in.pos;
    out.origin = base;
    thing = thing_of(in.plant);
    out.thing = thing;
    world = world + moved_by(in.uv, out.color, world, in.pos, base, out.normal, out.tangent, eye,
        seconds);
    out.world = world;
    return out;
}

@vertex
fn vs_cut_depth(in: GraphIn) -> GraphOut {
    var out = placed(in, graph_eye(), vec3<f32>(g.eye.w, g.air.yz), g.eye.w);
    out.clip = g.view_proj * vec4<f32>(out.world, 1.0);
    return out;
}

fn placed_in_shadow(in: GraphIn) -> GraphOut {
    var out = placed(in, caster.eye, caster.air.xyz, caster.air.w);
    let at = caster.light * vec4<f32>(out.world, 1.0);
    // As in shadow.wgsl.
    out.clip = vec4<f32>(at.x * 2.0 - at.w, at.w - at.y * 2.0, max(at.z, 0.0), at.w);
    return out;
}

@vertex
fn vs_cut_shadow(in: GraphIn) -> GraphOut {
    return placed_in_shadow(in);
}

@vertex
fn vs_depth(in: GraphIn) -> @invariant @builtin(position) vec4<f32> {
    let out = placed(in, graph_eye(), vec3<f32>(g.eye.w, g.air.yz), g.eye.w);
    return g.view_proj * vec4<f32>(out.world, 1.0);
}

@vertex
fn vs_moved(in: GraphIn, @location(9) before_x: vec4<f32>, @location(10) before_y: vec4<f32>,
    @location(11) before_z: vec4<f32>, @location(12) pos_before: vec3<f32>) -> MovedOut {
    var was = in;
    was.pos = pos_before;
    was.row_x = before_x;
    was.row_y = before_y;
    was.row_z = before_z;
    let seconds = g.past.x;
    return moved(placed(in, graph_eye(), vec3<f32>(g.eye.w, g.air.yz), g.eye.w).world,
        placed(was, graph_eye(), vec3<f32>(seconds, g.air.yz), seconds).world);
}

@vertex
fn vs_shadow(in: GraphIn) -> @builtin(position) vec4<f32> {
    return placed_in_shadow(in).clip;
}

fn left(in: GraphOut, front: bool, eye: vec4<f32>, seconds: f32) -> f32 {
    let seen = seen_from(eye, in.world);
    thing = in.thing;
    return graph_alpha(At(in.uv.xy, in.uv.zw, in.color, in.world, in.local, in.origin,
        normalize(in.normal) * select(-1.0, 1.0, front), in.tangent, seen.xyz, seen.w, seconds,
        select(0.0, 1.0, front)));
}

// As in cutout.wgsl.
@fragment
fn fs_cut_depth(in: GraphOut, @builtin(front_facing) front: bool) -> @builtin(sample_mask) u32 {
    sharper = g.shift.w;
    wider = g.past.y;
    let alpha = left(in, front, graph_eye(), g.eye.w);
    let share = (alpha - graph_cut(finish.emissive.w)) / max(fwidth(alpha), 1e-4) + 0.5;
    if (SAMPLES == 1) {
        if (share < 0.5) {
            discard;
        }
        return 1u;
    }
    var masks = array<u32, 5>(0u, 1u, 9u, 11u, 15u);
    let mask = masks[u32(clamp(share, 0.0, 1.0) * 4.0 + 0.5)];
    if (mask == 0u) {
        discard;
    }
    return mask;
}

@fragment
fn fs_cut_shadow(in: GraphOut, @builtin(front_facing) front: bool) {
    if (left(in, front, caster.eye, caster.air.w) < graph_cut(finish.emissive.w)) {
        discard;
    }
}

@fragment
fn fs_mark_all() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0, 0.0, 0.0, 0.0);
}

@fragment
fn fs_mark_seen(@builtin(position) clip: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, seen_here(clip), 0.0, 0.0);
}

@fragment
fn fs_mark_holed_all(in: GraphOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    if (left(in, front, graph_eye(), g.eye.w) < graph_cut(finish.emissive.w)) {
        discard;
    }
    return vec4<f32>(1.0, 0.0, 0.0, 0.0);
}

@fragment
fn fs_mark_holed_seen(in: GraphOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    if (left(in, front, graph_eye(), g.eye.w) < graph_cut(finish.emissive.w)) {
        discard;
    }
    return vec4<f32>(0.0, seen_here(in.clip), 0.0, 0.0);
}
