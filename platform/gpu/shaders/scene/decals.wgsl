// Pictures laid onto surfaces before light falls on them. decals.rs packs what is read here.

@group(0) @binding(15) var<storage, read> decals: array<vec4<f32>>;
@group(0) @binding(16) var decal_colors: texture_2d_array<f32>;     // times their alpha
@group(0) @binding(17) var decal_details: texture_2d_array<f32>;    // normal x and y, roughness, metalness

// Where things are in `decals` and `cells`, as in decals.rs.
const DECAL_ROWS: u32 = 9u;
const TRACK_POINTS: u32 = 27648u;
const POINT_ROWS: u32 = 3u;
const DECAL_CELLS: u32 = 36864u;
const DECAL_LIST: u32 = 46081u;
const DECAL_GRID = vec2<f32>(32.0, 18.0);
const OF_TRACK: u32 = 2147483648u;
// Next to the bits for the layers that a decal lies on.
const OWN_NORMAL: u32 = 256u;
const OWN_SURFACE: u32 = 512u;

// What a decal changes of a surface.
struct Marked {
    base: vec3<f32>,
    metalness: f32,
    roughness: f32,
    normal: vec3<f32>,
    glow: vec3<f32>,
};

// A place on a decal: from -0.5 to 0.5 across it to the right and down, and how far it lies above
// or below the middle.
struct Spot {
    at: vec2<f32>,
    height: f32,
    dx: vec2<f32>,          // how `at` changes to the next pixel
    dy: vec2<f32>,
    right: vec3<f32>,
    down: vec3<f32>,
    up: vec3<f32>,
    look: u32,              // first of its rows
    opacity: f32,
    inside: bool,
};

fn spot_in_box(item: u32, pos: vec3<f32>, dx: vec3<f32>, dy: vec3<f32>) -> Spot {
    var out: Spot;
    let row = item * DECAL_ROWS;
    let p = vec4<f32>(pos, 1.0);
    // Most of those in a cell are elsewhere in it, and one number is often enough to know.
    out.inside = false;
    let x = decals[row];
    let right = dot(x, p);
    if (abs(right) >= 0.5) {
        return out;
    }
    let z = decals[row + 2u];
    let down = dot(z, p);
    if (abs(down) >= 0.5) {
        return out;
    }
    let height = dot(decals[row + 1u], p);
    if (abs(height) >= 0.5) {
        return out;
    }
    out.inside = true;
    out.look = row;
    out.at = vec2<f32>(right, down);
    out.height = height;
    out.dx = vec2<f32>(dot(x.xyz, dx), dot(z.xyz, dx));
    out.dy = vec2<f32>(dot(x.xyz, dy), dot(z.xyz, dy));
    out.right = normalize(x.xyz);
    out.down = normalize(z.xyz);
    out.up = decals[row + 3u].xyz;
    out.opacity = decals[row + 3u].w;
    return out;
}

// Between a point of a track and the next. The planes through both that cut it across are shared with
// its neighbours, so it bends without gaps.
fn spot_in_track(item: u32, pos: vec3<f32>, dx: vec3<f32>, dy: vec3<f32>) -> Spot {
    var out: Spot;
    let first = TRACK_POINTS + item * POINT_ROWS;
    out.inside = false;
    let from_at = decals[first];            // w: width
    let from_way = decals[first + 2u];      // w: how far along
    let past = dot(pos - from_at.xyz, from_way.xyz);
    if (past < 0.0) {
        return out;
    }
    let to_at = decals[first + 3u];
    let to_way = decals[first + 5u];
    let left = dot(to_at.xyz - pos, to_way.xyz);
    if (left <= 0.0) {
        return out;
    }
    let from_up = decals[first + 1u];       // w: opacity, and in whole numbers its track
    let to_up = decals[first + 4u];
    let share = past / (past + left);
    let width = max(mix(from_at.w, to_at.w, share), 1e-4);
    let track = floor(from_up.w);
    let row = u32(track) * DECAL_ROWS;
    let size = decals[row];                 // depth, length of the picture
    let off = pos - mix(from_at.xyz, to_at.xyz, share);
    out.up = normalize(mix(from_up.xyz, to_up.xyz, share));
    out.right = normalize(mix(cross(from_way.xyz, from_up.xyz), cross(to_way.xyz, to_up.xyz), share));
    let across = dot(off, out.right) / width;
    out.height = dot(off, out.up) / size.x;
    out.inside = abs(across) < 0.5 && abs(out.height) < 0.5;
    out.at = vec2<f32>(across, -mix(from_way.w, to_way.w, share) / size.y);
    out.down = cross(out.right, out.up);
    let ahead = -out.down;
    out.dx = vec2<f32>(dot(out.right, dx) / width, -dot(ahead, dx) / size.y);
    out.dy = vec2<f32>(dot(out.right, dy) / width, -dot(ahead, dy) / size.y);
    out.look = row;
    out.opacity = mix(from_up.w - track, to_up.w - floor(to_up.w), share) * 2.0 * decals[row + 3u].w;
    return out;
}

// Lays all decals at a place onto a surface. `face` is its normal without relief, and `takes` has a
// bit for each layer of decals that it takes.
fn mark(m: ptr<function, Marked>, pos: vec3<f32>, dx: vec3<f32>, dy: vec3<f32>, face: vec3<f32>,
    takes: u32) {
    if (lacks(DECALS) || g.decals.z < 0.5 || takes == 0u) {
        return;
    }
    let cell = DECAL_CELLS + cell_at(pos, g.decals.xy, DECAL_GRID);
    let last = cells[cell + 1u];
    for (var i = cells[cell]; i < last; i = i + 1u) {
        let item = cells[DECAL_LIST + i];
        var spot: Spot;
        let of_track = (item & OF_TRACK) != 0u;
        if (of_track) {
            spot = spot_in_track(item & ~OF_TRACK, pos, dx, dy);
        } else {
            spot = spot_in_box(item, pos, dx, dy);
        }
        if (!spot.inside) {
            continue;
        }
        let row = spot.look;
        let traits = decals[row + 7u];      // metalness, roughness, where the angle ends it
        let maps = decals[row + 8u];        // layers of its pictures or -1, and bits
        let says = u32(maps.w);
        if ((says & takes & 255u) == 0u) {
            continue;
        }
        let tint = decals[row + 5u];        // w: relief
        let glow = decals[row + 6u];        // w: 1 / share of the height that fades
        let part = decals[row + 4u];

        // Its borders are as smooth as those of a shape.
        let grain = max(abs(spot.dx), abs(spot.dy));
        var border = clamp((0.5 - abs(spot.at.x)) / max(grain.x, 1e-6), 0.0, 1.0);
        var uv = spot.at + 0.5;
        let inset = min(0.5 * grain + 0.001, vec2<f32>(0.5));
        uv.x = clamp(uv.x, inset.x, 1.0 - inset.x);
        if (!of_track) {
            border = border * clamp((0.5 - abs(spot.at.y)) / max(grain.y, 1e-6), 0.0, 1.0);
            uv.y = clamp(uv.y, inset.y, 1.0 - inset.y);
        }
        let lean = clamp((dot(face, spot.up) - traits.z) * traits.w, 0.0, 1.0);
        let ends = clamp((0.5 - abs(spot.height)) * glow.w, 0.0, 1.0);
        let weight = clamp(spot.opacity, 0.0, 1.0) * border * ends * lean * lean * (3.0 - 2.0 * lean);
        if (weight <= 0.0) {
            continue;
        }
        uv = part.xy + uv * part.zw;
        let gx = spot.dx * part.zw * g.past.y;
        let gy = spot.dy * part.zw * g.past.y;
        var cover = weight;
        if (maps.x >= 0.0) {
            let texel = textureSampleGrad(decal_colors, tiled, uv, i32(maps.x), gx, gy);
            cover = weight * texel.a;
            (*m).base = (*m).base * (1.0 - cover) + tint.rgb * texel.rgb * weight;
        }
        var detail = vec4<f32>(0.5, 0.5, 1.0, 1.0);
        if (maps.y >= 0.0) {
            detail = textureSampleGrad(decal_details, tiled, uv, i32(maps.y), gx, gy);
        }
        if ((says & OWN_NORMAL) != 0u) {
            let e = (detail.rg * 255.0 - 128.0) / 127.0;
            // Along the surface, however the picture leans against it.
            var slope = spot.right * e.x - spot.down * e.y;
            slope = slope - face * dot(slope, face);
            let steep = sqrt(max(1.0 - dot(e, e), 0.01));
            // It takes the place of the relief below.
            let relief = normalize(face * steep + slope * tint.w);
            (*m).normal = normalize(mix((*m).normal, relief, cover));
        }
        if ((says & OWN_SURFACE) != 0u) {
            (*m).roughness = mix((*m).roughness, traits.y * detail.b, cover);
            (*m).metalness = mix((*m).metalness, traits.x * detail.a, cover);
        }
        var light = vec3<f32>(cover);
        if (maps.z >= 0.0) {
            light = textureSampleGrad(decal_colors, tiled, uv, i32(maps.z), gx, gy).rgb * weight;
        }
        (*m).glow = (*m).glow * (1.0 - cover) + glow.rgb * light;
    }
}
