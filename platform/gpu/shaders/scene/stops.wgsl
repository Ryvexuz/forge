// Brightness in stops, as the shaders of eyes.rs and present.wgsl count it.
const DARKEST: f32 = -12.0;
const STOPS: f32 = 20.0;
// Middle grey.
const MIDDLE: f32 = -2.474;

fn light_in(color: vec3<f32>) -> f32 {
    return dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// Which of 32 steps from the darkest to the brightest a light is in, and back.
fn step_of(light: f32) -> f32 {
    return (log2(max(light, 1e-6)) - DARKEST) / STOPS * 32.0;
}

fn stops_of(step: f32) -> f32 {
    return step / 32.0 * STOPS + DARKEST;
}
