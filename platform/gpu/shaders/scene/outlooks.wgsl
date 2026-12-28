// Outlooks: what is all around at places near the eye, as sharp as smooth surfaces show it. They stand on two grids
// around the eye, and rays have found them, see bounce/outlook.rs and outlook_find.wgsl.
@group(0) @binding(30) var outlook_cubes: texture_cube_array<f32>;  // w: how far that is; softer in each level
@group(0) @binding(31) var outlook_places: texture_2d<f32>;         // where each stands, 1 when that is known; below
                                                                    // that its cell, and how much it counts; and how
                                                                    // much brighter it is than what it shows

const OUTLOOK_CELLS = vec3<i32>(4, 2, 4);
const OUTLOOK_SIDE: f32 = 96.0;
// Metres from which on more and more of what they show is the sky, which is where rays end. Hills may be right before
// it.
const OUTLOOK_SKY: vec2<f32> = vec2<f32>(365.0, 395.0);

// How much of what a surface mirrors comes from outlooks where they know it.
fn by_outlook(roughness: f32, once: f32) -> f32 {
    if (lacks(MIRRORS) || g.outlooks[0].w <= 0.0) {
        return 0.0;
    }
    return (1.0 - smoothstep(0.3, 0.5, roughness)) * smoothstep(0.015, 0.035, once) * g.mirrors.x;
}

fn outlook_slot(grid: i32, cell: vec3<i32>) -> i32 {
    let at = cell & (OUTLOOK_CELLS - 1);
    return ((grid * OUTLOOK_CELLS.z + at.z) * OUTLOOK_CELLS.y + at.y) * OUTLOOK_CELLS.x + at.x;
}

// Leaves and bars are at all distances at once, and a ray that follows each of them ends anywhere. So it follows
// what is there on the whole.
const OUTLOOK_WAY: f32 = 2.0;

fn outlook_at(slot: i32, way: vec3<f32>, level: f32) -> vec4<f32> {
    return textureSampleLevel(outlook_cubes, clamped, way, slot, level);
}

struct Along {
    seen: vec4<f32>,
    away: f32,          // metres along the ray to what is there
};

// What one of them shows along a ray that starts elsewhere, `gap` from it, and in w how sure that is.
fn outlook_along(slot: i32, gap: vec3<f32>, dir: vec3<f32>, roughness: f32) -> Along {
    let along = dot(gap, dir);
    let rest = along * along - dot(gap, gap);
    var away = outlook_at(slot, dir, OUTLOOK_WAY).w;
    var t = 0.0;
    // How far the way is free for sure, and where something is in it for sure. With both comes how much further from
    // the outlook the ray is there than what that sees in the same direction.
    var free = vec2<f32>(0.0, 0.0);
    var shut = vec2<f32>(1e9, 0.0);
    for (var i = 0; i < 8; i = i + 1) {
        // To where the ray is as far from the outlook as what that has seen in the direction of the last place.
        var next = sqrt(max(rest + away * away, 0.0)) - along;
        if (shut.x < 1e9) {
            // Or on a line between the two.
            next = select(0.5 * (free.x + shut.x), mix(free.x, shut.x, clamp(free.y / (free.y - shut.y), 0.1, 0.9)),
                free.y < 0.0);
        }
        t = max(next, free.x + 0.02);
        let there = gap + dir * t;
        away = outlook_at(slot, there, OUTLOOK_WAY).w;
        let off = length(there) - away;
        if (abs(off) < 0.003 + 0.003 * away) {
            break;
        }
        if (off > 0.0) {
            shut = vec2<f32>(t, off);
        } else {
            free = vec2<f32>(t, off);
        }
    }
    let end = gap + dir * t;
    let far = length(end);
    // The lobe is wider the rougher the surface is, and on the way.
    let wide = 2.0 * roughness * roughness * t / max(far, 0.05);
    let found = outlook_at(slot, end, log2(max(wide * OUTLOOK_SIDE / 1.5708, 1.0)));
    let off = abs(away - far) / (0.1 * far + 0.1);
    var sure = 1.0 / (1.0 + off * off);
    var sky = smoothstep(OUTLOOK_SKY.x, OUTLOOK_SKY.y, found.w);
    if (sure < 0.5) {
        // The ray goes behind something. Where the sky is all that can be seen beyond that, it is most likely what the
        // ray meets.
        let open = smoothstep(OUTLOOK_SKY.x, OUTLOOK_SKY.y, outlook_at(slot, dir, OUTLOOK_WAY).w);
        let beyond = open * (1.0 - 2.0 * sure);
        sky = mix(sky, 1.0, beyond);
        sure = mix(sure, 0.5, beyond);
    }
    var light = found.rgb * textureLoad(outlook_places, vec2<i32>(slot, 2), 0).rgb;
    if (sky > 0.0) {
        light = mix(light, reflected(dir, roughness, 1.0), sky);
    }
    return Along(vec4<f32>(light, sure), t);
}

struct Outlook {
    slot: i32,
    weight: f32,
    gap: vec3<f32>,     // from there to the surface
};

// What outlooks know of the way along `dir`, and in w how much of it they do.
fn outlooked(pos: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, roughness: f32) -> vec4<f32> {
    return outlooked_far(pos, face, dir, roughness, false).seen;
}

// With `beyond`, places outside of the grids ask the outermost, which know what is far away from there as well.
fn outlooked_far(pos: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, roughness: f32, beyond: bool) -> Along {
    var sum = vec4<f32>(0.0);
    var way = 0.0;
    for (var grid = 0; grid < 2; grid = grid + 1) {
        let spacing = g.outlooks[grid].w;
        let lowest = vec3<i32>(g.outlooks[grid].xyz);
        var at = pos / spacing - g.outlooks[grid].xyz - 0.5;
        if (beyond && grid == 1) {
            at = clamp(at, vec3<f32>(0.0), vec3<f32>(OUTLOOK_CELLS - 1));
        }
        // Half a cell further than the outermost, as a floor is often right there.
        let border = min(at + 1.0, vec3<f32>(OUTLOOK_CELLS) - at);
        let inside = clamp(2.0 * min(border.x, min(border.y, border.z)), 0.0, 1.0);
        if (inside <= 0.0) {
            continue;
        }
        let base = clamp(floor(at), vec3<f32>(0.0), vec3<f32>(OUTLOOK_CELLS - 2));
        let part = clamp(at - base, vec3<f32>(0.0), vec3<f32>(1.0));
        var first = Outlook(0, 0.0, vec3<f32>(0.0));
        var second = first;
        var third = 0.0;
        for (var k = 0; k < 8; k = k + 1) {
            let step = vec3<i32>(k & 1, (k >> 1u) & 1, k >> 2u);
            let near = select(1.0 - part, part, step == vec3<i32>(1)) + 0.02;
            let cell = lowest + vec3<i32>(base) + step;
            let slot = outlook_slot(grid, cell);
            let place = textureLoad(outlook_places, vec2<i32>(slot, 0), 0);
            let known = textureLoad(outlook_places, vec2<i32>(slot, 1), 0);
            if (known.w * place.w <= 0.0 || any(vec3<i32>(known.xyz) != cell)) {
                continue;
            }
            let gap = pos - place.xyz;
            let away = length(gap);
            // One that does not see the surface is in another room, or behind it.
            let seen = outlook_at(slot, gap, 2.0).w;
            let hidden = clamp((away - seen - 0.1) / (0.1 * away + 0.1), 0.0, 1.0);
            let before = smoothstep(-0.1, 0.4, -dot(gap, face));
            let weight = near.x * near.y * near.z * known.w * (1.0 - hidden) * mix(0.1, 1.0, before);
            if (weight > first.weight) {
                third = second.weight;
                second = first;
                first = Outlook(slot, weight, gap);
            } else if (weight > second.weight) {
                third = second.weight;
                second = Outlook(slot, weight, gap);
            } else {
                third = max(third, weight);
            }
        }
        if (first.weight <= 0.0) {
            continue;
        }
        // Two are enough, and the third comes in where it is as good as the second.
        let one = first.weight - third + 1e-5;
        let other = second.weight - third;
        var found = outlook_along(first.slot, first.gap, dir, roughness);
        var total = one * (found.seen.w + 0.02);
        var light = vec4<f32>(found.seen.rgb, found.away) * total;
        if (other > 0.02 * one) {
            found = outlook_along(second.slot, second.gap, dir, roughness);
            let share = other * (found.seen.w + 0.02);
            light = light + vec4<f32>(found.seen.rgb, found.away) * share;
            total = total + share;
        }
        let share = (1.0 - sum.w) * inside * smoothstep(0.0, 0.02, first.weight);
        sum = sum + vec4<f32>(light.rgb / total, 1.0) * share;
        way = way + light.w / total * share;
        if (sum.w > 0.98) {
            break;
        }
    }
    return Along(sum, way / max(sum.w, 1e-4));
}
