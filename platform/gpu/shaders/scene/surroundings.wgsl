// Turns a panorama or the painted sky into what surfaces reflect: a cube whose levels are blurred like mirrors of
// growing roughness (Karis 2013), and a small cube of the light on a matte surface.
@group(0) @binding(0) var<uniform> job: vec4<f32>;      // roughness, samples, side of the source
@group(0) @binding(1) var tiled: sampler;
@group(0) @binding(2) var panorama: texture_2d<f32>;
@group(0) @binding(3) var source: texture_cube<f32>;
@group(0) @binding(4) var faces: texture_storage_2d_array<rgba16float, write>;
@group(0) @binding(5) var<uniform> g: Globals;
@group(0) @binding(6) var clamped: sampler;
@group(0) @binding(7) var cloud_maps: texture_2d_array<f32>;
@group(0) @binding(8) var cloud_shade: texture_2d_array<f32>;

const PI: f32 = 3.14159265;

// Alpha is the share of the ground, which has its light added when it is used.

fn direction(id: vec3<u32>) -> vec3<f32> {
    let size = vec2<f32>(textureDimensions(faces));
    let at = (vec2<f32>(id.xy) + 0.5) / size * 2.0 - 1.0;
    var dir: vec3<f32>;
    switch id.z {
        case 0u: { dir = vec3<f32>(1.0, -at.y, -at.x); }
        case 1u: { dir = vec3<f32>(-1.0, -at.y, at.x); }
        case 2u: { dir = vec3<f32>(at.x, 1.0, at.y); }
        case 3u: { dir = vec3<f32>(at.x, -1.0, -at.y); }
        case 4u: { dir = vec3<f32>(at.x, -at.y, 1.0); }
        default: { dir = vec3<f32>(-at.x, -at.y, -1.0); }
    }
    return normalize(dir);
}

fn keep(id: vec3<u32>, light: vec4<f32>) {
    textureStore(faces, id.xy, id.z, min(light, vec4<f32>(65000.0)));
}

@compute @workgroup_size(8, 8, 1)
fn cs_unroll(@builtin(global_invocation_id) id: vec3<u32>) {
    let dir = direction(id);
    let edge = 0.5 / f32(textureDimensions(panorama).y);
    let at = vec2<f32>(atan2(dir.z, dir.x) / (2.0 * PI) + 0.5,
        clamp(0.5 - asin(clamp(dir.y, -1.0, 1.0)) / PI, edge, 1.0 - edge));
    keep(id, vec4<f32>(textureSampleLevel(panorama, tiled, at, 0.0).rgb, 0.0));
}

// What flat land around sends up, lit by the sun and the computed sky.
fn land() -> vec3<f32> {
    var sky = vec3<f32>(0.0);
    for (var i = 0u; i < 64u; i = i + 1u) {
        let e = point_of(i, 64u);
        let flat = sqrt(e.y);
        let dir = vec3<f32>(cos(e.x * 2.0 * PI) * flat, sqrt(1.0 - e.y), sin(e.x * 2.0 * PI) * flat);
        let clouds = clouds_along(dir);
        sky = sky + computed(dir) * clouds.a + clouds.rgb;
    }
    let sunny = select(1.0, g.clouds[3].z, has_clouds());
    return (sky / 64.0 + g.sun_color.rgb * (sunny * max(g.sun_dir.y, 0.0) / PI)) * g.below.rgb;
}

@compute @workgroup_size(8, 8, 1)
fn cs_paint(@builtin(global_invocation_id) id: vec3<u32>) {
    let dir = direction(id);
    var shown = air(vec3<f32>(dir.x, abs(dir.y), dir.z)).rgb;
    // Painted clouds as they are on average. Which one is where makes no difference to the ground.
    let clouds = select(1.0, 0.0, has_clouds()) * smoothstep(0.0, 0.5, g.cloud.w) * smoothstep(0.015, 0.16, dir.y) * g.cloud.w;
    let average = select(g.cloud.rgb, cloud(0.3), is_computed());
    shown = mix(shown, average * 0.8, clouds * 0.78);
    let deep = clouds_along(dir);
    let light = to_linear(shown) * deep.a + deep.rgb;
    let bright = dot(light, vec3<f32>(0.2126, 0.7152, 0.0722));
    // One texel is half above the horizon.
    let texel = 2.0 / f32(textureDimensions(faces).x);
    let up = smoothstep(-0.5 * texel, 0.5 * texel, dir.y);
    if (is_computed()) {
        // The land gets its light from this sky too.
        keep(id, vec4<f32>(mix(land(), mix(vec3<f32>(bright), light, g.tint.x), up), 0.0));
        return;
    }
    keep(id, vec4<f32>(mix(vec3<f32>(bright), light, g.tint.x) * up, 1.0 - up));
}

// The middle of a texel is the corner of four in the level above, so one fetch averages them.
@compute @workgroup_size(8, 8, 1)
fn cs_shrink(@builtin(global_invocation_id) id: vec3<u32>) {
    keep(id, textureSampleLevel(source, tiled, direction(id), 0.0));
}

fn point_of(i: u32, count: u32) -> vec2<f32> {
    return vec2<f32>((f32(i) + 0.5) / f32(count), f32(reverseBits(i)) * 2.3283064e-10);
}

// The level whose texels are as large as the share of the sphere that one sample stands for.
fn level_for(pdf: f32) -> f32 {
    let texels = 6.0 * job.z * job.z / (4.0 * PI);
    return max(0.5 * log2(texels / (job.y * max(pdf, 1e-6))) + 0.5, 0.0);
}

fn around(n: vec3<f32>, v: vec3<f32>) -> vec3<f32> {
    let side = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), abs(n.y) > 0.9);
    let t = normalize(cross(side, n));
    return t * v.x + cross(n, t) * v.y + n * v.z;
}

@compute @workgroup_size(8, 8, 1)
fn cs_blur(@builtin(global_invocation_id) id: vec3<u32>) {
    let n = direction(id);
    let count = u32(job.y);
    let a2 = pow(max(job.x, 0.01), 4.0);
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    for (var i = 0u; i < count; i = i + 1u) {
        let e = point_of(i, count);
        let cos2 = (1.0 - e.y) / (1.0 + (a2 - 1.0) * e.y);
        let cosine = sqrt(cos2);
        let sine = sqrt(max(1.0 - cos2, 0.0));
        let h = vec3<f32>(cos(e.x * 2.0 * PI) * sine, sin(e.x * 2.0 * PI) * sine, cosine);
        // Seen head on, so the view, the normal and the mirror direction are one.
        let l = vec3<f32>(2.0 * cosine * h.xy, 2.0 * cos2 - 1.0);
        if (l.z > 0.0) {
            let d = cos2 * (a2 - 1.0) + 1.0;
            let pdf = a2 / (4.0 * PI * d * d);
            let light = textureSampleLevel(source, tiled, around(n, l), level_for(pdf));
            sum = sum + light * l.z;
            total = total + l.z;
        }
    }
    keep(id, sum / max(total, 1e-4));
}

@compute @workgroup_size(8, 8, 1)
fn cs_soften(@builtin(global_invocation_id) id: vec3<u32>) {
    let n = direction(id);
    let count = u32(job.y);
    var sum = vec4<f32>(0.0);
    for (var i = 0u; i < count; i = i + 1u) {
        let e = point_of(i, count);
        let cosine = sqrt(1.0 - e.y);
        let sine = sqrt(e.y);
        let l = vec3<f32>(cos(e.x * 2.0 * PI) * sine, sin(e.x * 2.0 * PI) * sine, cosine);
        sum = sum + textureSampleLevel(source, tiled, around(n, l),
            level_for(cosine / PI));
    }
    keep(id, sum / f32(count));
}
