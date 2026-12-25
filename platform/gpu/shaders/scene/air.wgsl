// The painted sky. Needs the globals as `g`.
fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(2.2));
}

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
