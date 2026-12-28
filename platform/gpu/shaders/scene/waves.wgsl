// One body of water. `PackedWater` in water.rs has the same layout.
struct Water {
    waves: array<vec4<f32>, 6>,     // for each its way by x and by z, how high it is, and where it is in
                                    // its circle
    before: array<vec4<f32>, 2>,    // where they were in the last picture
    middle: vec4<f32>,              // w: 1 for a river
    side: vec4<f32>,                // the way to its right by x and by z, and half of its size
    color: vec4<f32>,               // of deep water in white light; w: what it takes from light per metre
    drift: vec4<f32>,               // how far two layers of ripples have gone
    look: vec4<f32>,                // foam, how steep ripples are, half of the height of the waves, a step of the
                                    // grid next to the eye
    grid: vec4<f32>,                // where its middle is by x and by z, how fast its steps grow, steps to a side
    seen: vec4<f32>,                // the part of the picture that it may be in, from 0 to 1
    wakes: vec4<f32>,               // the middle of the squares in wakes.wgsl by x and by z, now and in the last picture
    stirred: vec4<f32>,             // 1 when there is anything in those
};

// How high waves are above still water, and how much they go up for a metre along x and along z.
struct Swell {
    up: f32,
    slope: vec2<f32>,
    lost: vec3<f32>,    // mean squares of the slopes that are too fine to be shown: by x, by z, and of both together
};

// As in core/live-link/src/water.rs: the waves that bodies float on. Those shorter than a few
// times `fine` metres fade away. Needs one of them as `water`.
fn swell_at(at: vec2<f32>, fine: f32) -> Swell {
    return swell_in(at, fine, false);
}

// The same for the time of the last picture.
fn swell_in(at: vec2<f32>, fine: f32, last: bool) -> Swell {
    var out = Swell(0.0, vec2<f32>(0.0), vec3<f32>(0.0));
    for (var i = 0; i < 6; i = i + 1) {
        let wave = water.waves[i];
        if (wave.z <= 0.0) {
            continue;
        }
        let steep = length(wave.xy);
        let kept = 1.0 - smoothstep(0.8, 2.4, fine * steep);
        let turn = dot(wave.xy, at) + select(wave.w, water.before[i / 4][i % 4], last);
        let c = cos(turn);
        let s = sin(turn);
        let sharp = 0.5 * steep * wave.z;
        out.up = out.up + kept * wave.z * (c + sharp * (2.0 * c * c - 1.0));
        out.slope = out.slope - wave.xy * (kept * wave.z * (s + 4.0 * sharp * s * c));
        let whole = wave.xy * wave.z;
        out.lost = out.lost + 0.5 * (1.0 - kept * kept) * vec3<f32>(whole * whole, whole.x * whole.y);
    }
    return out;
}
