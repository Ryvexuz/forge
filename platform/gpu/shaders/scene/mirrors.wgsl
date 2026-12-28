// What stands around, as a smooth surface mirrors it. A ray follows the depth of the picture until it
// meets something, and takes its colour from the picture before this one.
//
// Along a straight ray the stored depth and the place in the picture change evenly, so the whole
// walk happens in texels and depths. Each level of `nearest_stored` holds the depth of what is nearest to the
// eye in 2 x 2 texels of the one before. Where the ray stays in front of that, it crosses all of them
// at once (Uludag 2014, as in AMD's FidelityFX SSSR).
@group(0) @binding(23) var nearest_stored: texture_2d<f32>;
@group(0) @binding(24) var last_picture: texture_2d<f32>;       // the last picture at half size, softer in each level

// Metres to what has no place, as the sky.
const FARTHEST: f32 = 60000.0;

struct Mirrored {
    light: vec3<f32>,
    share: f32,         // how much of what the surface mirrors this says, if it is there
    firm: f32,          // how surely it is
    away: f32,          // metres to it
};

// `roughness` is that of the lobe around `dir`. The surface faces `face`, and shows
// `weight` of what it mirrors.
fn mirrored_scene(pos: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, roughness: f32, weight: f32) -> Mirrored {
    // What rough surfaces mirror is soft, so larger cells will do.
    return mirrored_in(pos, face, dir, roughness, weight, select(0, 1, roughness > 0.2), 1.0);
}

// The walk stops at cells of level `finest`. With a `thick_by` below one, things count as that much thinner than they may
// be, where something else can tell better.
fn mirrored_in(pos: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, roughness: f32, weight: f32, finest: i32,
    thick_by: f32) -> Mirrored {
    var out = Mirrored(vec3<f32>(0.0), 0.0, 1.0, FARTHEST);
    let sharp = 1.0 - smoothstep(g.mirrors.y * 0.7, g.mirrors.y, roughness);
    if (lacks(MIRRORS) || g.mirrors.x * sharp * weight <= 0.01) {
        return out;
    }
    let size = vec2<f32>(textureDimensions(last_picture));
    let near = g.up.w;
    let origin = g.view_proj * vec4<f32>(pos, 1.0);
    let way = g.view_proj * vec4<f32>(dir, 0.0);
    let start = vec3<f32>((origin.xy / origin.w * vec2<f32>(0.5, -0.5) + 0.5) * size, near / origin.w);
    var pace = vec3<f32>((way.xy * origin.w - origin.xy * way.w) * vec2<f32>(0.5, -0.5) * size, -near * way.w);
    let most = max(abs(pace.x), abs(pace.y));
    if (most < 1e-6 * origin.w) {
        return out;
    }
    // Now it is one texel long along the longer side. It goes on to the edge of the picture, and to
    // infinity or the eye.
    pace = pace / most;
    pace = vec3<f32>(select(pace.xy, vec2<f32>(1e-6), abs(pace.xy) < vec2<f32>(1e-6)), pace.z);
    let ahead = step(vec2<f32>(0.0), pace.xy);
    let edges = (ahead * size - start.xy) / pace.xy;
    let border = min(edges.x, edges.y);
    let deep = select(1.0, 0.0, pace.z < 0.0);
    let end = min(border, select(1e9, (deep - start.z) / pace.z, abs(pace.z) > 1e-12));

    // The surface goes on beyond the place. Its stored depth at each texel, so that it is not in the way.
    let gap = dot(face, pos - g.eye.xyz);
    let turn = near / select(gap, -1e-4, abs(gap) < 1e-4)
        * vec3<f32>(dot(face, g.right.xyz), dot(face, g.up.xyz), dot(face, g.forward.xyz));
    let across = turn.xy * vec2<f32>(2.0, -2.0) / size;
    let own = turn.z - turn.x + turn.y;
    let top = i32(textureNumLevels(nearest_stored)) - 1;
    let limit = i32(g.mirrors.z);
    var level = finest;
    var t = 1.0;
    var i = 0;
    var met = false;
    for (; i < limit && t < end; i = i + 1) {
        let cell_size = f32(1u << u32(level));
        let at = start + pace * t;
        let cell = floor(at.xy / cell_size);
        let exits = ((cell + ahead) * cell_size - start.xy) / pace.xy;
        let exit = max(min(exits.x, exits.y), t) + 0.01;
        let blocks = textureLoad(nearest_stored, vec2<i32>(cell), level).r;
        let last = start.z + pace.z * exit;
        if (min(at.z, last) > blocks || (level == finest && blocks < own + dot(across, (cell + 0.5) * cell_size)
            + (0.5 * cell_size + 0.25) * (abs(across.x) + abs(across.y)))) {
            t = exit;
            // The larger cell around this one has something in the way, or there would have been no
            // need to look at this. The next one may be free.
            let next = floor((start.xy + pace.xy * t) / cell_size);
            if (level < top && any(floor(next * 0.5) != floor(cell * 0.5))) {
                level = level + 1;
            }
            continue;
        }
        if (level > finest) {
            // It may still go a part of the way through this cell in front of everything.
            if (pace.z < 0.0) {
                t = max(t, (blocks - start.z) / pace.z);
            }
            level = level - 1;
            continue;
        }
        // The picture shows the front of things and not how thick they are. A ray that comes to one from behind
        // may well pass there, the more so the further behind its front it is. As one or the other, small
        // lamps get long streaks with ragged ends in panes.
        let entry = near / at.z - near / blocks;
        let thick = thick_by * (0.1 + 0.04 * near / blocks);
        if (entry < thick && rises(vec2<i32>(cell), level, pace, blocks)) {
            out.firm = 1.0 - smoothstep(0.25, 1.0, entry / thick);
            met = true;
            break;
        }
        // Behind something, and it may come out again.
        t = exit;
    }
    // Rays that leave the picture say nothing, nor do those that end at the eye.
    let endless = t >= end && end < border && pace.z < 0.0;
    // Without a backdrop there is nothing in the picture where the sky would be.
    if (!met && (!endless || g.mirrors.w > 0.0)) {
        return out;
    }
    // Half a texel further on, where it is not half something else at an edge.
    var place = (start.xy + pace.xy * min(t + 0.5, end)) / size;
    var there = vec4<f32>(dir, 0.0);
    // The lobe widens on the way, and in the picture everything gets smaller with distance.
    var wide = 1.5 * roughness * roughness;
    if (met) {
        let cell = floor((start + pace * t).xy / f32(1u << u32(finest)));
        let far = near / textureLoad(nearest_stored, vec2<i32>(cell), finest).r;
        let ndc = (place - 0.5) * vec2<f32>(2.0, -2.0) - g.shift.xy;
        let hit = (g.forward.xyz + g.right.xyz * ndc.x + g.up.xyz * ndc.y) * far;
        there = vec4<f32>(hit, 1.0);
        out.away = distance(hit, pos - g.eye.xyz);
        wide = wide * out.away;
    }
    let then = g.before * there;
    if (then.w <= 0.0) {
        return out;
    }
    let uv = then.xy / then.w * vec2<f32>(0.5, -0.5) + 0.5;
    let rim = min(min(place, 1.0 - place), min(uv, 1.0 - uv));
    let inside = smoothstep(0.0, 0.08, min(rim.x, rim.y));
    let texel = 2.0 * length(g.up.xyz) * then.w / size.y;
    out.light = seen_at(uv, log2(max(wide / texel, 1.0)));
    if (!met && g.sun_color.w > 0.0) {
        // The sun is a light, and must not count twice.
        out.light = mix(out.light, reflected(dir, roughness, 1.0),
            smoothstep(0.96, 0.99, dot(dir, g.sun_dir.xyz)));
    }
    let sure = 1.0 - smoothstep(0.75, 1.0, f32(i) / f32(limit));
    out.share = inside * sure * sharp * g.mirrors.x;
    return out;
}

// How many times brighter than what is around it something in a mirror is before it counts less where it may not be
// there. Up to that a picture shows both, and a mean of them is what looks right.
const FAR_BRIGHTER: f32 = 4.0;

// `rest` with what a ray has met. A lamp can be a thousand times as bright as what is around it, and would be seen
// even where it is there with a chance of one in a hundred. So what is much brighter counts for less, and
// where it is there for sure it has all of its light.
fn with_scene(rest: vec3<f32>, scene: Mirrored) -> vec3<f32> {
    let brighter = max(brightness(scene.light) / max(FAR_BRIGHTER * brightness(rest), 1e-6), 1.0);
    let firm = scene.firm / max(scene.firm + (1.0 - scene.firm) * brighter, 1e-6);
    return mix(rest, scene.light, scene.share * firm);
}

// Whether a ray gets to what is in a cell from the side that the picture shows. Below a table it meets
// the back of what is drawn there, which looks different. The ray has to go away from the eye faster than
// the surface does.
fn rises(cell: vec2<i32>, level: i32, pace: vec3<f32>, here: f32) -> bool {
    // To one of the eight cells around it. By 1.5, a ray straight up would look two cells far.
    let along = round(normalize(pace.xy) * 1.49);
    let by = vec2<i32>(along);
    let next = textureLoad(nearest_stored, cell + by, level).r - here;
    let before = here - textureLoad(nearest_stored, cell - by, level).r;
    // `pace` is for one texel along its longer side.
    let ray = pace.z * length(along) * f32(1u << u32(level)) / length(pace.xy);
    // At an edge one of the two is a step to something else.
    return ray < min(next, before) + 1e-6;
}

fn seen_at(uv: vec2<f32>, blur: f32) -> vec3<f32> {
    let last = f32(textureNumLevels(last_picture) - 1u);
    return textureSampleLevel(last_picture, clamped, uv, min(blur, last)).rgb;
}
