// A photographed sky in 6 x 32 x 32 cells, and which of them are bright. A picture of them has a texel for each: its
// light, and in alpha how likely a ray that looks for what is bright goes there, against one that goes anywhere.
// Below are the cells of those rays, in rows of the same width, and last how many rays of a probe look for what is
// bright.
const SKY_SIDE: i32 = 32;
const SKY_WIDTH: i32 = 192;
const SKY_WAYS: u32 = 1024u;

// The direction of a place on a face of a cube, from 0 to 1.
fn cube_way(face: i32, at: vec2<f32>) -> vec3<f32> {
    let e = at * 2.0 - 1.0;
    switch face {
        case 0: { return normalize(vec3<f32>(1.0, -e.y, -e.x)); }
        case 1: { return normalize(vec3<f32>(-1.0, -e.y, e.x)); }
        case 2: { return normalize(vec3<f32>(e.x, 1.0, e.y)); }
        case 3: { return normalize(vec3<f32>(e.x, -1.0, -e.y)); }
        case 4: { return normalize(vec3<f32>(e.x, -e.y, 1.0)); }
        default: { return normalize(vec3<f32>(-e.x, -e.y, -1.0)); }
    }
}

// The texel of the cell in a direction.
fn sky_cell(dir: vec3<f32>) -> vec2<i32> {
    let long = abs(dir);
    var face = 0;
    var e = vec2<f32>(0.0);
    if (long.x >= long.y && long.x >= long.z) {
        face = select(1, 0, dir.x > 0.0);
        e = vec2<f32>(select(dir.z, -dir.z, dir.x > 0.0), -dir.y) / long.x;
    } else if (long.y >= long.z) {
        face = select(3, 2, dir.y > 0.0);
        e = vec2<f32>(dir.x, select(-dir.z, dir.z, dir.y > 0.0)) / long.y;
    } else {
        face = select(5, 4, dir.z > 0.0);
        e = vec2<f32>(select(-dir.x, dir.x, dir.z > 0.0), -dir.y) / long.z;
    }
    let at = clamp(vec2<i32>((e * 0.5 + 0.5) * f32(SKY_SIDE)), vec2<i32>(0), vec2<i32>(SKY_SIDE - 1));
    return at + vec2<i32>(face * SKY_SIDE, 0);
}

// The texel of one of the ways, or with SKY_WAYS that of how many rays look for what is bright.
fn sky_way(i: u32) -> vec2<i32> {
    return vec2<i32>(i32(i) % SKY_WIDTH, SKY_SIDE + i32(i) / SKY_WIDTH);
}
