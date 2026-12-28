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

// How steep ripples are on the mean, along each axis, by `Water::look`.
const RIPPLED: f32 = 0.5;
// The same for what is too small for any picture.
const SMALLEST: f32 = 0.028;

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
    // This noise goes up by 0.0324 on the mean from one place to the next, in any direction.
    return (da + db) * (RIPPLED / 0.0324 * water.look.y);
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
    spread: vec3<f32>,  // of slopes that are too small to be seen, as `Swell::lost`
    alpha: f32,         // how rough those make it
    crest: f32,         // metres above still water, without what moves in it
    white: f32,         // white water that something has left behind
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
    var swell = swell_at(in.world.xz, most);
    out.crest = swell.up;
    let wake = wake_in(in.world.xz, most, false);
    swell.slope = swell.slope + wake.slope;
    swell.lost = swell.lost + wake.lost;
    out.white = wake.white;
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
    // What a pixel shows of the ripples and what it does not add up to the same everywhere.
    let steep = RIPPLED * water.look.y;
    let unseen = 1.0 - 1.0 / (1.0 + pow(exp2(out.fine) / 0.12, 1.3));
    let own = SMALLEST * SMALLEST + unseen * steep * steep;
    out.spread = swell.lost + vec3<f32>(own, own, 0.0);
    out.alpha = min(sqrt(out.spread.x + out.spread.y), 1.0);
    // Rough water never mirrors as much at a low angle as a smooth one.
    // After Bruneton 2010, "Real-time realistic ocean lighting", for slopes of this size along each axis.
    let along = steep_along(out.spread, view);
    let cosine = max(dot(out.normal, view), 0.02);
    out.mirrors = SHINE + (1.0 - SHINE) * pow(1.0 - cosine, 5.0 * exp(-2.69 * along))
        / (1.0 + 22.7 * along * sqrt(along));
    return out;
}

// How steep what is too small to be seen is along a way over the water.
fn steep_along(spread: vec3<f32>, way: vec3<f32>) -> f32 {
    let at = normalize(way.xz + vec2<f32>(1e-5, 0.0));
    return sqrt(max(dot(at * at, spread.xy) + 2.0 * at.x * at.y * spread.z, 1e-6));
}

// What a pixel of water mirrors, with all the waves in it that are too small to be seen.
struct Lobe {
    way: vec3<f32>,     // where it comes from on the mean
    tall: f32,          // how far it goes up and down from there, in radians
    wide: f32,          // and to the sides
    parts: vec4<f32>,   // how far above `way` the middles of four equal parts of it are
};

// From a low angle only those sides of waves are seen that turn to the eye. So what they show is higher up than what
// flat water would show, a band that is much taller than wide: the long columns below lamps. The numbers
// are fitted to a million facets with random slopes, and their fresnel effect.
fn lobe_at(skin: Skin, view: vec3<f32>) -> Lobe {
    let steep = steep_along(skin.spread, view);
    let low = max(dot(skin.normal, view), 0.0);
    let flatter = low / steep;
    let parts = steep * mix(vec4<f32>(-2.5, -0.85, 0.4, 2.05), vec4<f32>(0.8, 1.65, 2.5, 3.8), exp(-0.43 * flatter));
    let lift = dot(parts, vec4<f32>(0.25));
    var out: Lobe;
    out.parts = parts - lift;
    out.way = above(normalize(reflect(-view, skin.normal) + skin.normal * lift), skin.face);
    out.tall = steep * mix(2.0, 1.3, exp(-0.5 * flatter));
    out.wide = 2.0 * steep_along(skin.spread, vec3<f32>(-view.z, 0.0, view.x)) * sqrt(low * low + 1.5 * steep * steep);
    return out;
}

// How far a surface with these slopes turns to a direction, and how much larger its facets are than that from there, as
// those that turn away from it hide behind others (Smith 1967).
fn turned_to(dir: vec3<f32>, slope: vec2<f32>, spread: vec3<f32>) -> vec2<f32> {
    let turned = max(dir.y - dot(dir.xz, slope), 1e-3);
    let steep = max(steep_along(spread, dir) * length(dir.xz), 1e-4);
    let x = turned / steep;
    return vec2<f32>(turned, 1.0 / (1.0 + exp(-1.7 * x)) + 0.3989 * exp(-0.5 * x * x) / x);
}

// The light of a lamp or the sun that facets send to the eye. The slopes of water are spread like a bell, without
// the wide glow of rougher things: that makes a path of light as long and narrow as it is. `wide` is the radius of the
// lamp as seen from the water.
fn glint(skin: Skin, view: vec3<f32>, light: vec3<f32>, wide: f32) -> f32 {
    let h = normalize(view + light);
    if (light.y <= 0.0 || h.y <= 0.01) {
        return 0.0;
    }
    let slope = -skin.normal.xz / max(skin.normal.y, 0.01);
    let spread = skin.spread + vec3<f32>(vec2<f32>(wide * wide / 16.0), 0.0);
    let off = -h.xz / h.y - slope;
    let area = spread.x * spread.y - spread.z * spread.z;
    let far = (off.x * off.x * spread.y + off.y * off.y * spread.x - 2.0 * off.x * off.y * spread.z) / area;
    let many = exp(-0.5 * far) / (2.0 * PI * sqrt(area));
    let seen = turned_to(view, slope, spread);
    let lit = turned_to(light, slope, spread);
    let sent = SHINE + (1.0 - SHINE) * pow(1.0 - max(dot(view, h), 0.0), 5.0);
    let up = h.y * h.y;
    return sent * many / (4.0 * up * up * seen.x * (seen.y + lit.y - 1.0));
}

// Whether a softer picture shows nothing that is nearer to the eye than `most`, as a stored depth, between two heights.
// Some of what is next to a place gets into it. Cells that reach down to the `ground` show the near water, too, so right
// above that it takes smaller ones.
fn is_clear(across: f32, highest: f32, bottom: f32, ground: f32, soft: i32, most: f32) -> bool {
    let size = vec2<f32>(textureDimensions(last_picture));
    let top = highest - f32(1u << u32(soft)) / size.y;
    let rows = max((ground - top) * size.y, 1.0);
    let level = clamp(i32(log2(rows)) - 1, max(soft - 3, 0), soft);
    let cells = size / f32(1u << u32(level));
    let limit = vec2<i32>(textureDimensions(nearest_stored, level)) - 1;
    let last = min(min(i32(floor(bottom * cells.y)), i32(floor(ground * cells.y)) - 1), limit.y);
    let sides = 1 << u32(soft - level);
    let middle = i32(floor(across * cells.x));
    var nearest = 0.0;
    for (var y = max(i32(floor(top * cells.y)), 0); y <= last; y = y + 1) {
        for (var x = -sides; x <= sides; x = x + 1) {
            let at = vec2<i32>(clamp(middle + x, 0, limit.x), y);
            nearest = max(nearest, textureLoad(nearest_stored, at, level).r);
        }
    }
    return nearest < most;
}

// The light of the last picture where a ray has met something, and what is above and below that in the lobe. In w is
// whether the picture shows it.
fn looked_up(met: Met, lobe: Lobe, away: f32) -> vec4<f32> {
    // Seen from the eye, the lobe is smaller the nearer to the water things are.
    let scale = select(met.away / (met.away + away), 1.0, met.away <= 0.0);
    let texel = met.texel / select(met.away + away, 1.0, met.away <= 0.0);
    let height = f32(textureDimensions(last_picture).y);
    let blur = log2(max(max(2.0 * lobe.wide * scale, 0.7 * lobe.tall * scale) / texel, 1.0));
    let beyond = 8.0 * max(max(-met.uv.x, met.uv.x - 1.0), 0.0);
    var soft = min(blur + beyond, 4.0);
    var ups = met.uv.y - max(lobe.parts, vec4<f32>(-lobe.way.y)) * (scale / texel / height);
    let ground = met.uv.y + lobe.way.y * scale / texel / height;
    // Nothing that is nearer to the eye than the water can be in its mirror.
    let most = g.up.w / (0.9 * away);
    let middle = clamp(met.uv.x, 0.001, 0.999);
    if (is_clear(middle, ups.w, ups.x, ground, i32(ceil(soft)), most)) {
        return vec4<f32>(lobe_seen(middle, ups, soft), 1.0);
    }
    // What it hides is most likely between what is to the left and to the right of it, more like the nearer. Where there
    // is no gap for the whole lobe, there may be one for the middle of it.
    var sum = vec4<f32>(0.0);
    for (var narrow = 0; narrow < 2 && sum.w <= 0.0; narrow = narrow + 1) {
        let level = i32(ceil(soft));
        for (var side = -1.0; side < 2.0; side = side + 2.0) {
            var by = max(0.012, exp2(f32(level)) / f32(textureDimensions(last_picture).x));
            for (var i = 0; i < 8; i = i + 1) {
                let across = middle + side * by;
                if (across < 0.0 || across > 1.0) {
                    break;
                }
                if (is_clear(across, ups.w, ups.x, ground, level, most)) {
                    sum = sum + vec4<f32>(lobe_seen(across, ups, soft), 1.0) / by;
                    break;
                }
                by = by * 1.6;
            }
        }
        soft = max(soft - 2.0, 0.0);
        ups = mix(vec4<f32>(met.uv.y), ups, 0.25);
    }
    return vec4<f32>(sum.rgb / max(sum.w, 1e-6), min(sum.w, 1.0));
}

// The mean of four heights in a softer picture.
fn lobe_seen(across: f32, ups: vec4<f32>, soft: f32) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    for (var i = 0; i < 4; i = i + 1) {
        sum = sum + seen_at(vec2<f32>(across, clamp(ups[i], 0.001, 0.999)), soft);
    }
    return 0.25 * sum;
}

// What the air between the eye and a place lets through, and what it adds.
struct Between {
    kept: vec3<f32>,
    added: vec3<f32>,
};

fn between(pos: vec3<f32>) -> Between {
    let haze = haze_at(pos);
    let mist = mist_at(pos);
    let none = aired(vec3<f32>(0.0), pos);
    let all = aired(vec3<f32>(1.0), pos);
    return Between((all - none) * ((1.0 - haze.a) * mist.a), mix(none, haze.rgb, haze.a) * mist.a + mist.rgb);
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
    // Pixels next to one in which the water is seen may need it. There it is as much nearer as it is from pixel to
    // pixel here, which is a lot before a far shore.
    let near = 1.5 * (abs(dpdx(away)) + abs(dpdy(away)));
    var far = 0.0;
    for (var i = 0; i < 9; i = i + 1) {
        let by = vec2<i32>(i % 3 - 1, i / 3 - 1);
        far = max(far, textureLoad(distances, clamp(at + by, vec2<i32>(0), limit), 0).r);
    }
    if (far + near < away || !front) {
        return vec4<f32>(0.0);
    }
    let view = toward_eye(in.world);
    // What is below the ground shows what the last of the water before it does.
    let own = 0.98 * textureLoad(distances, clamp(at, vec2<i32>(0), limit), 0).r;
    let pos = g.eye.xyz + (in.world - g.eye.xyz) * min(own / away, 1.0);
    let skin = skin_at(in, view, front);
    // Of what is straight below, so little comes back that nobody sees what it is.
    let wanted = smoothstep(0.025, 0.05, skin.mirrors);
    let lobe = lobe_at(skin, view);
    // Ripples break up what is seen, so that nobody sees larger steps along the ray, least of all from high above. Far
    // away they would miss low shores.
    let finest = select(2, 3, lobe.way.y > 0.15);
    let met = met_along(pos, skin.face, lobe.way, 0.0, wanted, finest, 1.0,
        select(1.5, 0.25, is_bounced() && g.outlooks[0].w > 0.0));
    var there = met.share * met.firm;
    var sum = vec4<f32>(0.0);
    if (there * wanted > 0.0) {
        let seen = looked_up(met, lobe, min(own, away));
        there = there * seen.w;
        sum = vec4<f32>(seen.rgb, 1.0) * (there * wanted);
    }
    let clear = by_outlook(0.0, skin.mirrors) * wanted * (1.0 - there);
    if (is_bounced() && clear > 0.01) {
        let seen = outlooked_far(pos, skin.face, lobe.way, sqrt(0.6 * lobe.tall), true);
        // The picture has the air up to what it shows, and this has not. The way there is as long as if it went on
        // behind the surface.
        let on = vec3<f32>(-view.x, abs(view.y), -view.z);
        let air = between(g.eye.xyz + on * (distance(in.world, g.eye.xyz) + min(seen.away, 1000.0)));
        sum = sum + vec4<f32>(seen.seen.rgb * air.kept + air.added, 1.0) * (seen.seen.w * clear);
    }
    return sum;
}

// Four pixels of `stands` and those around them, as its edges would show their steps.
fn stands_at(uv: vec2<f32>, away: f32) -> vec4<f32> {
    let size = vec2<f32>(textureDimensions(stands));
    let half = 0.5 / size;
    var sum = vec4<f32>(0.0);
    // Below the ground at a shore, and behind what stands in the water, nobody has looked for it.
    let ends = far_at(uv);
    if (ends.x < away && ends.y >= away) {
        let base = vec2<i32>(floor(uv * size - 0.5));
        let limit = vec2<i32>(size) - 1;
        var weights = 0.0;
        for (var i = 0; i < 16; i = i + 1) {
            let at = clamp(base + vec2<i32>(i & 3, i >> 2u) - 1, vec2<i32>(0), limit);
            let by = (vec2<f32>(at) + 0.5 - uv * size) / 1.5;
            let weight = max(1.0 - dot(by, by), 0.0) * step(away, textureLoad(distances, at, 0).r);
            sum = sum + textureLoad(stands, at, 0) * weight;
            weights = weights + weight;
        }
        if (weights > 0.0) {
            return sum / weights;
        }
    }
    sum = vec4<f32>(0.0);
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
    let lobe = lobe_at(skin, view);
    let ray = lobe.way;
    // Beyond open water is more water, not the ground that the surroundings have below the horizon.
    let rough = sqrt(0.5 * lobe.tall);
    let sky = normalize(vec3<f32>(ray.x, max(ray.y, lobe.tall), ray.z));
    let even = max(hemisphere(vec3<f32>(0.0, 1.0, 0.0), 1.0), vec3<f32>(1e-4));
    let open = clamp(brightness(in.around) / brightness(even), 0.0, 1.0);
    var mirror = in.around * mix(vec3<f32>(1.0), reflected(sky, rough, 1.0) / even, open);
    var found = vec4<f32>(0.0);
    if (!lacks(MIRRORS)) {
        found = stands_at(uv, away);
        mirror = mirror * (1.0 - found.a);
    }
    color = mix(color, mirror, skin.mirrors);

    var glints = g.sun_color.rgb * glint(skin, view, g.sun_dir.xyz, 0.0);
    if (brightness(glints) > 0.004) {
        glints = glints * sunlight(pos, vec3<f32>(0.0, 1.0, 0.0), -1.0);
    }

    // White water: along the shore, on the crests of high waves, and where a river is steep.
    let shore = deep * view.y;
    let rim = 1.0 - smoothstep(0.0, 0.2 + 0.6 * water.look.z, shore);
    let crest = smoothstep(0.55, 1.0, skin.crest / max(water.look.z, 0.05)) * smoothstep(0.15, 0.6, water.look.z);
    let rapid = smoothstep(0.12, 0.6, abs(in.falls));
    let white = max(max(max(rim, crest * 0.6), rapid) * water.look.x, skin.white);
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
            let gap = light.position.xyz - pos;
            if (!lacks(SPECIAL_LAMPS) && light.across.w > 0.5) {
                glints = glints + reach * (lamp.focus * glint(skin, view, lamp.shine, 0.0));
            } else {
                let wide = light.size.x / max(length(gap), light.size.x);
                glints = glints + reach * glint(skin, view, normalize(gap), wide);
            }
            lamps = lamps + reach * (lamp.matte.y / PI);
        }
    }
    color = color + glints * (1.0 - foam);
    let lit = in.around + sun * (max(dot(skin.face, g.sun_dir.xyz), 0.0) / PI) + lamps;
    color = mix(color, 0.8 * lit, foam);
    // What stands around has been seen through all of the air already.
    let air = between(pos);
    found = found * (skin.mirrors * (1.0 - foam));
    color = color * air.kept + air.added * (1.0 - found.a) + found.rgb;
    return vec4<f32>(stored(color, in.clip.xy), 1.0);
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
    let above = eye.y - water.middle.y - swell_at(eye.xz, 0.0).up - wake_in(eye.xz, 0.0, false).up;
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
