// Sends a ray for each pixel of a smooth surface that mirrors what the picture does not show. Goes after trace.wgsl, and
// there is no chance in it: the next picture has to show the same.
struct Asked {
    light: vec2<u32>,
    pixel: u32,
    pad: u32,
};

struct Count {
    pad: vec3<u32>,
    count: u32,
};

@group(2) @binding(0) var wishes: texture_2d<u32>;
@group(2) @binding(1) var light_out: texture_storage_2d<rgba16float, write>;
@group(2) @binding(2) var<storage, read> asked: array<Asked>;
@group(2) @binding(5) var<uniform> counted: Count;

// What stands for a model in rays may be so much larger than the model is, see STRAYS in bounce/shape.rs.
const STRAY: f32 = 0.12;

// Light at a place that a ray has found, of all lamps at once. Only the two that give the most of it have shadows, as each
// takes a ray.
fn lamps_on(pos: vec3<f32>, normal: vec3<f32>, beyond: vec3<f32>, base: vec3<f32>, leaf: vec3<f32>) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    var first = vec2<f32>(0.0);
    var second = vec2<f32>(0.0);
    for (var i = 0u; i < hunt.lamps; i = i + 1u) {
        let ray = local_light(lamps[i], pos, normal, 1.0);
        let facing = dot(normal, ray.matte);
        let gives = lamps[i].color.rgb * select(leaf, base, facing > 0.0) * (ray.power * abs(facing) / PI);
        let bright = max(gives.r, max(gives.g, gives.b));
        if (bright <= 0.0) {
            continue;
        }
        sum = sum + gives;
        if (lamps[i].size.y < 0.0) {
            continue;
        }
        if (bright > first.x) {
            second = first;
            first = vec2<f32>(bright, f32(i));
        } else if (bright > second.x) {
            second = vec2<f32>(bright, f32(i));
        }
    }
    for (var k = 0; k < 2; k = k + 1) {
        let some = select(second, first, k == 0);
        if (some.x <= 0.02 * max(sum.r, max(sum.g, sum.b))) {
            break;
        }
        let lamp = lamps[u32(some.y)];
        let ray = local_light(lamp, pos, normal, 1.0);
        let facing = dot(normal, ray.matte);
        let begin = select(beyond, pos, facing > 0.0);
        let gap = lamp.position.xyz - begin;
        let away = length(gap);
        let limit = away - max(lamp.size.x, lamp.position.w * 0.01) - 0.01;
        if (limit > 0.0 && !is_open(begin, gap / away, limit)) {
            sum = sum - lamp.color.rgb * select(leaf, base, facing > 0.0) * (ray.power * abs(facing) / PI);
        }
    }
    return max(sum, vec3<f32>(0.0));
}

// What the last picture has of a place, if this one shows it, and in w how surely. That is all of its light, and takes
// no more rays. `face` is the side that the ray meets.
fn pictured(pos: vec3<f32>, face: vec3<f32>, wide: f32) -> vec4<f32> {
    let clip = g.view_proj * vec4<f32>(pos, 1.0);
    let turned = smoothstep(0.05, 0.2, dot(face, toward_eye(pos)));
    if (lacks(MIRRORS) || clip.w <= g.up.w || turned <= 0.0) {
        return vec4<f32>(0.0);
    }
    let at = clip.xy / clip.w * vec2<f32>(0.5, -0.5) + 0.5;
    let then = g.before * vec4<f32>(pos - g.eye.xyz, 1.0);
    let uv = then.xy / max(then.w, 1e-6) * vec2<f32>(0.5, -0.5) + 0.5;
    let rim = min(min(at, 1.0 - at), min(uv, 1.0 - uv));
    if (then.w <= 0.0 || min(rim.x, rim.y) <= 0.0) {
        return vec4<f32>(0.0);
    }
    let size = vec2<f32>(textureDimensions(last_picture));
    let away = g.up.w / textureLoad(nearest_stored, vec2<i32>(at * size), 0).r;
    let same = 1.0 - smoothstep(0.01, 0.02, abs(away - clip.w) / clip.w);
    let sure = same * smoothstep(0.0, 0.04, min(rim.x, rim.y)) * turned;
    let texel = 2.0 * length(g.up.xyz) * clip.w / size.y;
    return vec4<f32>(seen_at(uv, log2(max(wide / texel, 1.0))), sure);
}

// Whether the sun reaches a place. The finer ones of its shadow maps know that at once, and beyond them it takes a ray.
fn in_the_sun(pos: vec3<f32>) -> bool {
    for (var i = 0; i < 2; i = i + 1) {
        let at = (g.shadow[i] * vec4<f32>(pos + g.sun_dir.xyz * (g.texels[i] * 1.5), 1.0)).xyz;
        if (min(min(at.x, 1.0 - at.x), min(at.y, 1.0 - at.y)) > 0.01 && at.z < 1.0) {
            return textureSampleCompareLevel(shadows, shadow_cmp, at.xy * g.air.w, i, at.z) > 0.5;
        }
    }
    return is_open(pos, g.sun_dir.xyz, FAR);
}

// What a smooth surface shows along a ray. A pixel covers `wide` at its start and `spread` more for each metre.
fn seen_along(start: vec3<f32>, dir: vec3<f32>, wide: f32, spread: f32, roughness: f32) -> vec3<f32> {
    var begin = start;
    var gone = 0.0;
    var hit: Hit;
    var t: Triangle;
    var across: vec3<f32>;
    var behind = false;
    for (var i = 0; i < 4; i = i + 1) {
        hit = nearest(begin, dir, FAR, false);
        if (hit.triangle == 0xffffffffu) {
            return reflected(dir, roughness, 1.0);
        }
        gone = gone + hit.away;
        begin = start + dir * gone;
        t = triangles[hit.triangle];
        across = cross(t.b - t.a, t.c - t.a);
        let rows = things[hit.thing].rows;
        behind = dot(across, vec3<f32>(dot(rows[0].xyz, dir), dot(rows[1].xyz, dir), dot(rows[2].xyz, dir))) > 0.0;
        // The inside of what the ray has started on.
        if (!behind || gone > STRAY) {
            break;
        }
        gone = gone + 0.002;
        begin = begin + dir * 0.002;
    }
    if (behind && (t.both & BOTH) == 0u) {
        return vec3<f32>(0.0);
    }
    let thing = things[hit.thing];
    let place = vec4<f32>(begin, 1.0);
    let p = vec3<f32>(dot(thing.rows[0], place), dot(thing.rows[1], place), dot(thing.rows[2], place));
    var flat = normalize(thing.rows[0].xyz * across.x + thing.rows[1].xyz * across.y + thing.rows[2].xyz * across.z);
    let covers = (wide + spread * gone) / sqrt(max(abs(dot(flat, dir)), 0.1));
    let skin = skinned(hit.triangle, t, across, p, covers * length(thing.rows[0].xyz));
    var normal = flat;
    if (any(skin.normal != vec3<f32>(0.0))) {
        normal = normalize(thing.rows[0].xyz * skin.normal.x + thing.rows[1].xyz * skin.normal.y
            + thing.rows[2].xyz * skin.normal.z);
    }
    let turn = select(1.0, -1.0, behind);
    flat = flat * turn;
    normal = normal * turn;
    let there = pictured(begin, flat, wide + spread * gone);
    if (there.w > 0.95) {
        return there.rgb;
    }
    let pos = begin + flat * 0.01;
    let beyond = begin - flat * 0.01;
    let base = min(skin.paint * thing.tint, vec3<f32>(0.95));
    let thin = unpack4x8unorm(t.both).yzw;
    let leaf = min(thin * thin * thing.tint, vec3<f32>(0.95));
    let is_leaf = (t.both >> 8u) != 0u;

    let near = probed(pos, flat, normal, normal);
    var light = (near.light.rgb * near.light.w + hemisphere(normal, 1.0) * (1.0 - near.inside)) * base;
    if (is_leaf) {
        let back = probed(beyond, -flat, -normal, -normal);
        light = light + (back.light.rgb * back.light.w + hemisphere(-normal, 1.0) * (1.0 - back.inside)) * leaf;
    }
    let sunny = dot(normal, g.sun_dir.xyz);
    if ((sunny > 0.0 || is_leaf) && max(g.sun_color.r, max(g.sun_color.g, g.sun_color.b)) > 0.0
        && in_the_sun(select(beyond, pos, dot(flat, g.sun_dir.xyz) > 0.0))) {
        light = light + select(leaf, base, sunny > 0.0) * g.sun_color.rgb * (abs(sunny) * under_clouds(pos) / PI);
    }
    light = light + lamps_on(pos, normal, beyond, base, leaf);
    light = light * g.bounced.x + thing.glow + unpack_glow(t.glow) + unpack_glow(thing.lamps);
    return mix(light, there.rgb, there.w);
}

@compute @workgroup_size(64)
fn cs_glance(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) i: u32) {
    let at = group.x * 64u + i;
    if (at >= min(counted.count, arrayLength(&asked))) {
        return;
    }
    lane = i;
    let want = asked[at];
    let pixel = vec2<u32>(want.pixel & 0xffffu, want.pixel >> 16u);
    let wish = wish_of(textureLoad(wishes, pixel, 0));
    let pos = wished_at(pixel, textureDimensions(wishes), wish.away);
    let dir = above(reflect(-toward_eye(pos), wish.normal), wish.face);
    let start = pos + wish.face * (0.002 + 0.0005 * wish.away);
    // Two pixels of the picture, and what the lobe adds on the way.
    let pixel_wide = 2.0 * g.right.w;
    let spread = pixel_wide + 1.5 * wish.roughness * wish.roughness;
    let found = seen_along(start, dir, pixel_wide * widened(wish.away), spread, wish.roughness);
    let known = unpack2x16float(want.light.y);
    let scene = vec3<f32>(unpack2x16float(want.light.x), known.x);
    let light = mix(min(found, vec3<f32>(2000.0)), scene, known.y);
    textureStore(light_out, pixel, vec4<f32>(light, 1.0));
}
