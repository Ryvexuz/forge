// Finds out what is wholly behind something else, so that it is not drawn. See hiding.rs.

// What the picture is that `far` is made from.
struct Look {
    head: array<vec4<f32>, 10>,
}

struct Level {
    from: u32,
    to: u32,
    from_size: vec2<u32>,
    to_size: vec2<u32>,
    pad: vec2<u32>,
}

// One of the places at which something is drawn.
struct Thing {
    center: vec3<f32>,
    list: u32,                  // for an indirect draw
    half: vec3<f32>,
    copies: u32,                // that this list draws, with `LEAD` for the first of them
}

struct Things {
    deep: u32,                  // so many are for the pass for depth
    all: u32,                   // and the others for the one after it
    lists: u32,                 // how many the pass for depth has
    left_out: u32,              // where the number of triangles is kept that were not drawn
}

const LEAD: u32 = 0x80000000u;

@group(0) @binding(0) var<uniform> look: Look;
@group(0) @binding(1) var<uniform> level: Level;
@group(0) @binding(2) var<storage, read_write> made: array<f32>;
@group(1) @binding(0) var picture: Depths;

@group(0) @binding(3) var<storage, read> far: array<f32>;
@group(0) @binding(4) var<uniform> things: Things;
@group(0) @binding(5) var<storage, read> thing: array<Thing>;
// Five numbers for each list: indices, copies, the first index, and two that are zero.
@group(0) @binding(6) var<storage, read_write> lists: array<atomic<u32>>;

@compute @workgroup_size(40)
fn cs_head(@builtin(local_invocation_index) i: u32) {
    made[i] = look.head[i / 4u][i % 4u];
}

// The furthest depth in each square of 4 by 4 pixels.
@compute @workgroup_size(8, 8)
fn cs_first(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id.xy >= level.to_size)) {
        return;
    }
    var least = 1.0;
    let last = min(id.xy * 4u + 4u, level.from_size);
    for (var y = id.y * 4u; y < last.y; y++) {
        for (var x = id.x * 4u; x < last.x; x++) {
            for (var i = 0; i < SAMPLES; i++) {
                least = min(least, textureLoad(picture, vec2<u32>(x, y), i));
            }
        }
    }
    made[level.to + id.y * level.to_size.x + id.x] = least;
}

@compute @workgroup_size(8, 8)
fn cs_next(@builtin(global_invocation_id) id: vec3<u32>) {
    if (any(id.xy >= level.to_size)) {
        return;
    }
    let a = id.xy * 2u;
    // With an odd number of squares the last one stands alone.
    let b = min(a + 1u, level.from_size - 1u);
    let at = level.from + vec2<u32>(a.y, b.y) * level.from_size.x;
    let upper = min(made[at.x + a.x], made[at.x + b.x]);
    let lower = min(made[at.y + a.x], made[at.y + b.x]);
    made[level.to + id.y * level.to_size.x + id.x] = min(upper, lower);
}

fn hides(i: u32) -> bool {
    return is_behind_box(thing[i].center, thing[i].half);
}

fn show(list: u32, copies: u32) {
    atomicMax(&lists[list * 5u + 1u], copies & ~LEAD);
}

// What the last picture does not hide goes to the pass for depth at once.
@compute @workgroup_size(64)
fn cs_before(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x < things.deep && !hides(id.x)) {
        show(thing[id.x].list, thing[id.x].copies);
    }
}

// What that got wrong is seen now that most of this picture's depth is known.
@compute @workgroup_size(64)
fn cs_after(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= things.all || hides(id.x)) {
        return;
    }
    let one = thing[id.x];
    if (id.x >= things.deep) {
        show(one.list, one.copies);
    } else if (atomicLoad(&lists[one.list * 5u + 1u]) == 0u) {
        show(one.list + things.lists, one.copies);
    }
}

@compute @workgroup_size(64)
fn cs_tell(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = things.deep + id.x;
    if (i >= things.all || (thing[i].copies & LEAD) == 0u) {
        return;
    }
    let list = thing[i].list * 5u;
    if (atomicLoad(&lists[list + 1u]) == 0u) {
        atomicAdd(&lists[things.left_out], atomicLoad(&lists[list]) / 3u * (thing[i].copies & ~LEAD));
    }
}
