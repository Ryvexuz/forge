// The surface of the sea, lakes and rivers, and what everything looks like from below it.
@group(2) @binding(1) var distances: texture_2d<f32>;           // metres along the view, for one pixel in four
@group(2) @binding(2) var stands: texture_2d<f32>;              // what the water mirrors, times w: how much that is
@group(2) @binding(1) var depths: Depths;

// Metres that one repeat of each layer of ripples takes. As `RIPPLES` in water.rs.
const RIPPLES: vec2<f32> = vec2<f32>(9.0, 3.7);
// Water sends back so much of what falls on it from above.
const SHINE: f32 = 0.02;
// Light that enters water is bent by this.
const BENDS: f32 = 1.33;

struct WaterOut {
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) ripples: vec2<f32>,    // place in the ripples, which go along with a river
    @location(2) right: vec2<f32>,      // the way of their first axis
    @location(3) falls: f32,            // metres down for each metre along the river
    @location(4) around: vec3<f32>,     // light from above
    @location(5) sunny: f32,            // whether the sun gets there
};

// Light that comes from everywhere changes slowly enough to be found for each point of the grid.
fn lit_from_above(out: ptr<function, WaterOut>) {
    let up = vec3<f32>(0.0, 1.0, 0.0);
    let pos = (*out).world;
    if (is_flat()) {
        return;
    }
    (*out).around = surrounding(pos, up, up, toward_eye(pos), baked(pos, up));
    (*out).sunny = sunlight(pos, up, -1.0);
}

fn surface(at: vec3<f32>, fine: f32) -> WaterOut {
    var out: WaterOut;
    out.world = risen(at, fine, false);
    out.clip = g.view_proj * vec4<f32>(out.world, 1.0);
    return out;
}

@vertex
fn vs_wide(@builtin(vertex_index) index: u32) -> WaterOut {
    let point = wide_at(index);
    var out = surface(point.xyz, point.w);
    out.ripples = point.xz;
    out.right = vec2<f32>(1.0, 0.0);
    out.falls = 0.0;
    lit_from_above(&out);
    return out;
}

@vertex
fn vs_river(in: RiverIn) -> WaterOut {
    var out = surface(in.at, in.fine);
    out.ripples = in.ripples;
    out.right = in.right;
    out.falls = in.falls;
    lit_from_above(&out);
    return out;
}

fn grain_at(at: vec2<f32>, level: f32) -> f32 {
    return textureSampleLevel(noise, tiled, at, max(level, 0.0)).r;
}

// How fast ripples go up along their two axes. They come from two layers that go different ways, so
// that no pattern is seen to move. `fine` is the logarithm of how many metres a pixel covers.
fn ripple(at: vec2<f32>, fine: f32) -> vec2<f32> {
    let a = (at + water.drift.xy) / RIPPLES.x;
    let b = (at.yx + water.drift.zw) / RIPPLES.y;
    let e = 1.0 / 128.0;
    let la = fine + log2(256.0 / RIPPLES.x);
    let lb = fine + log2(256.0 / RIPPLES.y);
    let here = vec2<f32>(grain_at(a, la), grain_at(b, lb));
    let da = vec2<f32>(grain_at(a + vec2<f32>(e, 0.0), la), grain_at(a + vec2<f32>(0.0, e), la)) - here.x;
    let db = vec2<f32>(grain_at(b + vec2<f32>(0.0, e), lb), grain_at(b + vec2<f32>(e, 0.0), lb)) - here.y;
    return (da + db) * (0.5 * 6.0 * water.look.y);
}

// How far away the nearest and the furthest of what is around a place are. The picture is finer than
// `distances`. At an edge, what is far away must not look as if there was little water before it.
fn far_at(uv: vec2<f32>) -> vec2<f32> {
    let size = vec2<f32>(textureDimensions(distances));
    let base = vec2<i32>(floor(uv * size - 0.5));
    let limit = vec2<i32>(size) - 1;
    var ends = vec2<f32>(1e9, 0.0);
    for (var i = 0; i < 4; i = i + 1) {
        let by = vec2<i32>(i & 1, i >> 1u);
        let far = textureLoad(distances, clamp(base + by, vec2<i32>(0), limit), 0).r;
        ends = vec2<f32>(min(ends.x, far), max(ends.y, far));
    }
    return ends;
}

// How far away it is behind the water, without what stands in front of that.
fn far_behind(uv: vec2<f32>, away: f32) -> f32 {
    let size = vec2<f32>(textureDimensions(distances));
    let limit = vec2<i32>(size) - 1;
    let place = uv * size - 0.5;
    let base = vec2<i32>(floor(place));
    let part = fract(place);
    var sum = 0.0;
    var weights = 0.0;
    for (var i = 0; i < 4; i = i + 1) {
        let by = vec2<i32>(i & 1, i >> 1u);
        let far = textureLoad(distances, clamp(base + by, vec2<i32>(0), limit), 0).r;
        let near = mix(1.0 - part, part, vec2<f32>(by));
        // Nothing is endlessly far away, or half of it would be, too.
        let weight = select(0.0, near.x * near.y + 1e-4, far >= away);
        sum = sum + min(far, away + 1000.0) * weight;
        weights = weights + weight;
    }
    return select(away, sum / weights, weights > 0.0);
}

// The surface at a pixel: from what is large enough to be seen, and with ripples.
struct Skin {
    face: vec3<f32>,
    normal: vec3<f32>,
    alpha: f32,         // how rough what is too small to be seen makes it
    crest: f32,         // metres above still water
    fine: f32,          // see `ripple`
    mirrors: f32,       // how much of the light that comes along the view goes back
};

fn skin_at(in: WaterOut, view: vec3<f32>, front: bool) -> Skin {
    var out: Skin;
    let dx = length(dpdx(in.world.xz));
    let dy = length(dpdy(in.world.xz));
    let most = max(dx, dy);
    // Sharper than what suits the longer side of a pixel, as pixels are very long towards the horizon.
    out.fine = log2(max(max(sqrt(dx * dy), most * 0.25), 1e-5)) + g.shift.w;
    let swell = swell_at(in.world.xz, most);
    let small = ripple(in.ripples, out.fine);
    let right = normalize(in.right);
    let ahead = vec2<f32>(-right.y, right.x);
    // Where a river falls, it falls forward, which is against its second axis.
    let broad = swell.slope + ahead * in.falls;
    let slope = broad + right * small.x + ahead * small.y;
    let side = select(-1.0, 1.0, front);
    out.face = side * normalize(vec3<f32>(-broad.x, 1.0, -broad.y));
    // The far side of a wave cannot be seen, even where its shape is only drawn roughly.
    let normal = side * normalize(vec3<f32>(-slope.x, 1.0, -slope.y));
    out.normal = normalize(normal + view * max(0.02 - dot(normal, view), 0.0));
    out.crest = swell.up;
    let unseen = smoothstep(0.02, 0.6, most);
    let alpha = sqrt(0.0016 + 2.0 * swell.lost + unseen * water.look.y * water.look.y);
    out.alpha = min(alpha, 1.0);
    // Rough water never mirrors as much at a low angle as a smooth one.
    let cosine = max(dot(out.normal, view), 0.02);
    out.mirrors = SHINE + (1.0 - SHINE) * pow(1.0 - cosine, 5.0 * exp(-2.7 * out.alpha))
        / (1.0 + 22.7 * out.alpha * out.alpha);
    return out;
}

// Light that comes back out of deep water.
fn from_below(around: vec3<f32>, sun: vec3<f32>) -> vec3<f32> {
    return water.color.rgb * (around + sun * (max(g.sun_dir.y, 0.0) / PI));
}

// What is left of light after so many metres. Of its own colour water takes less.
fn passed(metres: f32) -> vec3<f32> {
    let most = max(water.color.r, max(water.color.g, max(water.color.b, 1e-4)));
    return exp(-water.color.w * metres * mix(vec3<f32>(1.5), vec3<f32>(0.6), water.color.rgb / most));
}

// What stands around, for one pixel in four: the rays that look for it are most of the work.
@fragment
fn fs_stands(in: WaterOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let away = dot(in.world - g.eye.xyz, g.forward.xyz);
    let at = vec2<i32>(in.clip.xy);
    let limit = vec2<i32>(textureDimensions(distances)) - 1;
    // Pixels next to one in which the water is seen may need it.
    var far = 0.0;
    for (var i = 0; i < 9; i = i + 1) {
        let by = vec2<i32>(i % 3 - 1, i / 3 - 1);
        far = max(far, textureLoad(distances, clamp(at + by, vec2<i32>(0), limit), 0).r);
    }
    if (far < away || !front) {
        return vec4<f32>(0.0);
    }
    let view = toward_eye(in.world);
    let skin = skin_at(in, view, front);
    // Of what is straight below, so little comes back that nobody sees what it is.
    let wanted = smoothstep(0.025, 0.05, skin.mirrors);
    let ray = above(reflect(-view, skin.normal), skin.face);
    // Ripples break up what is seen, so that nobody sees larger steps along the ray.
    let rough = sqrt(skin.alpha);
    let found = mirrored_in(in.world, skin.face, ray, rough, wanted, 1, 1.0);
    let there = found.share * found.firm;
    let share = there * wanted;
    var sum = vec4<f32>(found.light * share, share);
    let clear = by_outlook(rough, skin.mirrors) * wanted * (1.0 - there);
    if (is_bounced() && clear > 0.01) {
        let seen = outlooked(in.world, skin.face, ray, rough);
        sum = sum + vec4<f32>(seen.rgb, 1.0) * (seen.w * clear);
    }
    return sum;
}

// Four pixels of `stands` and those around them, as its edges would show their steps.
fn stands_at(uv: vec2<f32>) -> vec4<f32> {
    let half = 0.5 / vec2<f32>(textureDimensions(stands));
    var sum = vec4<f32>(0.0);
    for (var i = 0; i < 4; i = i + 1) {
        let by = vec2<f32>(vec2<i32>(i & 1, i >> 1u)) * 2.0 - 1.0;
        sum = sum + textureSampleLevel(stands, clamped, uv + by * half, 0.0);
    }
    return sum * 0.25;
}

@fragment
fn fs_water(in: WaterOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let pos = in.world;
    let view = toward_eye(pos);
    let skin = skin_at(in, view, front);
    let normal = skin.normal;
    let cosine = max(dot(normal, view), 0.02);

    let size = vec2<f32>(textureDimensions(distances)) * 2.0;
    let uv = in.clip.xy / size;
    let away = dot(pos - g.eye.xyz, g.forward.xyz);
    // Metres through the water for one along the view.
    let longer = 1.0 / max(-dot(view, g.forward.xyz), 1e-3);

    // What is behind it is seen through the waves. What stands in front of it must not get in there.
    let lean = normal - vec3<f32>(0.0, select(-1.0, 1.0, front), 0.0);
    let straight = far_behind(uv, away);
    let deep = max(straight - away, 0.0) * longer;
    let wide = 2.0 * looks_away(away) * vec2<f32>(dot(g.right.xyz, g.right.xyz), dot(g.up.xyz, g.up.xyz));
    let bend = vec2<f32>(dot(lean, g.right.xyz), -dot(lean, g.up.xyz)) / wide * min(deep, 4.0) * 0.4;
    var seen = clamp(uv + bend, water.seen.xy, water.seen.zw);
    let ends = far_at(seen);
    var far = ends.y;
    if (ends.x < away) {
        seen = uv;
        far = straight;
    }
    let through = max(far - away, 0.0) * longer;
    let beyond = textureSampleLevel(behind, clamped, seen, 0.0).rgb;
    if (is_flat()) {
        return vec4<f32>(mix(water.color.rgb * 4.0, beyond, 0.5 * passed(through)), 1.0);
    }
    let sun = g.sun_color.rgb * in.sunny;
    let own = from_below(in.around, sun);
    if (!front) {
        // Beyond a certain angle nothing of what is above gets down here.
        let across = (1.0 - cosine * cosine) * BENDS * BENDS;
        let out = 1.0 - sqrt(max(1.0 - across, 0.0));
        let kept = select(SHINE + (1.0 - SHINE) * pow(out, 5.0), 1.0, across >= 1.0);
        return vec4<f32>(stored(mix(beyond, own, kept), in.clip.xy), 1.0);
    }
    var color = mix(own, beyond, passed(through));

    // The sky, or as much less of it as comes in below a roof, and what stands around.
    let ray = above(reflect(-view, normal), skin.face);
    // Beyond open water is more water, not the ground that the surroundings have below the horizon.
    let rough = sqrt(skin.alpha);
    let sky = normalize(vec3<f32>(ray.x, max(ray.y, rough), ray.z));
    let even = max(hemisphere(vec3<f32>(0.0, 1.0, 0.0), 1.0), vec3<f32>(1e-4));
    let open = clamp(brightness(in.around) / brightness(even), 0.0, 1.0);
    var mirror = in.around * mix(vec3<f32>(1.0), reflected(sky, rough, 1.0) / even, open);
    if (!lacks(MIRRORS)) {
        let found = stands_at(uv);
        mirror = mirror * (1.0 - found.a) + found.rgb;
    }
    color = mix(color, mirror, skin.mirrors);

    var s: Lit;
    s.normal = normal;
    s.view = view;
    s.n_dot_v = cosine;
    s.albedo = vec3<f32>(0.0);
    s.f0 = vec3<f32>(SHINE);
    s.f90 = 1.0;
    s.alpha = skin.alpha;
    s.gloss = 1.0;
    var glints = g.sun_color.rgb * reflect_light(s, sun_ray());
    if (brightness(glints) > 0.004) {
        glints = glints * sunlight(pos, vec3<f32>(0.0, 1.0, 0.0), -1.0);
    }

    // White water: along the shore, on the crests of high waves, and where a river is steep.
    let shore = deep * view.y;
    let rim = 1.0 - smoothstep(0.0, 0.2 + 0.6 * water.look.z, shore);
    let crest = smoothstep(0.55, 1.0, skin.crest / max(water.look.z, 0.05)) * smoothstep(0.15, 0.6, water.look.z);
    let rapid = smoothstep(0.12, 0.6, abs(in.falls));
    let white = max(max(rim, crest * 0.6), rapid) * water.look.x;
    var foam = 0.0;
    if (white > 0.01) {
        // Large patches with small holes.
        let a = (in.ripples + water.drift.xy) / RIPPLES.x;
        let b = (in.ripples.yx + water.drift.zw) / RIPPLES.y;
        let grain = 0.45 * grain_at(a * 2.0, skin.fine + log2(512.0 / RIPPLES.x))
            + 0.55 * grain_at(b * 5.0, skin.fine + log2(1280.0 / RIPPLES.y));
        let edge = 0.85 - 0.7 * white;
        foam = smoothstep(edge, edge + 0.25, grain) * min(white * 4.0, 1.0);
    }

    var lamps = vec3<f32>(0.0);
    var walk = lamps_at(pos);
    for (var i = next_lamp(&walk); i >= 0; i = next_lamp(&walk)) {
        let light = lights[i];
        let lamp = local_light(light, pos, reflect(-view, normal), skin.alpha);
        if (lamp.power > 0.0 && lamp.matte.y > 0.0) {
            let reach = light.color.rgb * (lamp.power * lamplight(light, pos, vec3<f32>(0.0, 1.0, 0.0), -1.0, 1.0));
            glints = glints + reach * reflect_light(s, lamp);
            lamps = lamps + reach * (lamp.matte.y / PI);
        }
    }
    color = color + glints * (1.0 - foam);
    let lit = in.around + sun * (max(dot(skin.face, g.sun_dir.xyz), 0.0) / PI) + lamps;
    color = mix(color, 0.8 * lit, foam);
    return vec4<f32>(stored(hazed(color, pos), in.clip.xy), 1.0);
}

struct UnderOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) ray: vec3<f32>,    // to what is one metre along the view
};

@vertex
fn vs_under(@builtin(vertex_index) index: u32) -> UnderOut {
    let at = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u)) * 2.0 - 1.0;
    let place = at - g.shift.xy;
    return UnderOut(vec4<f32>(at, 0.0, 1.0), g.forward.xyz + g.right.xyz * place.x + g.up.xyz * place.y);
}

// Water between the eye and everything else, if the eye is in it. Where the edge of the picture cuts
// through the surface, only the part below is.
@fragment
fn fs_under(in: UnderOut) -> @location(0) vec4<f32> {
    let eye = g.eye.xyz + in.ray * g.up.w;
    let far = distance_of(textureLoad(depths, vec2<i32>(in.clip.xy), 0));
    let above = eye.y - water.middle.y - swell_at(eye.xz, 0.0).up;
    // The grid has straight edges, so it may begin a little later than the waves do.
    let missed = above < 0.03 && in.ray.y < 0.0 && far - g.up.w > 0.1 + 2.0 * above / -in.ray.y;
    if (above > 0.0 && !missed) {
        discard;
    }
    let left = passed(max(far - g.up.w, 0.0) * length(in.ray));
    let up = vec3<f32>(0.0, 1.0, 0.0);
    let sun = g.sun_color.rgb;
    let down = passed(0.5 * (water.middle.y - g.eye.y));
    let own = select(from_below(hemisphere(up, 1.0), sun) * down, water.color.rgb * 4.0, is_flat());
    let gone = 1.0 - dot(left, vec3<f32>(0.3, 0.4, 0.3));
    return vec4<f32>(stored(own * gone, in.clip.xy), gone);
}
