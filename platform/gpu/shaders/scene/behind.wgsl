// Whether something is wholly behind what a picture shows. `far` has, for squares of that picture, how
// far away the furthest thing in each is, first for squares of 4 by 4 pixels and then for ever larger
// ones. See hiding.rs. Depth is one at the near plane and zero at infinity.
const FAR_HEAD: u32 = 40u;      // numbers before the first square
const FAR_SIZE: u32 = 16u;      // of the picture in pixels, after its matrix
const FAR_LEVELS: u32 = 18u;    // how many sizes of squares there are, none without a picture
const FAR_STARTS: u32 = 20u;    // where each starts
const FAR_FIRST: u32 = 2u;      // squares of the first have one pixel shifted by this
// Squares that are looked at, in each direction.
const FAR_WIDE: u32 = 3u;

// Row `i` of the matrix from the world to that picture.
fn far_row(i: u32) -> vec4<f32> {
    return vec4<f32>(far[i], far[4u + i], far[8u + i], far[12u + i]);
}

// The same for what covers this part of the picture, from -1 to 1, and has nothing nearer than `nearest`.
fn is_behind_part(low: vec2<f32>, high: vec2<f32>, nearest: f32) -> bool {
    let size = vec2<f32>(far[FAR_SIZE], far[FAR_SIZE + 1u]);
    // Rounding may be off by a little, so there is a pixel to spare on every side.
    let from = clamp((vec2<f32>(low.x, -high.y) * 0.5 + 0.5) * size - 1.0, vec2<f32>(0.0), size - 1.0);
    let to = clamp((vec2<f32>(high.x, -low.y) * 0.5 + 0.5) * size + 1.0, vec2<f32>(0.0), size - 1.0);
    let first = vec2<u32>(from);
    let last = vec2<u32>(to);
    let levels = u32(far[FAR_LEVELS]);
    var level = 0u;
    for (; level + 1u < levels; level++) {
        let shift = FAR_FIRST + level;
        let wide = (last >> vec2<u32>(shift)) - (first >> vec2<u32>(shift));
        if (max(wide.x, wide.y) < FAR_WIDE) {
            break;
        }
    }
    let shift = FAR_FIRST + level;
    let across = (u32(size.x) + (1u << shift) - 1u) >> shift;
    let start = FAR_HEAD + u32(far[FAR_STARTS + level]);
    let a = first >> vec2<u32>(shift);
    let b = last >> vec2<u32>(shift);
    for (var y = a.y; y <= b.y; y++) {
        for (var x = a.x; x <= b.x; x++) {
            if (far[start + y * across + x] <= nearest) {
                return false;
            }
        }
    }
    return true;
}

fn is_behind_sphere(center: vec3<f32>, radius: f32) -> bool {
    if (far[FAR_LEVELS] == 0.0) {
        return false;
    }
    let at = vec4<f32>(center, 1.0);
    let rows = array<vec4<f32>, 4>(far_row(0u), far_row(1u), far_row(2u), far_row(3u));
    let w = dot(rows[3], at);
    let deep = length(rows[3].xyz) * radius;
    if (w - deep <= 1e-3) {
        return false;
    }
    let mid = vec2<f32>(dot(rows[0], at), dot(rows[1], at));
    let side = vec2<f32>(length(rows[0].xyz), length(rows[1].xyz)) * radius;
    let low = mid - side;
    let high = mid + side;
    let near = 1.0 / (w - deep);
    let away = 1.0 / (w + deep);
    let nearest = (dot(rows[2], at) + length(rows[2].xyz) * radius) * near;
    return is_behind_part(min(low * near, low * away), max(high * near, high * away), nearest);
}

// A box with its sides along the axes of the world.
fn is_behind_box(center: vec3<f32>, half: vec3<f32>) -> bool {
    if (far[FAR_LEVELS] == 0.0) {
        return false;
    }
    let rows = array<vec4<f32>, 4>(far_row(0u), far_row(1u), far_row(2u), far_row(3u));
    var low = vec2<f32>(1e30);
    var high = vec2<f32>(-1e30);
    var nearest = 0.0;
    for (var i = 0u; i < 8u; i++) {
        let side = vec3<f32>(vec3<u32>(i, i >> 1u, i >> 2u) & vec3<u32>(1u)) * 2.0 - 1.0;
        let at = vec4<f32>(center + half * side, 1.0);
        let w = dot(rows[3], at);
        if (w <= 1e-3) {
            return false;
        }
        let place = vec2<f32>(dot(rows[0], at), dot(rows[1], at)) / w;
        low = min(low, place);
        high = max(high, place);
        nearest = max(nearest, dot(rows[2], at) / w);
    }
    return is_behind_part(low, high, nearest);
}
