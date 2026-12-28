// Moves the waves on that things make in water, see wakes.rs. Two squares of heights go along with the eye. Each
// repeats, so that nothing has to be moved when it goes on, and that a Fourier transform fits it: in the sum of
// sines that this makes of it, every wave goes on by itself, as fast as its length says, for a step of any length.

// As in wakes.rs.
const CELLS: i32 = 256;
const CELL_M: vec2<f32> = vec2<f32>(0.25, 1.0);
// The first square has the waves that are shorter than this, and the second one those that are longer.
const SPLIT_M: f32 = 4.0;
const GRAVITY: f32 = 9.81;
const TURN: f32 = 6.2831853;

// Where something is in the water, now and at the last step.
struct Stir {
    place: vec4<f32>,       // its middle by x and by z, and the way to its right side
    size: vec4<f32>,        // half of its width and of its length, how deep it is in the water; w: how fast it goes
    place_before: vec4<f32>,
    size_before: vec4<f32>,
};

struct Step {
    middle: vec4<f32>,      // of the squares by x and by z, now and before
    run: vec4<f32>,         // seconds, how far the water has flowed by x and by z; w: 1 to begin with still water
    count: vec4<u32>,
    stirs: array<Stir, 32>,
};

@group(0) @binding(0) var<uniform> step_: Step;
// For each cell of both squares how high the water is, and the potential of its speed there.
@group(0) @binding(1) var<storage, read_write> state: array<vec2<f32>>;
// For each square what wakes.wgsl reads.
@group(0) @binding(2) var before: texture_2d_array<f32>;
@group(0) @binding(3) var smoothly: sampler;
@group(0) @binding(4) var shown: texture_storage_2d_array<rgba16float, write>;

var<workgroup> line: array<array<vec2<f32>, 256>, 2>;

fn at_cell(square: u32, x: i32, z: i32) -> u32 {
    return square * 65536u + u32((z & 255) * CELLS + (x & 255));
}

// The cell of the world that one of the square stands for, along one axis.
fn world_cell(i: i32, middle: f32, cell: f32) -> i32 {
    let first = i32(floor(middle / cell)) - CELLS / 2;
    return first + ((i - first) & (CELLS - 1));
}

fn world_cells(at: vec2<i32>, middle: vec2<f32>, cell: f32) -> vec2<i32> {
    return vec2<i32>(world_cell(at.x, middle.x, cell), world_cell(at.y, middle.y, cell));
}

fn times(a: vec2<f32>, b: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(a.x * b.x - a.y * b.y, a.x * b.y + a.y * b.x);
}

// Four steps of a transform with four parts each. What comes out is in the order of `turned_around`.
fn forward(own: u32) {
    for (var q = 64u; q > 0u; q = q >> 2u) {
        let t = own % q;
        let first = own / q * q * 4u + t;
        let angle = -TURN * f32(t) / f32(q * 4u);
        let w = vec2<f32>(cos(angle), sin(angle));
        let w2 = times(w, w);
        for (var k = 0; k < 2; k = k + 1) {
            let a = line[k][first];
            let b = line[k][first + q];
            let c = line[k][first + 2u * q];
            let d = line[k][first + 3u * q];
            let turned = vec2<f32>((b - d).y, -(b - d).x);
            line[k][first] = a + c + b + d;
            line[k][first + q] = times(a - c + turned, w);
            line[k][first + 2u * q] = times(a + c - b - d, w2);
            line[k][first + 3u * q] = times(a - c - turned, times(w2, w));
        }
        workgroupBarrier();
    }
}

// The other way round, times 256.
fn backward(own: u32) {
    for (var q = 1u; q < 256u; q = q << 2u) {
        let t = own % q;
        let first = own / q * q * 4u + t;
        let angle = TURN * f32(t) / f32(q * 4u);
        let w = vec2<f32>(cos(angle), sin(angle));
        let w2 = times(w, w);
        for (var k = 0; k < 2; k = k + 1) {
            let a = line[k][first];
            let b = times(line[k][first + q], w);
            let c = times(line[k][first + 2u * q], w2);
            let d = times(line[k][first + 3u * q], times(w2, w));
            let turned = vec2<f32>(-(b - d).y, (b - d).x);
            line[k][first] = a + c + b + d;
            line[k][first + q] = a - c + turned;
            line[k][first + 2u * q] = a + c - b - d;
            line[k][first + 3u * q] = a - c - turned;
        }
        workgroupBarrier();
    }
}

// Which wave is at a place after `forward`, and the other way round.
fn turned_around(i: u32) -> u32 {
    return (i & 3u) << 6u | (i & 12u) << 2u | (i >> 2u) & 12u | i >> 6u;
}

// How near to the edge of a thing a place is: below 1 inside of it. It has round corners.
fn within(place: vec4<f32>, half: vec2<f32>, at: vec2<f32>) -> f32 {
    let gap = at - place.xy;
    let own = abs(vec2<f32>(dot(gap, place.zw), dot(gap, vec2<f32>(-place.w, place.z)))) / half;
    return sqrt(sqrt(dot(own * own, own * own)));
}

// Metres of water that a thing pushes away at a place. What is deeper than the thing is wide makes no waves of its size.
fn pushed(place: vec4<f32>, size: vec4<f32>, at: vec2<f32>, cell: f32) -> f32 {
    let half = max(size.xy, vec2<f32>(1.5 * cell));
    let share = size.x * size.y / (half.x * half.y);
    return min(size.z, min(size.x, size.y)) * share * smoothstep(1.25, 0.5, within(place, half, at));
}

@compute @workgroup_size(64)
fn cs_along(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) own: u32) {
    let square = group.z;
    let cell = CELL_M[square];
    for (var i = own; i < 512u; i = i + 64u) {
        let at = vec2<i32>(i32(i & 255u), i32(group.x * 2u + (i >> 8u)));
        let here = world_cells(at, step_.middle.xy, cell);
        let same = all(here == world_cells(at, step_.middle.zw, cell)) && step_.run.w == 0.0;
        var now = select(vec2<f32>(0.0), state[at_cell(square, at.x, at.y)], same);
        let place = (vec2<f32>(here) + 0.5) * cell;
        for (var k = 0u; k < step_.count.x; k = k + 1u) {
            let stir = step_.stirs[k];
            let more = pushed(stir.place, stir.size, place, cell)
                - pushed(stir.place_before, stir.size_before, place, cell);
            now.x = now.x + 0.7 * more;
        }
        // Waves that are too steep break.
        let steep = length(textureLoad(before, at, square * 2u, 0).yz);
        let broken = exp(-6.0 * step_.run.x * smoothstep(0.25, 0.6, steep));
        // Before a side of the square they fade, so that none comes in at the other side.
        let away = abs(place - step_.middle.xy) / (f32(CELLS / 2) * cell);
        let edge = smoothstep(0.75, 0.97, max(away.x, away.y));
        line[i >> 8u][i & 255u] = now * (broken * (1.0 - edge) * exp(-4.0 * step_.run.x * edge));
    }
    workgroupBarrier();
    forward(own);
    for (var i = own; i < 512u; i = i + 64u) {
        state[at_cell(square, i32(i & 255u), i32(group.x * 2u + (i >> 8u)))] = line[i >> 8u][i & 255u];
    }
}

// Two columns at once: waves that go one way and those that go the other way are needed together, as height and
// potential have been put into one transform.
@compute @workgroup_size(64)
fn cs_across(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) own: u32) {
    let square = group.z;
    let columns = vec2<u32>(turned_around(group.x), turned_around((256u - group.x) & 255u));
    for (var i = own; i < 512u; i = i + 64u) {
        line[i >> 8u][i & 255u] = state[at_cell(square, i32(columns[i >> 8u]), i32(i & 255u))];
    }
    workgroupBarrier();
    forward(own);
    let along = TURN / (f32(CELLS) * CELL_M[square]);
    for (var i = own; i < 256u; i = i + 64u) {
        let wave = turned_around(i);
        let other = turned_around((256u - wave) & 255u);
        let one = line[0][i];
        let two = line[1][other] * vec2<f32>(1.0, -1.0);
        var height = 0.5 * (one + two);
        let gap = 0.5 * (one - two);
        var potential = vec2<f32>(gap.y, -gap.x);

        let way = vec2<f32>(f32(group.x), f32(wave) - select(0.0, 256.0, wave >= 128u)) * along;
        let number = length(way);
        let long = number < TURN / SPLIT_M;
        if (number == 0.0 || long != (square == 1u) || group.x == 128u || wave == 128u) {
            height = vec2<f32>(0.0);
            potential = vec2<f32>(0.0);
        } else {
            let seconds = step_.run.x;
            let turn = sqrt(GRAVITY * number) * seconds;
            let ratio = sqrt(number / GRAVITY);
            let left = exp(-seconds * (0.04 + 0.003 * number * number));
            let next = height * cos(turn) + potential * (sin(turn) * ratio);
            potential = (potential * cos(turn) - height * (sin(turn) / ratio)) * left;
            height = next * left;
            let flow = -dot(way, step_.run.yz);
            let gone = vec2<f32>(cos(flow), sin(flow));
            height = times(height, gone);
            potential = times(potential, gone);
        }
        let turned = vec2<f32>(-potential.y, potential.x);
        line[0][i] = height + turned;
        line[1][other] = (height - turned) * vec2<f32>(1.0, -1.0);
    }
    workgroupBarrier();
    backward(own);
    for (var i = own; i < 512u; i = i + 64u) {
        state[at_cell(square, i32(columns[i >> 8u]), i32(i & 255u))] = line[i >> 8u][i & 255u];
    }
}

@compute @workgroup_size(64)
fn cs_back(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) own: u32) {
    for (var i = own; i < 512u; i = i + 64u) {
        line[i >> 8u][i & 255u] = state[at_cell(group.z, i32(i & 255u), i32(group.x * 2u + (i >> 8u)))];
    }
    workgroupBarrier();
    backward(own);
    for (var i = own; i < 512u; i = i + 64u) {
        state[at_cell(group.z, i32(i & 255u), i32(group.x * 2u + (i >> 8u)))] = line[i >> 8u][i & 255u] / 65536.0;
    }
}

// What the surface looks like: how high it is, how much it goes up along x and along z, and white water.
@compute @workgroup_size(8, 8)
fn cs_shown(@builtin(global_invocation_id) id: vec3<u32>) {
    let at = vec2<i32>(id.xy);
    let square = id.z;
    let cell = CELL_M[square];
    let up = state[at_cell(square, at.x, at.y)].x;
    let slope = vec2<f32>(
        state[at_cell(square, at.x + 1, at.y)].x - state[at_cell(square, at.x - 1, at.y)].x,
        state[at_cell(square, at.x, at.y + 1)].x - state[at_cell(square, at.x, at.y - 1)].x
    ) / (2.0 * cell);
    let here = world_cells(at, step_.middle.xy, cell);
    let place = (vec2<f32>(here) + 0.5) * cell;
    let seconds = step_.run.x;

    // White water goes with the flow, spreads and falls apart.
    let from_ = (place - step_.run.yz) / (f32(CELLS) * cell);
    let wide = sqrt(0.06 * seconds) / (f32(CELLS) * cell);
    var white = 0.0;
    if (all(here == world_cells(at, step_.middle.zw, cell)) && step_.run.w == 0.0) {
        for (var i = 0; i < 4; i = i + 1) {
            let by = vec2<f32>(vec2<i32>(i & 1, i >> 1u) * 2 - 1) * wide;
            white = white + 0.25 * textureSampleLevel(before, smoothly, from_ + by, square * 2u, 0.0).w;
        }
        white = max(white * exp(-0.12 * seconds) - 0.02 * seconds, 0.0);
    }
    white = max(white, smoothstep(0.25, 0.7, length(slope)));
    for (var k = 0u; k < step_.count.x; k = k + 1u) {
        let stir = step_.stirs[k];
        let half = max(stir.size.xy, vec2<f32>(1.5 * cell));
        let share = stir.size.x * stir.size.y / (half.x * half.y);
        let near = smoothstep(1.5, 1.0, within(stir.place, half, place)) * step(0.02, stir.size.z);
        white = max(white, near * sqrt(share) * 0.9 * (1.0 - exp(-0.7 * max(stir.size.w - 0.4, 0.0))));
    }
    let away = abs(place - step_.middle.xy) / (f32(CELLS / 2) * cell);
    white = white * (1.0 - smoothstep(0.75, 0.97, max(away.x, away.y)));
    textureStore(shown, at, square * 2u, vec4<f32>(up, slope, white));
    textureStore(shown, at, square * 2u + 1u, vec4<f32>(slope * slope, slope.x * slope.y, 0.0));
}
