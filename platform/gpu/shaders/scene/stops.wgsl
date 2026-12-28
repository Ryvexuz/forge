// Brightness in stops, as the shaders of eyes.rs and present.wgsl count it.
// The darkest is about what is left of the light of the day when the sun is eight degrees below the horizon.
const DARKEST: f32 = -18.0;
const STOPS: f32 = 26.0;
// Middle grey.
const MIDDLE: f32 = -2.474;

fn light_in(color: vec3<f32>) -> f32 {
    return dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// Which of 32 steps from the darkest to the brightest a light is in, and back.
fn step_of(light: f32) -> f32 {
    return (log2(max(light, 1e-8)) - DARKEST) / STOPS * 32.0;
}

fn stops_of(step: f32) -> f32 {
    return step / 32.0 * STOPS + DARKEST;
}
