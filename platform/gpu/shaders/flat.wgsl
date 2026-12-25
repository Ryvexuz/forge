// Boxes with round corners, letters and pictures, one after the other over a finished picture.
// Colours come and are blended as in colour codes, not as light.

struct Settings {
    // Pixels of the target.
    size: vec2f,
    // One when the target turns light into colour codes by itself.
    encodes: f32,
    unused: f32,
}

struct Quad {
    // Columns a, b and c, d, then e, f.
    turn: vec4f,
    rect: vec4f,
    part: vec4f,
    radius: vec4f,
    color: array<vec4f, 2>,
    border_color: vec4f,
    move_by: vec2f,
    along: vec2f,
    border: f32,
    blur: f32,
    // 0 plain, 1 letters, 2 a picture.
    source: u32,
    // From one, zero is none.
    clip: u32,
}

struct Clip {
    turn: vec4f,
    rect: vec4f,
    radius: vec4f,
    move_by: vec2f,
    unused: vec2f,
}

@group(0) @binding(0) var<uniform> settings: Settings;
@group(0) @binding(1) var<storage, read> quads: array<Quad>;
@group(0) @binding(2) var<storage, read> clips: array<Clip>;
@group(0) @binding(3) var letters: texture_2d<f32>;
@group(0) @binding(4) var smooth_sampler: sampler;
@group(1) @binding(0) var picture: texture_2d<f32>;

struct Corner {
    @builtin(position) position: vec4f,
    @location(0) at: vec2f,
    @location(1) @interpolate(flat) index: u32,
}

// How large a pixel is in the space of the box.
fn pixel_of(turn: vec4f) -> f32 {
    return 1.0 / max(sqrt(abs(turn.x * turn.w - turn.y * turn.z)), 1e-4);
}

@vertex
fn vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Corner {
    let quad = quads[index];
    let side = vec2f(f32(corner & 1u), f32(corner >> 1u));
    // Room for the soft edge.
    var more = quad.blur + pixel_of(quad.turn);
    if quad.source == 1u {
        // The picture of a letter has its own edge.
        more = 0.0;
    }
    let at = quad.rect.xy - more + side * (quad.rect.zw + 2.0 * more);
    let place = quad.turn.xy * at.x + quad.turn.zw * at.y + quad.move_by;
    let shown = place / settings.size * 2.0 - 1.0;
    return Corner(vec4f(shown.x, -shown.y, 0.0, 1.0), at, index);
}

// Distance to the edge of a box with round corners, below zero inside.
fn edge(at: vec2f, rect: vec4f, radius: vec4f) -> f32 {
    let half = rect.zw * 0.5;
    let away = at - rect.xy - half;
    let left = select(radius.yz, radius.xw, away.x < 0.0);
    let round = select(left.y, left.x, away.y < 0.0);
    let q = abs(away) - half + round;
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2f(0.0))) - round;
}

fn light(code: vec3f) -> vec3f {
    let low = code / 12.92;
    let high = pow((code + 0.055) / 1.055, vec3f(2.4));
    return select(high, low, code <= vec3f(0.04045));
}

@fragment
fn fragment(corner: Corner) -> @location(0) vec4f {
    let quad = quads[corner.index];
    let share = (corner.at - quad.rect.xy) / quad.rect.zw;
    let place = quad.part.xy + clamp(share, vec2f(0.0), vec2f(1.0)) * quad.part.zw;
    // Both are read always, as a choice between them may not depend on the box.
    let letter = textureSampleLevel(letters, smooth_sampler, place, 0.0).r;
    let seen = textureSample(picture, smooth_sampler, place);
    let distance = edge(corner.at, quad.rect, quad.radius);
    let pixel = pixel_of(quad.turn);

    let run = dot(corner.at - quad.rect.xy - quad.rect.zw * 0.5, quad.along)
        / max(dot(abs(quad.along), quad.rect.zw), 1e-5) + 0.5;
    var fill = mix(quad.color[0], quad.color[1], clamp(run, 0.0, 1.0));
    // From here on, colours are multiplied by their opacity.
    fill = vec4f(fill.rgb * fill.a, fill.a);

    var cover = 1.0;
    if quad.source == 1u {
        cover = letter;
    } else {
        if quad.source == 2u {
            fill *= seen;
        }
        if quad.border > 0.0 {
            let line = clamp((distance + quad.border) / pixel + 0.5, 0.0, 1.0);
            let above = quad.border_color;
            let part = above.a * line;
            fill = vec4f(above.rgb * part, part) + fill * (1.0 - part);
        }
        if quad.blur > 0.0 {
            cover = 1.0 - smoothstep(-quad.blur, quad.blur, distance);
        } else {
            cover = clamp(0.5 - distance / pixel, 0.0, 1.0);
        }
    }
    if quad.clip > 0u {
        let clip = clips[quad.clip - 1u];
        let on = corner.position.xy;
        let at = clip.turn.xy * on.x + clip.turn.zw * on.y + clip.move_by;
        let outside = edge(at, clip.rect, clip.radius);
        // As large as a pixel in the space of the clip.
        let wide = max(length(clip.turn.xy), 1e-5);
        cover *= clamp(0.5 - outside / wide, 0.0, 1.0);
    }
    var out = fill * cover;
    if settings.encodes > 0.5 && out.a > 0.0 {
        out = vec4f(light(out.rgb / out.a) * out.a, out.a);
    }
    return out;
}
