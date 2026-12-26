// The scene has several samples for each pixel. single.wgsl is for pictures that have one and add up
// over time.
alias Depths = texture_depth_multisampled_2d;
alias Colors = texture_multisampled_2d<f32>;
const SAMPLES: i32 = 4;

// The depth test has seen to that.
fn seen_here(clip: vec4<f32>) -> f32 {
    return 1.0;
}
