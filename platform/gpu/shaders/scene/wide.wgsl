// The shape of ground that is only on the graphics card near the eye. `Land` in ground.rs, followed by
// `PackedWindows` in wide.rs, has the same layout as `Wide`. `land` and `heights` are declared by the
// file that comes after this.
//
// Each layer of the textures is a level of detail with points twice as far apart as in the one
// before. A level holds 8 by 8 tiles of 128 by 128 cells around the eye, each with one more point
// all around it. What a level does not have is taken from the next one. The last level has all of
// the ground. Points that two levels share have the same height in both, so there are no cracks,
// whatever is there and whatever is still on its way.
struct LandLayer {
    tint: vec4<f32>,        // w: 1 / tile
    traits: vec4<f32>,      // roughness, relief, 1 with a picture, 1 with a normal map
    laid: vec4<f32>,        // pieces across and up, how they are laid, 1 for a quarter turn
    more: vec4<f32>,        // 1 / metres up, 1 if laid, 1 with occlusion, roughness and height,
                            // metres deep
    dirt: vec4<f32>,        // its colour, and how much of it there is
};

struct Wide {
    center: vec4<f32>,      // w: number of layers
    size: vec4<f32>,        // metres along x and z, last column, last row
    sight: vec4<f32>,       // x and z of the eye, squared height above the ground, share of the way along
    reach: vec4<f32>,       // where points one cell apart end; y: 1 with a mix, z: last level, w: tiles along a side
    layers: array<LandLayer, 8>,
    middle: vec4<f32>,      // x and z of the place that the tiles are around
    windows: array<vec4<u32>, 6>,   // for each level its first column and row of tiles, and which of the 64 are there
    holed: array<vec4<u32>, 6>,     // the same for those with holes, in x and y
};

const TILE: u32 = 128u;
const SLOT: u32 = 131u;
const AROUND: u32 = 8u;
const STEP: f32 = 1.0 / 512.0;

struct Kept {
    texel: vec2<u32>,       // of the first corner of the tile
    first: vec2<u32>,       // the point there
    there: bool,
    holed: bool,
};

// Where the tile with a point of a level is kept.
fn kept_at(level: u32, point: vec2<u32>) -> Kept {
    let across = (u32(land.reach.w) + (1u << level) - 1u) >> level;
    let tile = min(point / TILE, vec2<u32>(across - 1u));
    let slot = tile % AROUND;
    let window = land.windows[level];
    let bit = slot.y * AROUND + slot.x;
    let word = select(window.z, window.w, bit > 31u);
    let holes = select(land.holed[level].x, land.holed[level].y, bit > 31u);
    var out: Kept;
    out.texel = slot * SLOT + 1u;
    out.first = tile * TILE;
    out.there = all(tile >= window.xy) && all(tile < window.xy + AROUND)
        && ((word >> (bit & 31u)) & 1u) == 1u;
    out.holed = out.there && ((holes >> (bit & 31u)) & 1u) == 1u;
    return out;
}

// The lower eight bits say how much of the cell is missing.
fn height_in(texel: u32) -> f32 {
    return f32(bitcast<i32>(texel) >> 8u) * STEP;
}

// The height at a point, given in cells of the finest level, from this level or the first after it
// that has it.
fn height_at(start: u32, point: vec2<u32>) -> f32 {
    let last = u32(land.reach.z);
    var level = min(start, last);
    loop {
        let base = point >> vec2<u32>(level);
        let kept = kept_at(level, base);
        if (kept.there) {
            let at = vec2<i32>(kept.texel + base - kept.first);
            let part = vec2<f32>(point - (base << vec2<u32>(level))) / f32(1u << level);
            let a = height_in(textureLoad(heights, at, level, 0).r);
            if (all(part == vec2<f32>(0.0))) {
                return a;
            }
            let b = height_in(textureLoad(heights, at + vec2<i32>(1, 0), level, 0).r);
            let c = height_in(textureLoad(heights, at + vec2<i32>(0, 1), level, 0).r);
            let d = height_in(textureLoad(heights, at + vec2<i32>(1, 1), level, 0).r);
            return mix(mix(a, b, part.x), mix(c, d, part.x), part.y);
        }
        if (level >= last) {
            return 0.0;
        }
        level = level + 1u;
    }
    return 0.0;
}

fn wide_at(point: vec2<u32>) -> vec2<f32> {
    return land.center.xz + (vec2<f32>(point) / land.size.zw - 0.5) * land.size.xy;
}

// As land_corner in land.wgsl.
fn wide_corner(node: vec3<u32>,
    index: u32) -> vec3<f32> {
    let corner = vec2<u32>(index % 33u, index / 33u);
    let last = vec2<u32>(land.size.zw);
    let own = min(node.xy + corner * node.z, last);
    let other = min(node.xy + (corner - (corner & vec2<u32>(1u))) * node.z, last);
    let here = wide_at(own);
    let there = wide_at(other);
    let away = here - land.sight.xy;
    let dist = sqrt(dot(away, away) * land.sight.w + land.sight.z);
    let slide = clamp((dist / (land.reach.x * f32(node.z)) - 0.84) / 0.14, 0.0, 1.0);
    let level = firstTrailingBit(node.z);
    let y = land.center.y;
    let b = vec3<f32>(there.x, y + height_at(level, other), there.y);
    if (slide >= 1.0) {
        return b;
    }
    let a = vec3<f32>(here.x, y + height_at(level, own), here.y);
    return mix(a, b, slide);
}

// Which level a place is looked up in, as far as that depends on where it is. The part after the
// point says how much of the next level there is. Tiles are there for at least 416 cells to each
// side, so the last of a level has faded out by then.
fn level_of(place: vec2<f32>) -> f32 {
    let cell = land.size.xy / land.size.zw;
    let away = abs(place - land.middle.xy) / cell;
    return clamp(log2(max(max(away.x, away.y), 1.0) / 208.0), 0.0, land.reach.z);
}

// A place in points of the finest level.
fn along_of(place: vec2<f32>) -> vec2<f32> {
    let along = (place - land.center.xz) / land.size.xy + 0.5;
    return clamp(along, vec2<f32>(0.0), vec2<f32>(1.0)) * land.size.zw;
}

// Whether the cell at a place is a hole.
fn missing_at(place: vec2<f32>) -> bool {
    let last = u32(land.reach.z);
    var level = u32(level_of(place));
    let along = along_of(place);
    loop {
        let point = vec2<u32>(along) >> vec2<u32>(level);
        let kept = kept_at(level, point);
        if (kept.there) {
            if (!kept.holed) {
                return false;
            }
            let at = vec2<i32>(kept.texel + point - kept.first);
            return (textureLoad(heights, at, level, 0).r & 255u) > 127u;
        }
        if (level >= last) {
            return false;
        }
        level = level + 1u;
    }
    return false;
}
