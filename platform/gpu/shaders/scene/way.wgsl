// How far something has come across the picture since the last one. `g` are the globals.
struct MovedOut {
    // Exactly where the scene pass has put it.
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) now: vec3<f32>,        // across, up and away, in clip space
    @location(1) before: vec3<f32>,
};

fn moved(now: vec3<f32>, before: vec3<f32>) -> MovedOut {
    var out: MovedOut;
    out.clip = g.view_proj * vec4<f32>(now, 1.0);
    out.now = vec3<f32>(out.clip.xy - g.shift.xy * out.clip.w, out.clip.w);
    out.before = (g.before * vec4<f32>(before - g.eye.xyz, 1.0)).xyw;
    return out;
}

// How far it has come across the picture, and how far away it was.
@fragment
fn fs_moved(in: MovedOut) -> @location(0) vec4<f32> {
    if (in.before.z <= g.up.w) {
        // It was behind the eye.
        return vec4<f32>(9.0, 9.0, 0.0, 1.0);
    }
    let way = in.now.xy / in.now.z - in.before.xy / in.before.z;
    return vec4<f32>(way * vec2<f32>(0.5, -0.5), in.before.z, 1.0);
}
