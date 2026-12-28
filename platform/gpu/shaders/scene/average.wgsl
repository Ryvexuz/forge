// The colour of a pixel from its samples. Weighs them by how bright the picture shows them, so an edge against
// something bright stays smooth after the tone curve instead of taking the bright side (Karis 2013). With the
// brightness of their light alone that held only where exposure leaves it as it is: at night it does not.
fn averaged(texels: array<vec4<f32>, SAMPLES>, clip: vec4<f32>) -> vec4<f32> {
    var sum = vec4<f32>(0.0);
    var alpha = 0.0;
    let shown = exposure();
    for (var i = 0; i < SAMPLES; i = i + 1) {
        let texel = texels[i];
        // No brighter than 200 times what a screen can show, in its own colour.
        let light = clamp(texel.rgb, vec3<f32>(0.0), vec3<f32>(6e4));
        let most = shown * max(light.r, max(light.g, light.b));
        let c = light * min(200.0 / max(most, 1e-6), 1.0);
        let w = 1.0 / (1.0 + min(most, 200.0));
        sum = sum + vec4<f32>(c * w, w * texel.a);
        alpha = alpha + texel.a / f32(SAMPLES);
    }
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    // Noise of its own: the samples have already been rounded with the noise of this pixel.
    // Empty samples count towards the alpha and not towards the colour, which is multiplied by it.
    let light = sum.rgb / sum.a * alpha;
    return vec4<f32>(stored(light, clip.xy + vec2<f32>(37.0, 17.0)), alpha);
}
