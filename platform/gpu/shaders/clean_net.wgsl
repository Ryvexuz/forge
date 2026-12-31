// Cleans noise out of pictures with the net of `mediaio::clean_net`, which has the same steps in Rust.
//
// `clean_net.rs` puts lines before this: `half4` and `half4x4` are of two bytes for each number where the
// card has those and otherwise of four, and the constants say what a step is like. The numbers of a pixel
// lie together, four in one vector, and pixels row by row.

// The size of what is written, and then of the whole picture without what fills it up.
@group(0) @binding(0) var<uniform> size: vec4<u32>;
@group(0) @binding(1) var<uniform> middles: vec4<f32>;

/// A weight above zero out of any number. It gets small quickly, so that a pixel can leave out its neighbours.
fn positive(x: f32) -> f32 {
    let above = select(1.0 / (1.0 - min(x, 0.0)), 1.0 + x, x > 0.0);
    let two = above * above;
    return two * two;
}

//# tell
// What the net is told, four pixels in one, and the light without the colour of the surfaces.
@group(0) @binding(2) var<storage, read> first: array<f32>;
@group(0) @binding(3) var<storage, read> second: array<f32>;
@group(0) @binding(4) var<storage, read> albedo: array<f32>;
@group(0) @binding(5) var<storage, read> normal: array<f32>;
@group(0) @binding(6) var<storage, read> depth: array<f32>;
@group(0) @binding(7) var<storage, read_write> known: array<half4>;
@group(0) @binding(8) var<storage, read_write> light: array<vec4<f32>>;
@group(0) @binding(9) var<storage, read_write> surface: array<vec4<f32>>;

// The host has made numbers of what was none.
@compute @workgroup_size(8, 8)
fn tell(@builtin(global_invocation_id) id: vec3<u32>) {
    let across = size.x / 2;
    if id.x >= across || id.y >= size.y / 2 {
        return;
    }
    var all: array<vec4<f32>, KNOWN>;
    for (var four = 0u; four < 4; four++) {
        let x = 2 * id.x + four % 2;
        let y = 2 * id.y + four / 2;
        // Outside the picture it goes on as at its border.
        let p = min(y, size.w - 1) * size.z + min(x, size.z - 1);
        let a = vec3(first[3 * p], first[3 * p + 1], first[3 * p + 2]);
        let b = vec3(second[3 * p], second[3 * p + 1], second[3 * p + 2]);
        let s = vec3(albedo[3 * p], albedo[3 * p + 1], albedo[3 * p + 2]);
        let l = 0.5 * (a + b) / (s + NONE);
        light[y * size.x + x] = vec4(l, 1.0);
        surface[y * size.x + x] = vec4(s, 0.0);
        let g = (a.x + a.y + a.z) / 3.0;
        let h = (b.x + b.y + b.z) / 3.0;
        let lit = vec4(l, 0.5 * (g + h)) * middles.x;
        let shown = lit / (lit + 1.0);
        all[0][four] = shown.x;
        all[1][four] = shown.y;
        all[2][four] = shown.z;
        all[3][four] = shown.w;
        all[4][four] = abs(g - h) / (g + h + 0.02 / middles.x);
        all[5][four] = s.x;
        all[6][four] = s.y;
        all[7][four] = s.z;
        all[8][four] = normal[3 * p];
        all[9][four] = normal[3 * p + 1];
        all[10][four] = normal[3 * p + 2];
        all[11][four] = depth[p] / (depth[p] + middles.y);
        all[12][four] = middles.z;
        all[13][four] = middles.w;
    }
    for (var k = 0u; k < KNOWN; k++) {
        known[(id.y * across + id.x) * KNOWN + k] = half4(all[k]);
    }
}

//# layer
// One step of the net. The sums have numbers of four bytes: the last steps make much of small differences. What comes from the scale below, if it does, stands before what is of this one.
@group(0) @binding(2) var<storage, read> weights: array<half4x4>;
@group(0) @binding(3) var<storage, read> more: array<half4>;
@group(0) @binding(4) var<storage, read> own: array<half4>;
@group(0) @binding(5) var<storage, read> below: array<half4>;
@group(0) @binding(6) var<storage, read_write> after: array<half4>;

@compute @workgroup_size(8, 8)
fn layer(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let deep = OWN + BELOW;
    var sum = vec4<f32>(more[id.z]);
    var at = id.z * SIDE * SIDE * deep;
    for (var j = 0u; j < SIDE; j++) {
        for (var i = 0u; i < SIDE; i++) {
            // Beyond the border there is nothing; one below zero is very large here.
            let x = id.x + i - SIDE / 2;
            let y = id.y + j - SIDE / 2;
            if x < size.x && y < size.y {
                if BELOW > 0 {
                    let p = (y / 2 * (size.x / 2) + x / 2) * BELOW;
                    for (var k = 0u; k < BELOW; k++) {
                        sum += mat4x4<f32>(weights[at + k]) * vec4<f32>(below[p + k]);
                    }
                }
                let p = (y * size.x + x) * OWN;
                for (var k = 0u; k < OWN; k++) {
                    sum += mat4x4<f32>(weights[at + BELOW + k]) * vec4<f32>(own[p + k]);
                }
            }
            at += deep;
        }
    }
    if CUT {
        sum = max(sum, vec4<f32>());
    }
    after[(id.y * size.x + id.x) * TO + id.z] = half4(sum);
}

//# detail
// Back to pixels of the picture: what the net made of them on the scale half as wide, and what it was told.
@group(0) @binding(2) var<storage, read> back: array<half4>;
@group(0) @binding(3) var<storage, read> known: array<half4>;
@group(0) @binding(4) var<storage, read_write> after: array<half4>;

@compute @workgroup_size(8, 8)
fn detail(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    // Four pixels stand in one vector there.
    let four = id.y % 2 * 2 + id.x % 2;
    let p = id.y / 2 * (size.x / 2) + id.x / 2;
    var all: array<half4, (DETAIL + KNOWN + 3) / 4>;
    for (var k = 0u; k < DETAIL; k++) {
        all[k / 4][k % 4] = back[p * DETAIL + k][four];
    }
    for (var k = 0u; k < KNOWN; k++) {
        let to = DETAIL + k;
        all[to / 4][to % 4] = known[p * KNOWN + k][four];
    }
    let deep = (DETAIL + KNOWN + 3) / 4;
    for (var k = 0u; k < deep; k++) {
        after[(id.y * size.x + id.x) * deep + k] = all[k];
    }
}

//# largest
// The largest of each four pixels.
@group(0) @binding(2) var<storage, read> own: array<half4>;
@group(0) @binding(3) var<storage, read_write> after: array<half4>;

@compute @workgroup_size(8, 8)
fn largest(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let row = 2 * size.x * OWN;
    let p = 2 * id.y * row + 2 * id.x * OWN;
    for (var k = 0u; k < OWN; k++) {
        let a = max(own[p + k], own[p + OWN + k]);
        let b = max(own[p + row + k], own[p + row + OWN + k]);
        after[(id.y * size.x + id.x) * OWN + k] = max(a, b);
    }
}

//# trust
// How much each pixel counts in smaller scales, beside its light.
@group(0) @binding(2) var<storage, read> fine: array<half4>;
@group(0) @binding(3) var<storage, read_write> light: array<vec4<f32>>;

@compute @workgroup_size(8, 8)
fn trust(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let p = id.y * size.x + id.x;
    light[p].w = positive(f32(fine[p * DEEP + 4].w));
}

//# smaller
// Light of a smaller scale, and how much it counts.
@group(0) @binding(2) var<storage, read> light: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> after: array<vec4<f32>>;

@compute @workgroup_size(8, 8)
fn smaller(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let p = 4 * id.y * size.x + 2 * id.x;
    let row = 2 * size.x;
    let four = array(light[p], light[p + 1], light[p + row], light[p + row + 1]);
    var sum = vec4(0.0);
    for (var k = 0u; k < 4; k++) {
        sum += 0.25 * vec4(four[k].xyz * four[k].w, four[k].w);
    }
    after[id.y * size.x + id.x] = vec4(sum.xyz / sum.w, sum.w);
}

//# both
// What is seen on this scale and on the one below, together.
@group(0) @binding(2) var<storage, read> says: array<half4>;
@group(0) @binding(3) var<storage, read> below: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> light: array<vec4<f32>>;

@compute @workgroup_size(8, 8)
fn both(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    let p = id.y * size.x + id.x;
    let part = positive(f32(says[p * DEEP + 2].y));
    let low = below[id.y / 2 * (size.x / 2) + id.x / 2];
    light[p] = mix(low, light[p], part / (part + 1.0));
}

//# mixed
// Each pixel out of its nine neighbours, by weights that are made to sum up to one.
@group(0) @binding(2) var<storage, read> says: array<half4>;
@group(0) @binding(3) var<storage, read> light: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read> surface: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read_write> after: array<vec4<f32>>;

fn nine(id: vec2<u32>, first: u32) -> array<f32, 9> {
    var all: array<f32, 9>;
    let p = (id.y * size.x + id.x) * DEEP;
    for (var k = 0u; k < 9; k++) {
        let at = first + k;
        all[k] = positive(f32(says[p + at / 4][at % 4]));
    }
    return all;
}

fn neighbour(id: vec2<u32>, k: u32) -> u32 {
    let at = vec2<i32>(id) + vec2(i32(k % 3), i32(k / 3)) - 1;
    let inside = vec2<u32>(clamp(at, vec2(0), vec2<i32>(size.xy) - 1));
    return inside.y * size.x + inside.x;
}

@compute @workgroup_size(8, 8)
fn mixed(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    var by = nine(id.xy, 0u);
    var sum = vec4(0.0);
    var all = 0.0;
    for (var k = 0u; k < 9; k++) {
        sum += light[neighbour(id.xy, k)] * by[k];
        all += by[k];
    }
    var out = sum.xyz / all;
    if FULL {
        by = nine(id.xy, 10u);
        sum = vec4(0.0);
        all = 0.0;
        for (var k = 0u; k < 9; k++) {
            sum += surface[neighbour(id.xy, k)] * by[k];
            all += by[k];
        }
        out *= sum.xyz / all + NONE;
    }
    after[id.y * size.x + id.x] = vec4(out, 1.0);
}
