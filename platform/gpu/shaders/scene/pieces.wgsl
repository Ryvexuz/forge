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
    stretch: f32,
}

// All that one model has to do.
struct Errand {
    first: u32,                 // of its handfuls
    listed: u32,                // where it keeps those pieces that it has chosen
    at: u32,
    errands: u32,               // how many there are
    draws: u32,                 // how many lists there are
    most: u32,                  // indices in all of them
    shown: u32,                 // so many lists are for the picture itself, before those for shadows
    room: u32,                  // where it keeps those that the last picture hides, after `listed`
    hides: u32,                 // whether to look at that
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
// For each errand after the lists: how many groups are to copy pieces, in three directions, and how many
// pieces it has chosen.
const COPIES: u32 = 7u;
const CHOSEN: u32 = 3u;
// How many the last picture hides, how many it had chosen before it looked at those again, and the first that
// is not copied yet.
const HELD: u32 = 4u;
const EARLY: u32 = 5u;
const COPIED: u32 = 6u;
const ACROSS: u32 = 1024u;

@group(0) @binding(0) var<uniform> errand: Errand;
@group(0) @binding(1) var<storage, read> jobs: array<Job>;
// Up to 64 pieces for each group of threads: the job, and the first of them.
@group(0) @binding(2) var<storage, read> handfuls: array<vec2<u32>>;
@group(1) @binding(0) var<storage, read> pieces: array<Piece>;
@group(1) @binding(1) var<storage, read> triangles: array<u32>;
// After the lists come which try it is, how much is in the lists for the picture, and how much of that is hidden.
@group(2) @binding(0) var<storage, read_write> counts: array<atomic<u32>>;
@group(2) @binding(1) var<storage, read_write> draws: array<array<u32, 5>>;
@group(2) @binding(2) var<storage, read_write> chosen: array<vec2<u32>>;
// How far away things are, first in the last picture and then in this one, see behind.wgsl.
@group(2) @binding(3) var<storage, read> far: array<f32>;
@group(2) @binding(4) var<storage, read> listed: array<vec2<u32>>;
@group(2) @binding(5) var<storage, read_write> indices: array<u32>;
@group(2) @binding(6) var<storage, read> counted: array<u32>;

var<private> job: Job;
var<private> job_at: u32;

// The job of a thread and which piece it looks at, or false.
fn take(group: u32, thread: u32, piece: ptr<function, u32>) -> bool {
    let handful = handfuls[errand.first + group];
    let at = handful.y + thread;
    if (at >= jobs[handful.x].count) {
        return false;
    }
    job_at = handful.x;
    job = jobs[job_at];
    *piece = job.first + at;
    return true;
}

// Where the numbers of an errand are.
fn numbers(at: u32) -> u32 {
    return errand.draws * ROOM + 3u + at * COPIES;
}

fn hides(piece: Piece) -> bool {
    return is_behind_sphere(placed(piece.around.xyz), piece.around.w * job.stretch);
}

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
fn cs_count(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) thread: u32) {
    var at: u32;
    if (!take(group.x, thread, &at)) {
        return;
    }
    let piece = pieces[at];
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
        for (var i = 0u; i < errand.draws; i++) {
            sum += atomicLoad(&counts[i * ROOM + tries]);
        }
        if (sum <= errand.most) {
            break;
        }
    }
    var next = 0u;
    var shown = 0u;
    for (var i = 0u; i < errand.draws; i++) {
        let count = atomicLoad(&counts[i * ROOM + tries]);
        let fits = next + count <= errand.most;
        draws[i] = array<u32, 5>(select(0u, count, fits), 1u, select(NOWHERE, next, fits), 0u, 0u);
        next += select(0u, count, fits);
        shown = select(shown, next, i < errand.shown);
    }
    atomicStore(&counts[errand.draws * ROOM], tries);
    atomicStore(&counts[errand.draws * ROOM + 1u], shown);
}

@compute @workgroup_size(64)
fn cs_choose(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) thread: u32) {
    var at: u32;
    if (!take(group.x, thread, &at)) {
        return;
    }
    let piece = pieces[at];
    let start = draws[job.draw][2];
    let tries = atomicLoad(&counts[errand.draws * ROOM]);
    if (start == NOWHERE || !seen(piece) || !stands(piece, f32(1u << tries))) {
        return;
    }
    if (errand.hides != 0u && job.draw < errand.shown && hides(piece)) {
        let slot = atomicAdd(&counts[numbers(errand.at) + HELD], 1u);
        chosen[errand.listed + errand.room + slot] = vec2<u32>(at, job_at);
        return;
    }
    choose(at, start, piece.count);
}

fn choose(at: u32, start: u32, count: u32) {
    let place = atomicAdd(&counts[job.draw * ROOM + TRIES], count);
    let slot = atomicAdd(&counts[numbers(errand.at) + CHOSEN], 1u);
    chosen[errand.listed + slot] = vec2<u32>(at, start + place);
}

// How many groups copy what each errand has chosen, in rows when it is too much for one.
@compute @workgroup_size(1)
fn cs_share() {
    for (var i = 0u; i < errand.errands; i++) {
        let at = numbers(i);
        let count = atomicLoad(&counts[at + CHOSEN]);
        copy_groups(at, count);
        atomicStore(&counts[at + EARLY], count);
    }
    if (errand.hides != 0u) {
        for (var i = 0u; i < errand.shown; i++) {
            draws[i][0] = atomicLoad(&counts[i * ROOM + TRIES]);
        }
    }
}

fn copy_groups(at: u32, count: u32) {
    atomicStore(&counts[at], min(count, ACROSS));
    atomicStore(&counts[at + 1u], (count + ACROSS - 1u) / ACROSS);
    atomicStore(&counts[at + 2u], 1u);
}

// What the last picture hides and this one does not.
@compute @workgroup_size(64)
fn cs_reveal(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) thread: u32) {
    let slot = group.x * 64u + thread;
    if (slot >= atomicLoad(&counts[numbers(errand.at) + HELD])) {
        return;
    }
    let one = chosen[errand.listed + errand.room + slot];
    job = jobs[one.y];
    let piece = pieces[one.x];
    if (!hides(piece)) {
        choose(one.x, draws[job.draw][2], piece.count);
    }
}

// Those have lists of their own, for the depth that is missing, and become part of the others too.
@compute @workgroup_size(1)
fn cs_join() {
    for (var i = 0u; i < errand.errands; i++) {
        let at = numbers(i);
        let early = atomicLoad(&counts[at + EARLY]);
        copy_groups(at, atomicLoad(&counts[at + CHOSEN]) - early);
        atomicStore(&counts[at + COPIED], early);
    }
    let tries = atomicLoad(&counts[errand.draws * ROOM]);
    var sum = 0u;
    var all = 0u;
    for (var i = 0u; i < errand.shown; i++) {
        let early = draws[i][0];
        let count = atomicLoad(&counts[i * ROOM + TRIES]);
        draws[errand.draws + i] = array<u32, 5>(count - early, 1u, draws[i][2] + early, 0u, 0u);
        draws[i][0] = count;
        sum += count;
        all += select(atomicLoad(&counts[i * ROOM + tries]), 0u, draws[i][2] == NOWHERE);
    }
    atomicStore(&counts[errand.draws * ROOM + 1u], sum);
    atomicStore(&counts[errand.draws * ROOM + 2u], all - min(sum, all));
}

// One group for each piece, one triangle for each of its threads.
@compute @workgroup_size(128)
fn cs_copy(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) triangle: u32) {
    let place = counted[numbers(errand.at) + COPIED] + group.y * ACROSS + group.x;
    // The last row may have too many.
    if (place >= counted[numbers(errand.at) + CHOSEN]) {
        return;
    }
    let one = listed[errand.listed + place];
    let piece = pieces[one.x];
    let at = triangle * 3u;
    if (at >= piece.count) {
        return;
    }
    for (var k = 0u; k < 3u; k++) {
        indices[one.y + at + k] = triangles[piece.first + at + k];
    }
}
