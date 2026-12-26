// Where a direction above the horizon is in the pictures of `clouds.wgsl`, and what they show. Needs the globals
// as `g`, a sampler `clamped`, the pictures as `cloud_maps` and that of their shade as `cloud_shade`.

// An octahedron opened flat (Cigolle et al. 2014), with more room towards the horizon, where clouds look small.
fn cloud_place(dir: vec3<f32>) -> vec2<f32> {
    let up = sqrt(clamp(dir.y, 0.0, 1.0));
    let flat = dir.xz * (sqrt(max(1.0 - up * up, 0.0)) / max(length(dir.xz), 1e-6));
    let p = flat / (abs(flat.x) + abs(flat.y) + up);
    return vec2<f32>(p.x + p.y, p.x - p.y) * 0.5 + 0.5;
}

fn cloud_way(place: vec2<f32>) -> vec3<f32> {
    let t = place * 2.0 - 1.0;
    let p = vec2<f32>(t.x + t.y, t.x - t.y) * 0.5;
    let d = normalize(vec3<f32>(p.x, max(1.0 - abs(p.x) - abs(p.y), 0.0), p.y));
    let up = d.y * d.y;
    return vec3<f32>(d.xz * (sqrt(max(1.0 - up * up, 0.0)) / max(length(d.xz), 1e-6)), up).xzy;
}

fn has_clouds() -> bool {
    return g.clouds[0].x > 0.0;
}

// The light of the clouds and the air before them, and how much of what is behind them comes through.
fn clouds_along(dir: vec3<f32>) -> vec4<f32> {
    if (!has_clouds() || dir.y <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    // Both pictures are from a while ago. Since then the eye and the clouds have moved.
    let size = f32(textureDimensions(cloud_maps).x);
    var out = vec4<f32>(0.0);
    for (var i = 0; i < 2; i = i + 1) {
        let share = select(1.0 - g.clouds[0].w, g.clouds[0].w, i == 1);
        if (share > 0.0) {
            let off = select(g.clouds[1].xy, g.clouds[1].zw, i == 1);
            let then = normalize(vec3<f32>(dir.x + off.x * dir.y, dir.y, dir.z + off.y * dir.y));
            let at = clamp(cloud_place(then), vec2<f32>(0.5 / size), vec2<f32>(1.0 - 0.5 / size));
            let layer = i32(select(g.clouds[0].y, g.clouds[0].z, i == 1));
            out = out + textureSampleLevel(cloud_maps, clamped, at, layer, 0.0) * share;
        }
    }
    return out;
}

// How much of the sun gets through them to a place.
fn under_clouds(pos: vec3<f32>) -> f32 {
    if (!has_clouds()) {
        return 1.0;
    }
    var out = 0.0;
    for (var i = 0; i < 2; i = i + 1) {
        let share = select(1.0 - g.clouds[0].w, g.clouds[0].w, i == 1);
        if (share > 0.0) {
            // Where its ray is at the level that the picture is for.
            let high = select(g.clouds[4].x, g.clouds[4].y, i == 1);
            let corner = select(g.clouds[2].xy, g.clouds[2].zw, i == 1);
            let at = (pos.xz - g.clouds[3].xy * (pos.y - high) - corner) * g.clouds[3].w;
            let edge = min(min(at.x, 1.0 - at.x), min(at.y, 1.0 - at.y));
            var left = g.clouds[3].z;
            if (edge > 0.0) {
                let layer = i32(select(g.clouds[0].y, g.clouds[0].z, i == 1));
                left = mix(left, textureSampleLevel(cloud_shade, clamped, at, layer, 0.0).r,
                    smoothstep(0.0, 0.05, edge));
            }
            out = out + left * share;
        }
    }
    return out;
}
