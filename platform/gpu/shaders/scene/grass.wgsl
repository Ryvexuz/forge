// Finds which blades of grass a picture shows, once for each frame: near the eye several thin ones grow where
// the meadow has one root, further away fewer and wider ones. Light falls on a root once and not on each vertex.
// After "Procedural Grass in Ghost of Tsushima" (Wohllaib 2021).

// Roots that grew close together.
struct Plot {
    first: u32,             // where they begin
    before: u32,            // groups of 64 that those before it take
    count: u32,
    spread: f32,            // how far blades are from their root in metres
    tallest: f32,
    pad_a: u32,
    pad_b: u32,
    pad_c: u32,
};

struct Lawn {
    plots: u32,
    groups: u32,            // of 64 roots
    most: f32,              // blades that grow from a root at most
    pad: f32,
    first: array<vec4<u32>, 2>,     // where the blades of each ring begin
    room: array<vec4<u32>, 2>,      // and how many of them there is room for
};

struct Finds {
    count: atomic<u32>,
    pad: u32,
    list: array<vec2<u32>>,     // where a root begins in `roots`, and its plot
};

struct Found {
    count: u32,
    pad: u32,
    list: array<vec2<u32>>,
};

@group(2) @binding(0) var<storage, read> roots: array<u32>;
@group(2) @binding(1) var<storage, read> plots: array<Plot>;
@group(2) @binding(2) var<uniform> field: Lawn;
// First all roots are looked through for those that show something. Few do, and those that follow each other lie all
// over a plot, so a card would work out light for all of them if this were one step.
@group(3) @binding(0) var<storage, read_write> finds: Finds;
@group(3) @binding(1) var<storage, read_write> ask: array<u32, 4>;
// And then their blades.
@group(3) @binding(0) var<storage, read_write> blades: array<array<u32, 8>>;
// For each ring around the eye what an indirect draw takes: vertices, blades, and two zeros. The nearest is
// drawn first: what that hides costs next to nothing.
@group(3) @binding(1) var<storage, read_write> draws: array<atomic<u32>, 32>;
// From trodden.rs: which way grass lies and how far down, how high what lies on it was, and when.
@group(3) @binding(2) var trodden: texture_2d<f32>;
@group(3) @binding(3) var<storage, read> found: Found;

// Groups along the first side of a dispatch, which cannot be as long as there may be of them.
const ACROSS: u32 = 32768u;
// Half the width of a blade at a distance, in pixels: there are as many as that leaves room for.
const WIDE: f32 = 1.1;
// Blades that a root has at most, at full quality.
const ALL: f32 = 4.0;
// Where a ring ends: so many pixels high the tallest blade is there.
const RINGS = array<f32, 7>(150.0, 90.0, 55.0, 36.0, 24.0, 15.0, 9.0);
// Neighbours in a tuft lean the same way and are about as tall.
const TUFT: f32 = 0.55;

fn mixed(v: vec3<u32>) -> vec3<u32> {
    // pcg3d (Jarzynski and Olano 2020).
    var x = v * 1664525u + 1013904223u;
    x.x = x.x + x.y * x.z;
    x.y = x.y + x.z * x.x;
    x.z = x.z + x.x * x.y;
    x = x ^ (x >> vec3<u32>(16u));
    x.x = x.x + x.y * x.z;
    x.y = x.y + x.z * x.x;
    x.z = x.z + x.x * x.y;
    return x;
}

fn dice(v: vec3<u32>) -> vec3<f32> {
    return vec3<f32>(mixed(v) >> vec3<u32>(8u)) / 16777216.0;
}

// Which tuft a place belongs to: from its middle to here in metres, and a number of its own.
fn tuft_of(at: vec2<f32>) -> vec3<f32> {
    let cell = floor(at / TUFT);
    var best = vec3<f32>(9.0);
    for (var i = 0; i < 9; i = i + 1) {
        let c = cell + vec2<f32>(f32(i % 3 - 1), f32(i / 3 - 1));
        let d = dice(vec3<u32>(bitcast<vec2<u32>>(vec2<i32>(c)), 7u));
        let away = at - (c + d.xy) * TUFT;
        if (dot(away, away) < dot(best.xy, best.xy)) {
            best = vec3<f32>(away, d.z);
        }
    }
    return best;
}

// Whether a ball is in view, but for its far end.
fn in_view(center: vec3<f32>, radius: f32) -> bool {
    let ray = center - g.eye.xyz;
    let away = dot(ray, g.forward.xyz);
    if (away < -radius) {
        return false;
    }
    let wide = vec2<f32>(length(g.right.xyz), length(g.up.xyz));
    let at = abs(vec2<f32>(dot(ray, g.right.xyz), dot(ray, g.up.xyz)) / wide);
    let slack = radius * select(sqrt(1.0 + wide * wide), vec2<f32>(1.0), is_parallel());
    return all(at <= wide * widened(max(away, 0.0)) + slack);
}

// Which way grass is pushed over and how far, from 0 to 1.
fn lying_at(root: vec3<f32>, tall: f32) -> vec2<f32> {
    let cell = vec2<i32>(floor(root.xz / 0.125));
    let found = textureLoad(trodden, cell & vec2<i32>(511), 0);
    let since = g.eye.w - found.w;
    // It stays down for a moment, and gets up slowly at first and at last.
    let down = select(0.0, 1.0 - smoothstep(0.5, 9.0, since), since >= 0.0);
    let gap = found.z - root.y;
    if (down <= 0.0 || gap > tall || gap < -1.0) {
        return vec2<f32>(0.0);
    }
    return found.xy * (down * (1.0 - clamp(gap / max(tall, 0.01), 0.0, 1.0)));
}

// Numbers of its own for each blade of the root at `at`.
fn more_of(at: u32, i: u32) -> vec3<f32> {
    return dice(vec3<u32>(roots[at + 2u], i, roots[at]));
}

// How much of the blade is there. More come up as one gets nearer, together as much of them as there should be.
fn blade_there(more: vec3<f32>, i: u32, many: f32) -> f32 {
    return smoothstep(0.0, 0.4, many - f32(i) - more.x + 0.2);
}

// How many blades stand for a root of this height where a pixel is so large.
fn blades_of(tall: f32, pixel: f32) -> f32 {
    return clamp(ALL * (0.0024 + 0.009 * tall) / (WIDE * pixel), 0.05, field.most);
}

@compute @workgroup_size(64)
fn cs_find(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) local: u32) {
    let own = group.x + group.y * ACROSS;
    if (own >= field.groups) {
        return;
    }
    var low = 0u;
    var high = field.plots;
    while (high - low > 1u) {
        let middle = (low + high) / 2u;
        if (plots[middle].before <= own) {
            low = middle;
        } else {
            high = middle;
        }
    }
    let index = (own - plots[low].before) * 64u + local;
    if (index >= plots[low].count) {
        return;
    }
    let at = (plots[low].first + index) * 6u;
    let root = bitcast<vec3<f32>>(vec3<u32>(roots[at], roots[at + 1u], roots[at + 2u]));
    let luck = unpack4x8unorm(roots[at + 3u]).w;
    let size = unpack2x16float(roots[at + 5u]);     // reach and height
    let dist = looks_away(distance(g.eye.xyz, root));
    // Every blade has its own reach, so a meadow thins with distance instead of ending.
    if (dist > size.x * (0.38 + 0.62 * luck)
        || !in_view(root + vec3<f32>(0.0, 0.5 * size.y, 0.0), 1.3 * size.y + plots[low].spread)) {
        return;
    }
    // Beyond where one is left, only some of the roots have it.
    let many = blades_of(size.y, widened(dist) * g.right.w);
    if (many <= 0.8 && blade_there(more_of(at, 0u), 0u, many) <= 0.0) {
        return;
    }
    finds.list[atomicAdd(&finds.count, 1u)] = vec2<u32>(at, low);
}

@compute @workgroup_size(1)
fn cs_ask() {
    ask = array<u32, 4>(min((atomicLoad(&finds.count) + 63u) / 64u, 65535u), 1u, 1u, 0u);
}

@compute @workgroup_size(64)
fn cs_grass(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= found.count) {
        return;
    }
    let at = found.list[id.x].x;
    let tallest = plots[found.list[id.x].y].tallest;
    let spread = plots[found.list[id.x].y].spread;
    let root = bitcast<vec3<f32>>(vec3<u32>(roots[at], roots[at + 1u], roots[at + 2u]));
    let shape = unpack4x8unorm(roots[at + 3u]);
    let size = unpack2x16float(roots[at + 5u]);
    let dist = looks_away(distance(g.eye.xyz, root));
    let reach = size.x * (0.38 + 0.62 * shape.w);
    let grow = smoothstep(reach, reach * 0.72, dist);
    let tuft = tuft_of(root.xz);
    let tall = size.y * grow * (0.72 + 0.5 * tuft.z);

    let up = vec3<f32>(0.0, 1.0, 0.0);
    var sun = 1.0;
    var even = vec3<f32>(0.0);
    var lamplight = vec3<f32>(0.0);
    if (!is_flat()) {
        let middle = root + up * (tall * 0.6);
        sun = sunlight_at(middle);
        even = surrounding_seen(root, up, baked(root, up));
        var walk = lamps_at(root);
        for (var i = next_lamp(&walk); i >= 0; i = next_lamp(&walk)) {
            let ray = local_light(lights[i], root, up, 1.0);
            if (ray.power > 0.0) {
                let reach = ray.power * lamplight_at(lights[i], middle);
                lamplight = lamplight
                    + lights[i].color.rgb * (reach * (0.3 + 0.7 * max(ray.matte.y, 0.0)) / PI);
            }
        }
    }
    let ambient = pack_bright(even);
    let lit = pack_bright(lamplight);
    let tint = unpack4x8unorm(roots[at + 4u]);

    // How large a pixel is there decides how many blades stand for it, and how simple they are.
    let pixel = widened(dist) * g.right.w;
    let thin = 0.0024 + 0.009 * size.y;
    let many = blades_of(size.y, pixel);
    var ring = 0u;
    for (var i = 0u; i < 7u; i = i + 1u) {
        ring = ring + u32(tallest < RINGS[i] * pixel);
    }
    // Together they cover as much as all of them would. All but the first are 0.85 times as tall on average.
    var half_width = thin * (0.15 + 0.85 * ALL) / min(many, 0.15 + 0.85 * many);
    // Those seen from the side are wider than they are, see `blade_at`. This is by how much on average.
    let least = min(LEAST * pixel / half_width, 1.0);
    half_width = half_width / (sqrt(1.0 - least * least) + least * asin(least));
    let own = shape.x * 6.2832;
    let lying = lying_at(root, tall);
    let pushed = length(lying);
    // How much the ground rises along x and z.
    let slope = vec2<f32>(vec2<u32>(roots[at + 4u] >> 24u, roots[at + 4u] >> 28u) & vec2<u32>(15u)) / 7.0 - 1.0;
    for (var i = 0u; f32(i) < min(many + 0.2, field.most); i = i + 1u) {
        let luck = dice(vec3<u32>(roots[at], roots[at + 2u], i));
        let more = more_of(at, i);
        let there = blade_there(more, i, many);
        if (there <= 0.0) {
            continue;
        }
        let turn = luck.x * 6.2832;
        let off = vec2<f32>(cos(turn), sin(turn)) * (spread * sqrt(luck.y) * select(1.0, 0.0, i == 0u));
        // The ground may go down there.
        let deep = 0.4 * length(off);
        let height = tall * there * select(0.6 + 0.5 * luck.z, 1.0, i == 0u) + deep;
        // Away from the middle of the tuft, each a little differently.
        let away = tuft.xy + off + vec2<f32>(cos(own + turn), sin(own + turn)) * (0.35 * TUFT);
        let way = mix(normalize(away + vec2<f32>(1e-5, 0.0)), lying / max(pushed, 1e-5), pushed);
        let yaw = atan2(-way.x, way.y);
        let itself = min(mix(0.1, 0.8, more.y * more.y) + 0.25 * abs(shape.z * 2.0 - 1.0), 1.0);
        let leans = mix(itself, LIES, pushed);
        // Wind moves it less and less, up to where it lies.
        let still = clamp(pushed * (LIES - itself) / (1.02 - itself), 0.0, 1.0);
        let along = 0.5 + 0.5 * clamp(dot(slope, normalize(way)), -1.0, 1.0);
        let bends = select(shape.y * (1.0 - still), along, leans > 1.02);
        // Some are dry.
        let dry = mix(vec3<f32>(1.0), vec3<f32>(1.12, 1.02, 0.86), more.z * more.z);
        let shade = 0.86 + 0.24 * luck.z;

        let place = atomicAdd(&draws[ring * 4u + 1u], 1u);
        if (place >= field.room[ring / 4u][ring % 4u]) {
            continue;
        }
        let foot = root + vec3<f32>(off.x, -deep, off.y);
        let foot_bits = bitcast<vec3<u32>>(foot);
        blades[field.first[ring / 4u][ring % 4u] + place] = array<u32, 8>(
            foot_bits.x, foot_bits.y, foot_bits.z,
            pack4x8unorm(vec4<f32>(fract(yaw / 6.2832 + 1.0), bends, 0.5 * leans, sun)),
            pack4x8unorm(vec4<f32>(tint.rgb * sqrt(dry * shade), 1.0)),
            pack2x16float(vec2<f32>(height, half_width * (0.75 + 0.5 * luck.y))),
            ambient, lit);
    }
}

// There may have been more than there was room for.
@compute @workgroup_size(1)
fn cs_end() {
    for (var ring = 0u; ring < 8u; ring = ring + 1u) {
        atomicMin(&draws[ring * 4u + 1u], field.room[ring / 4u][ring % 4u]);
    }
}
