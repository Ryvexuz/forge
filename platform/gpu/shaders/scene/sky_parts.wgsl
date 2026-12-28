// Finds what is bright in a photographed sky, for the rays of probes. See sky_cells.wgsl.
@group(0) @binding(0) var tiled: sampler;
@group(0) @binding(1) var sky: texture_cube<f32>;
@group(0) @binding(2) var averages: texture_storage_2d<rgba16float, write>;
@group(0) @binding(3) var cells: texture_2d<f32>;
@group(0) @binding(4) var parts: texture_storage_2d<rgba32float, write>;

const PI: f32 = 3.14159265;
// At most half of the rays, as the others tell how far away things are.
const MOST: f32 = 32.0;

// The average light of each cell.
@compute @workgroup_size(8, 8)
fn cs_average(@builtin(global_invocation_id) id: vec3<u32>) {
    let texel = vec2<i32>(id.xy);
    let corner = vec2<f32>(vec2<i32>(texel.x % SKY_SIDE, texel.y));
    // Each fetch blends four texels.
    let count = max(i32(textureDimensions(sky).x) / SKY_SIDE / 2, 1);
    var sum = vec3<f32>(0.0);
    for (var i = 0; i < count * count; i = i + 1) {
        let at = (corner + (vec2<f32>(vec2<i32>(i % count, i / count)) + 0.5) / f32(count)) / f32(SKY_SIDE);
        sum = sum + textureSampleLevel(sky, tiled, cube_way(texel.x / SKY_SIDE, at), 0.0).rgb;
    }
    textureStore(averages, texel, vec4<f32>(sum / f32(count * count), 1.0));
}

struct Cell {
    light: vec3<f32>,
    bright: f32,
    size: f32,      // its solid angle
};

fn cell_at(i: i32) -> Cell {
    let texel = vec2<i32>(i % SKY_WIDTH, i / SKY_WIDTH);
    let e = (vec2<f32>(vec2<i32>(texel.x % SKY_SIDE, texel.y)) + 0.5) / f32(SKY_SIDE) * 2.0 - 1.0;
    let light = textureLoad(cells, texel, 0).rgb;
    let size = 4.0 / f32(SKY_SIDE * SKY_SIDE) / pow(1.0 + dot(e, e), 1.5);
    return Cell(light, dot(light, vec3<f32>(0.2126, 0.7152, 0.0722)), size);
}

@compute @workgroup_size(1)
fn cs_parts() {
    let count = SKY_WIDTH * SKY_SIDE;
    var all = 0.0;
    for (var i = 0; i < count; i = i + 1) {
        let cell = cell_at(i);
        all = all + cell.bright * cell.size;
    }
    // What is no brighter than twice the average is found well enough by rays that go everywhere.
    let usual = 2.0 * all / (4.0 * PI);
    var above = 0.0;
    for (var i = 0; i < count; i = i + 1) {
        let cell = cell_at(i);
        above = above + max(cell.bright - usual, 0.0) * cell.size;
    }
    // The ways are spread evenly over what is above that, so each stands for as much of it.
    var ways = 0u;
    var sum = 0.0;
    for (var i = 0; i < count; i = i + 1) {
        let cell = cell_at(i);
        sum = sum + max(cell.bright - usual, 0.0) * cell.size;
        let first = ways;
        while (ways < SKY_WAYS && (f32(ways) + 0.5) * above < sum * f32(SKY_WAYS)) {
            textureStore(parts, sky_way(ways), vec4<f32>(f32(i), 0.0, 0.0, 0.0));
            ways = ways + 1u;
        }
        let likely = f32(ways - first) / f32(SKY_WAYS) * 4.0 * PI / cell.size;
        textureStore(parts, vec2<i32>(i % SKY_WIDTH, i / SKY_WIDTH), vec4<f32>(cell.light, likely));
    }
    // Rounding may leave the last few out.
    let whole = ways == SKY_WAYS;
    let rays = select(0.0, min(round(1.25 * MOST * above / max(all, 1e-9)), MOST), whole);
    textureStore(parts, sky_way(SKY_WAYS), vec4<f32>(rays, 0.0, 0.0, 0.0));
}
