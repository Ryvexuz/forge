// What stands around, as a smooth surface mirrors it. A ray follows the depth of the picture until it
// meets something, and takes its colour from the picture before this one.
//
// Along a straight ray the stored depth and the place in the picture change evenly, so the whole
// walk happens in texels and depths. Each level of `nearest_stored` holds the depth of what is nearest to the
// eye in 2 x 2 texels of the one before. Where the ray stays in front of that, it crosses all of them
// at once (Uludag 2014, as in AMD's FidelityFX SSSR).
@group(0) @binding(23) var nearest_stored: texture_2d<f32>;
@group(0) @binding(24) var last_picture: texture_2d<f32>;       // the last picture at half size, softer in each level

struct Mirrored {
    light: vec3<f32>,
    share: f32,         // how much of what the surface mirrors this says, if it is there
    firm: f32,          // how surely it is
};

// `roughness` is that of the lobe around `dir`. The surface faces `face`, and shows
// `weight` of what it mirrors.
fn mirrored_scene(pos: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, roughness: f32, weight: f32) -> Mirrored {
    // What rough surfaces mirror is soft, so larger cells will do.
    return mirrored_in(pos, face, dir, roughness, weight, select(0, 1, roughness > 0.2), 1.0);
}

// The walk stops at cells of level `finest`. With a `thick_by` below one, things count as that much thinner than they
// may be, where something else can tell better.
fn mirrored_in(pos: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, roughness: f32, weight: f32, finest: i32,
    thick_by: f32) -> Mirrored {
    let met = met_along(pos, face, dir, roughness, weight, finest, thick_by, 0.0);
    if (met.share <= 0.0) {
        return Mirrored(vec3<f32>(0.0), 0.0, 1.0);
    }
    // The lobe widens on the way, and in the picture everything gets smaller with distance.
    let wide = 1.5 * roughness * roughness * select(met.away, 1.0, met.away <= 0.0);
    var light = seen_at(met.uv, log2(max(wide / met.texel, 1.0)));
    if (met.away <= 0.0 && g.sun_color.w > 0.0) {
        // The sun is a light, and must not count twice.
        light = mix(light, reflected(dir, roughness, 1.0), smoothstep(0.96, 0.99, dot(dir, g.sun_dir.xyz)));
    }
    return Mirrored(light, met.share, met.firm);
}

// Where in the last picture a ray ends.
struct Met {
    uv: vec2<f32>,
    texel: f32,         // how large one of its texels is there, in metres, or in radians for the sky
    away: f32,          // metres along the ray, and nothing for the sky
    share: f32,         // as in `Mirrored`
    firm: f32,
};

// With `goes_on`, what is at the left and right edge of the picture is taken to go on beyond it, as hills and shores
// do, for that part of its width. Without that nothing is known of what is there.
fn met_along(pos: vec3<f32>, face: vec3<f32>, dir: vec3<f32>, roughness: f32, weight: f32, finest: i32,
    thick_by: f32, goes_on: f32) -> Met {
    var out = Met(vec2<f32>(0.0), 1.0, 0.0, 0.0, 1.0);
    let sharp = 1.0 - smoothstep(g.mirrors.y * 0.7, g.mirrors.y, roughness);
    if (lacks(MIRRORS) || g.mirrors.x * sharp * weight <= 0.01) {
        return out;
    }
    let size = vec2<f32>(textureDimensions(last_picture));
    let near = g.up.w;
    let origin = g.view_proj * vec4<f32>(pos, 1.0);
    let way = g.view_proj * vec4<f32>(dir, 0.0);
    var start = vec3<f32>((origin.xy / origin.w * vec2<f32>(0.5, -0.5) + 0.5) * size, near / origin.w);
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
    let border = select(min(edges.x, edges.y), edges.y, goes_on > 0.0);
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
    var blocks = 0.0;       // the stored depth of what it meets
    for (; i < limit && t < end; i = i + 1) {
        let cell_size = f32(1u << u32(level));
        let at = start + pace * t;
        let cell = floor(at.xy / cell_size);
        let exits = ((cell + ahead) * cell_size - start.xy) / pace.xy;
        let exit = max(min(exits.x, exits.y), t) + 0.01;
        let known = clamp(vec2<i32>(cell), vec2<i32>(0), vec2<i32>((size - 1.0) / cell_size));
        blocks = textureLoad(nearest_stored, known, level).r;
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
        if (entry < thick * select(1.0, 0.6, goes_on > 0.0) && rises(known, level, pace, blocks)) {
            // With `goes_on` something is there for rays that pass behind it, too, so it is one or the other.
            out.firm = select(1.0 - smoothstep(0.25, 1.0, entry / thick), 1.0, goes_on > 0.0);
            if (goes_on > 0.0 && pace.z < 0.0) {
                t = clamp((blocks - start.z) / pace.z, t, exit);
            }
            met = true;
            break;
        }
        // Behind something, and it may come out again.
        t = exit;
    }
    // Rays that leave the picture say nothing, nor do those that end at the eye.
    var endless = t >= end && end < border && pace.z < 0.0;
    var hidden = false;
    if (!met && goes_on > 0.0 && pace.z < 0.0 && end < border) {
        // It has got behind something. What is there is most likely as far away as what is beside that.
        hidden = true;
        endless = true;
        t = end;
        let goal = start.xy + pace.xy * end;
        var aside = 0.0;
        var by = 0.012 * size.x;
        for (var k = 0; k < 12; k = k + 1) {
            let known = vec2<i32>(clamp(goal + vec2<f32>(aside, 0.0), vec2<f32>(0.0), size - 1.0) * 0.25);
            // Right above the horizon a cell shows the near ground below that, too, and the one above it does not.
            blocks = min(textureLoad(nearest_stored, known, 2).r,
                textureLoad(nearest_stored, max(known - vec2<i32>(0, 1), vec2<i32>(0)), 2).r);
            if (blocks < start.z) {
                break;
            }
            aside = by;
            by = select(-by, -1.7 * by, by < 0.0);
        }
        if (blocks > 0.0 && blocks < start.z) {
            met = true;
            t = clamp((blocks - start.z) / pace.z, 1.0, end);
        }
    }
    // Without a backdrop there is nothing in the picture where the sky would be.
    if (!met && (!endless || g.mirrors.w > 0.0)) {
        return out;
    }
    // Half a texel further on, where it is not half something else at an edge.
    let place = (start.xy + pace.xy * min(t + 0.5, end)) / size;
    var there = vec4<f32>(dir, 0.0);
    if (met) {
        let far = near / blocks;
        let ndc = (place - 0.5) * vec2<f32>(2.0, -2.0) - g.shift.xy;
        let hit = (g.forward.xyz + g.right.xyz * ndc.x + g.up.xyz * ndc.y) * far;
        there = vec4<f32>(hit, 1.0);
        out.away = max(distance(hit, pos - g.eye.xyz), 1e-3);
    }
    let then = g.before * there;
    if (then.w <= 0.0) {
        return out;
    }
    let uv = then.xy / then.w * vec2<f32>(0.5, -0.5) + 0.5;
    let rim = min(min(place, 1.0 - place), min(uv, 1.0 - uv));
    var inside = smoothstep(0.0, 0.08, min(rim.x, rim.y));
    if (goes_on > 0.0) {
        // Less and less of it, and softer, the further away that is.
        inside = smoothstep(0.0, 0.08, rim.y) * smoothstep(-goes_on, -0.2 * goes_on, rim.x);
    }
    out.uv = uv;
    out.texel = 2.0 * length(g.up.xyz) * then.w / size.y;
    let sure = select(1.0 - smoothstep(0.75, 1.0, f32(i) / f32(limit)), 1.0, hidden);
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
