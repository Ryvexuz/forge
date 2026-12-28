// The shape of a height field. `Land` in ground.rs has the same layout.
struct LandLayer {
    tint: vec4<f32>,        // w: 1 / tile
    traits: vec4<f32>,      // roughness, relief, 1 with a picture, 1 with a normal map
    laid: vec4<f32>,        // pieces across and up, how they are laid, 1 for a quarter turn
    more: vec4<f32>,        // 1 / metres up, 1 if laid, 1 with occlusion, roughness and height,
                            // metres deep
    dirt: vec4<f32>,        // its colour, and how much of it there is
};

struct Land {
    center: vec4<f32>,      // w: number of layers
    size: vec4<f32>,        // metres along x and z, last column, last row
    sight: vec4<f32>,       // x and z of the eye, squared height above the ground, share of the way along
    reach: vec4<f32>,       // where points one cell apart end; y: 1 with a mix
    layers: array<LandLayer, 8>,
};

fn land_at(land: Land, point: vec2<u32>) -> vec2<f32> {
    return land.center.xz + (vec2<f32>(point) / land.size.zw - 0.5) * land.size.xy;
}

// A corner of a piece of 32 by 32 cells, `node.z` points apart. Towards the distance where larger
// pieces begin, every second point slides to its neighbour, so the borders of both match and
// nothing jumps. `heights` holds one number for each point.
fn land_corner(land: Land, heights: texture_2d<f32>, node: vec3<u32>, index: u32) -> vec3<f32> {
    let corner = vec2<u32>(index % 33u, index / 33u);
    let last = vec2<u32>(land.size.zw);
    let own = min(node.xy + corner * node.z, last);
    let other = min(node.xy + (corner - (corner & vec2<u32>(1u))) * node.z, last);
    let here = land_at(land, own);
    let there = land_at(land, other);
    let away = here - land.sight.xy;
    let dist = sqrt(dot(away, away) * land.sight.w + land.sight.z);
    let slide = clamp((dist / (land.reach.x * f32(node.z)) - 0.84) / 0.14, 0.0, 1.0);
    let from_height = textureLoad(heights, vec2<i32>(own), 0).r;
    let to_height = textureLoad(heights, vec2<i32>(other), 0).r;
    let a = vec3<f32>(here.x, land.center.y + from_height, here.y);
    let b = vec3<f32>(there.x, land.center.y + to_height, there.y);
    return select(mix(a, b, slide), b, slide >= 1.0);
}
