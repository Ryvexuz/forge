// The scene has one sample for each pixel, in another place for each picture. samples.wgsl is for
// pictures that have several.
alias Depths = texture_depth_2d;
alias Colors = texture_2d<f32>;
const SAMPLES: i32 = 1;

@group(0) @binding(1) var scene_depth: texture_depth_2d;

// Whether nothing is in front of a mark that does not move with the samples. None of these is right at
// the mark, and at the rim of a round thing depth falls away between them, so that all have to be nearer.
fn seen_here(clip: vec4<f32>) -> f32 {
    let size = vec2<f32>(textureDimensions(scene_depth));
    let corner = vec2<i32>(floor(clip.xy + g.shift.xy * vec2<f32>(0.5, -0.5) * size - 0.5));
    var there = 1.0;
    for (var i = 0; i < 4; i = i + 1) {
        let at = clamp(corner + vec2<i32>(i & 1, i >> 1u), vec2<i32>(0), vec2<i32>(size) - 1);
        there = min(there, textureLoad(scene_depth, at, 0));
    }
    return select(0.0, 1.0, clip.z >= there * 0.997);
}
