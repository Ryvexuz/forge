// Which pieces of a large model one view is made of, and a list of their triangles for it. See
// pieces.rs. Everything is counted first, so that every list has just the room it needs, and what
// would be too much becomes coarser as a whole instead.
struct Job {
    rows: array<vec4<f32>, 3>,  // from the model to the world
    planes: array<vec4<f32>, 6>, // around the view, less than minus the radius is outside
    eye: vec3<f32>,
    allowed: f32,               // what a metre may stray one metre away
    first: u32,                 // of its pieces, and how many
    count: u32,
    draw: u32,                  // the list they go to
    listed: u32,                // where it keeps those that it has chosen
    job: u32,
    draws: u32,                 // how many lists there are
    most: u32,                  // indices in all of them
    stretch: f32,
    shown: u32,                 // so many lists are for the picture itself, before those for shadows
}

struct Piece {
    around: vec4<f32>,          // center and radius
    own: vec4<f32>,             // the same for all that its error depends on
    next: vec4<f32>,            // and for that of what stands for it when it is coarser
    own_error: f32,
    next_error: f32,
    first: u32,
    count: u32,
}

// How often what may stray doubles before pieces are left out.
const TRIES: u32 = 4u;
// For each list, how much is in it with each of those, and how much is in it already.
const ROOM: u32 = TRIES + 1u;
const NOWHERE: u32 = 0xffffffffu;

@group(0) @binding(0) var<uniform> job: Job;
@group(1) @binding(0) var<storage, read> pieces: array<Piece>;
@group(1) @binding(1) var<storage, read> triangles: array<u32>;
// After the lists come which try it is, and how much is in the lists for the picture.
@group(2) @binding(0) var<storage, read_write> counts: array<atomic<u32>>;
@group(2) @binding(1) var<storage, read_write> draws: array<array<u32, 5>>;
@group(2) @binding(2) var<storage, read_write> groups: array<array<atomic<u32>, 3>>;
@group(2) @binding(3) var<storage, read_write> chosen: array<vec2<u32>>;
@group(2) @binding(4) var<storage, read> listed: array<vec2<u32>>;
@group(2) @binding(5) var<storage, read_write> indices: array<u32>;

fn placed(p: vec3<f32>) -> vec3<f32> {
    let at = vec4<f32>(p, 1.0);
    return vec3<f32>(dot(job.rows[0], at), dot(job.rows[1], at), dot(job.rows[2], at));
}

fn seen(piece: Piece) -> bool {
    let at = vec4<f32>(placed(piece.around.xyz), 1.0);
    let radius = piece.around.w * job.stretch;
    for (var i = 0u; i < 6u; i++) {
        if (dot(job.planes[i], at) < -radius) {
            return false;
        }
    }
    return true;
}

// How many times more it would have to be allowed to stray.
fn needs(around: vec4<f32>, error: f32) -> f32 {
    let away = distance(placed(around.xyz), job.eye) - around.w * job.stretch;
    return error * job.stretch / max(job.allowed * away, 1e-20);
}

fn stands(piece: Piece, tries: f32) -> bool {
    return needs(piece.own, piece.own_error) <= tries && needs(piece.next, piece.next_error) > tries;
}

@compute @workgroup_size(64)
fn cs_count(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= job.count) {
        return;
    }
    let piece = pieces[job.first + id.x];
    if (!seen(piece)) {
        return;
    }
    for (var i = 0u; i < TRIES; i++) {
        if (stands(piece, f32(1u << i))) {
            atomicAdd(&counts[job.draw * ROOM + i], piece.count);
        }
    }
}

@compute @workgroup_size(1)
fn cs_place() {
    var tries = 0u;
    for (; tries < TRIES - 1u; tries++) {
        var sum = 0u;
        for (var i = 0u; i < job.draws; i++) {
            sum += atomicLoad(&counts[i * ROOM + tries]);
        }
        if (sum <= job.most) {
            break;
        }
    }
    var next = 0u;
    var shown = 0u;
    for (var i = 0u; i < job.draws; i++) {
        let count = atomicLoad(&counts[i * ROOM + tries]);
        let fits = next + count <= job.most;
        draws[i] = array<u32, 5>(select(0u, count, fits), 1u, select(NOWHERE, next, fits), 0u, 0u);
        next += select(0u, count, fits);
        shown = select(shown, next, i < job.shown);
    }
    atomicStore(&counts[job.draws * ROOM], tries);
    atomicStore(&counts[job.draws * ROOM + 1u], shown);
}

@compute @workgroup_size(64)
fn cs_choose(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= job.count) {
        return;
    }
    let at = job.first + id.x;
    let piece = pieces[at];
    let start = draws[job.draw][2];
    let tries = atomicLoad(&counts[job.draws * ROOM]);
    if (start == NOWHERE || !seen(piece) || !stands(piece, f32(1u << tries))) {
        return;
    }
    let place = atomicAdd(&counts[job.draw * ROOM + TRIES], piece.count);
    let slot = atomicAdd(&groups[job.job][0], 1u);
    chosen[job.listed + slot] = vec2<u32>(at, start + place);
}

// One group for each piece, one triangle for each of its threads.
@compute @workgroup_size(128)
fn cs_copy(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) triangle: u32) {
    let one = listed[job.listed + group.x];
    let piece = pieces[one.x];
    let at = triangle * 3u;
    if (at >= piece.count) {
        return;
    }
    for (var k = 0u; k < 3u; k++) {
        indices[one.y + at + k] = triangles[piece.first + at + k];
    }
}
