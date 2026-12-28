// Finds out what is wholly behind something else, so that it is not drawn. See hiding.rs.

// What the picture is that `far` is made from.
struct Look {
    head: array<vec4<f32>, 10>,
}

struct Level {
    start_in: u32,
    start_out: u32,
    size_in: vec2<u32>,
    size_out: vec2<u32>,
    pad: vec2<u32>,
}

// One of the places at which something is drawn.
struct Thing {
    center: vec3<f32>,
    list: u32,                  // for an indirect draw
    half: vec3<f32>,
    first: u32,                 // where that list keeps its places
    place: u32,
    seen: u32,                  // whether the last picture does not hide it
}

struct Things {
    deep: u32,                  // so many are for the pass for depth
    all: u32,                   // and the others for the one after it
    lists: u32,                 // how many the pass for depth has
    left_out: u32,              // where the number of triangles is kept that were not drawn
}

// As in models.rs.
struct Placement {
    rows: array<vec4<f32>, 3>,
    looks: vec4<u32>,
}

@group(0) @binding(0) var<uniform> look: Look;
@group(0) @binding(1) var<uniform> level: Level;
@group(0) @binding(2) var<storage, read_write> made: array<f32>;
@group(1) @binding(0) var picture: texture_2d<f32>;

@group(0) @binding(3) var<storage, read> far: array<f32>;
@group(0) @binding(4) var<uniform> things: Things;
@group(0) @binding(5) var<storage, read_write> thing: array<Thing>;
// Five numbers for each list: indices, copies, the first index, and two that are zero.
@group(0) @binding(6) var<storage, read_write> lists: array<atomic<u32>>;
@group(0) @binding(7) var<storage, read> places: array<Placement>;
@group(0) @binding(8) var<storage, read_write> shown: array<Placement>;

@compute @workgroup_size(40)
fn cs_head(@builtin(local_invocation_index) i: u32) {
    made[i] = look.head[i / 4u][i % 4u];
}

// How far away the furthest thing is in each square of 2 by 2 points.
@compute @workgroup_size(8, 8)
fn cs_first(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id.xy >= level.size_out)) {
        return;
    }
    let a = id.xy * 2u;
    let b = min(a + 1u, level.size_in - 1u);
    let upper = max(textureLoad(picture, a, 0).x, textureLoad(picture, vec2<u32>(b.x, a.y), 0).x);
    let lower = max(textureLoad(picture, vec2<u32>(a.x, b.y), 0).x, textureLoad(picture, b, 0).x);
    made[level.start_out + id.y * level.size_out.x + id.x] = max(upper, lower);
}

@compute @workgroup_size(8, 8)
fn cs_next(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id.xy >= level.size_out)) {
        return;
    }
    let a = id.xy * 2u;
    // With an odd number of squares the last one stands alone.
    let b = min(a + 1u, level.size_in - 1u);
    let at = level.start_in + vec2<u32>(a.y, b.y) * level.size_in.x;
    let upper = max(made[at.x + a.x], made[at.x + b.x]);
    let lower = max(made[at.y + a.x], made[at.y + b.x]);
    made[level.start_out + id.y * level.size_out.x + id.x] = max(upper, lower);
}

fn hides(i: u32) -> bool {
    return is_behind_box(thing[i].center, thing[i].half);
}

fn show(one: Thing, list: u32, first: u32) {
    let slot = atomicAdd(&lists[list * 5u + 1u], 1u);
    shown[first + slot] = places[one.place];
}

// What the last picture does not hide goes to the pass for depth at once.
@compute @workgroup_size(64)
fn cs_before(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x < things.deep && !hides(id.x)) {
        thing[id.x].seen = 1u;
        show(thing[id.x], thing[id.x].list, thing[id.x].first);
    }
}

// What that got wrong is seen now that most of this picture's depth is known.
@compute @workgroup_size(64)
fn cs_after(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= things.all) {
        return;
    }
    let one = thing[id.x];
    let hidden = hides(id.x);
    if (id.x < things.deep) {
        if (one.seen == 0u && !hidden) {
            show(one, one.list + things.lists, one.first + things.deep);
        }
    } else if (!hidden) {
        show(one, one.list, one.first);
    } else {
        atomicAdd(&lists[things.left_out], atomicLoad(&lists[one.list * 5u]) / 3u);
    }
}
