// The painted sky, or the computed one of `sky.wgsl`, which is in `panorama` then. Needs the globals as `g` and
// a sampler `tiled`.
fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(2.2));
}

fn to_shown(c: vec3<f32>) -> vec3<f32> {
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.2));
}

fn is_computed() -> bool {
    return g.tint.w > 0.5;
}

// The computed sky at this height above the horizontal in radians, towards `way` as seen from above.
fn computed_at(height: f32, way: vec2<f32>) -> vec3<f32> {
    let size = vec2<f32>(textureDimensions(panorama));
    let dip = g.below.w;
    let above = height + dip;
    let half = 0.5 * size.y;
    var line = half - 0.5 - sqrt(clamp(above / (1.5707963 + dip), 0.0, 1.0)) * (half - 1.0);
    if (above < 0.0) {
        line = half + 0.5 + sqrt(clamp(-above / (1.5707963 - dip), 0.0, 1.0)) * (half - 1.0);
    }
    let flat = max(length(way) * length(g.sun_dir.xz), 1e-6);
    let around = clamp(dot(way, g.sun_dir.xz) / flat, -1.0, 1.0);
    let across = 0.5 + sqrt(0.5 - 0.5 * around) * (size.x - 1.0);
    return textureSampleLevel(panorama, tiled, vec2<f32>(across, line) / size, 0.0).rgb * g.glow.rgb;
}

// The same along a unit direction, without the sun itself.
fn computed(dir: vec3<f32>) -> vec3<f32> {
    return computed_at(asin(clamp(dir.y, -1.0, 1.0)), dir.xz);
}

// Clouds in display space, brighter towards the sun by `scatter`.
fn cloud(scatter: f32) -> vec3<f32> {
    if (is_computed()) {
        // The sun as it is up there, and the sky around them.
        let sun = to_linear(g.cloud.rgb) * (0.6 + 0.9 * scatter);
        return to_shown(sun + 1.5 * computed(vec3<f32>(0.0, 1.0, 0.0)));
    }
    return mix(g.cloud.rgb, g.glow.rgb, 0.45 * scatter * g.glow.w);
}

// Cloudless sky along a unit direction in display space. Alpha is the scatter towards the sun.
fn air(dir: vec3<f32>) -> vec4<f32> {
    if (is_computed()) {
        let toward = 0.5 + 0.5 * dot(dir, g.sun_dir.xyz);
        return vec4<f32>(to_shown(computed(dir)), toward * toward * toward * toward);
    }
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
