// Where the points of the surface of water are.
@group(2) @binding(0) var<uniform> water: Water;

// The place of a line of the grid from its middle, and how far it is to the next one. Steps grow with
// the distance, so that they all look about as large.
fn line_at(n: f32) -> vec2<f32> {
    let away = abs(n);
    let grown = exp(water.grid.z * away);
    let first = water.look.w / (exp(water.grid.z) - 1.0);
    return vec2<f32>(sign(n) * first * (grown - 1.0), water.look.w * grown);
}

// Water with straight sides. The grid is densest below the eye, and what of it lies beyond a side goes to
// that side. Returns a point of it in still water, and how far it is to the next ones.
fn wide_at(index: u32) -> vec4<f32> {
    let side = u32(water.grid.w) * 2u + 1u;
    let across = line_at(f32(index % side) - water.grid.w);
    let along = line_at(f32(index / side) - water.grid.w);
    let place = clamp(water.grid.xy + vec2<f32>(across.x, along.x), -water.side.zw, water.side.zw);
    let right = water.side.xy;
    let back = vec2<f32>(-right.y, right.x);
    let at = water.middle.xz + right * place.x + back * place.y;
    return vec4<f32>(at.x, water.middle.y, at.y, max(across.y, along.y));
}

struct RiverIn {
    @location(0) at: vec3<f32>,
    @location(1) right: vec2<f32>,
    @location(2) ripples: vec2<f32>,    // metres from the middle and from the beginning
    @location(3) falls: f32,
    @location(4) fine: f32,             // metres to the next points
};

// A point of still water with the waves of this picture, or of the last one.
fn risen(at: vec3<f32>, fine: f32, last: bool) -> vec3<f32> {
    return vec3<f32>(at.x, at.y + swell_in(at.xz, fine, last).up + wake_in(at.xz, fine, last).up, at.z);
}
