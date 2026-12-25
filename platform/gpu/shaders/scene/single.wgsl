// The scene has one sample for each pixel, in another place for each picture. samples.wgsl is for
// pictures that have several.
alias Depths = texture_depth_2d;
alias Colors = texture_2d<f32>;
const SAMPLES: i32 = 1;

@group(0) @binding(1) var scene_depth: texture_depth_2d;

// Whether nothing is in front of a mark that does not move with the samples.
fn seen_here(clip: vec4<f32>) -> f32 {
    let size = vec2<f32>(textureDimensions(scene_depth));
    let place = vec2<i32>(clip.xy + g.shift.xy * vec2<f32>(0.5, -0.5) * size);
    let there = textureLoad(scene_depth, clamp(place, vec2<i32>(0), vec2<i32>(size) - 1), 0);
    return select(0.0, 1.0, clip.z >= there * 0.997);
}
