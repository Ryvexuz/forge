// What finding light for the probes and keeping it have in common. bounce/mod.rs has the same layout.
struct Turn {
    cell: vec3<i32>,
    grid: i32,
    weight: f32,    // of what is found now against what is known. None for a probe that forgets.
    seed: u32,
    fades: f32,     // with no weight, what it keeps of the light that it knows
    pad: u32,
};

const RAYS: u32 = 64u;
const FAR: f32 = 400.0;         // where the sky begins
const LIGHT_SIDE: i32 = 6;      // texels of the light of a probe, without their border
// What there is of each turn: where the rays end, with a soft sky, then what they would see if only the sky was there,
// then what the sky gives to a surface that faces as each texel does, and last where the rays went and how much each
// counts.
const FOUND: u32 = 228u;
const WAYS: u32 = 164u;

fn stirred(v: u32) -> u32 {
    let state = v * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

fn share_of(v: u32) -> f32 {
    return f32(v >> 8u) / 16777216.0;
}

// The direction of a place on a square, from 0 to 1.
fn folded(at: vec2<f32>) -> vec3<f32> {
    let e = at * 2.0 - 1.0;
    var v = vec3<f32>(e.x, 1.0 - abs(e.x) - abs(e.y), e.y);
    let t = max(-v.y, 0.0);
    v.x = v.x - select(-t, t, v.x >= 0.0);
    v.z = v.z - select(-t, t, v.z >= 0.0);
    return normalize(v);
}

// So many rays spread evenly over all directions, and turned differently each time.
fn ray_way(i: u32, count: u32, seed: u32) -> vec3<f32> {
    let up = 1.0 - (2.0 * f32(i) + 1.0) / f32(count);
    let angle = 2.39996323 * f32(i);
    let wide = sqrt(max(1.0 - up * up, 0.0));
    let v = vec3<f32>(cos(angle) * wide, up, sin(angle) * wide);
    // A turn in space with every one as likely as the next (Shoemake 1992).
    let a = stirred(seed);
    let b = stirred(a);
    let c = stirred(b);
    let u = share_of(a);
    let s = 6.2831853 * vec2<f32>(share_of(b), share_of(c));
    let q = vec4<f32>(sqrt(1.0 - u) * vec2<f32>(sin(s.x), cos(s.x)), sqrt(u) * vec2<f32>(sin(s.y), cos(s.y)));
    return v + 2.0 * cross(q.xyz, cross(q.xyz, v) + q.w * v);
}
