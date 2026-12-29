@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var scene: texture_2d<f32>;
@group(0) @binding(2) var bloom: texture_2d<f32>;
@group(0) @binding(3) var overlay: texture_2d<f32>;
@group(0) @binding(4) var linear_clamp: sampler;
@group(0) @binding(5) var<storage, read> eyes: vec4<f32>;   // from eyes_adapt.wgsl
@group(0) @binding(6) var around: texture_3d<f32>;          // from eyes_soften.wgsl
@group(0) @binding(7) var table: texture_3d<f32>;           // a colour for each colour, or a single texel
@group(0) @binding(8) var counts: texture_2d<f32>;          // from upscale.wgsl

// Khronos PBR Neutral, as in domains/render/render/shaders/pbr.wgsl. Base colours survive it.
fn neutral(light: vec3<f32>) -> vec3<f32> {
    let start = 0.8 - 0.04;
    let x = min(light.r, min(light.g, light.b));
    let offset = select(0.04, x - 6.25 * x * x, x < 0.08);
    let color = light - offset;
    let peak = max(color.r, max(color.g, color.b));
    if (peak < start) {
        return color;
    }
    let d = 1.0 - start;
    let rolled = 1.0 - d * d / (peak + d - start);
    let white = 1.0 - 1.0 / (0.15 * (peak - rolled) + 1.0);
    return mix(color * (rolled / peak), vec3<f32>(rolled), white);
}

// The ACES reference and output transforms as Stephen Hill fitted them. Middle grey keeps its
// brightness with the factor on the way in.
fn film(light: vec3<f32>) -> vec3<f32> {
    let into = mat3x3<f32>(
        0.59719, 0.07600, 0.02840,
        0.35458, 0.90834, 0.13383,
        0.04823, 0.01566, 0.83777,
    );
    let back = mat3x3<f32>(
        1.60475, -0.10208, -0.00327,
        -0.53108, 1.10813, -0.07276,
        -0.07367, -0.00605, 1.07602,
    );
    let v = into * (light / 0.6);
    let bent = (v * (v + 0.0245786) - 0.000090537) / (v * (0.983729 * v + 0.4329510) + 0.238081);
    return clamp(back * bent, vec3<f32>(0.0), vec3<f32>(1.0));
}

const TOE: f32 = 0.025;

// Middle grey stays, the dark gets darker as on film, and from half of what a screen can show on all light
// bends towards white, which it comes close to six stops above middle grey. Both parts have the same height and
// slope where they meet.
fn shoulder(x: vec3<f32>) -> vec3<f32> {
    let low = (1.0 + TOE / 0.18) * x * x / (x + TOE);
    let over = 1.0 + 1.65533 * max(x - 0.5, vec3<f32>(0.0));
    let bent = 1.0 - 0.457672 / (over * sqrt(over));
    return select(low, bent, x > vec3<f32>(0.5));
}

// Halfway between bending each colour by itself, which turns bright fire yellow and then white, and bending
// brightness alone, which keeps the colour of lamps and of cloth in the sun.
fn natural(light: vec3<f32>) -> vec3<f32> {
    let whole = light_in(light);
    let dim = shoulder(vec3<f32>(whole)).x;
    var kept = light * (dim / max(whole, 1e-6));
    let peak = max(kept.r, max(kept.g, kept.b));
    // A strong colour that would get brighter than the screen gets darker instead, and all the paler the more light
    // there is. Red cloth in the light of a lamp stays red, and the lamp itself is white with a rim in its colour.
    let most = max(light.r, max(light.g, light.b));
    let grey = min(light.r, min(light.g, light.b)) / max(most, 1e-6);
    let held = select(peak, 1.0 - 0.09 / (max(peak, 0.7) - 0.4), peak > 0.7);
    let high = mix(held, min(peak, 1.0), grey);
    kept = kept * (high / max(peak, 1e-6));
    kept = mix(vec3<f32>(max(dim, high)), kept, 1.0 / (1.0 + 0.06 * max(most - 1.0, 0.0)));
    return mix(shoulder(light), kept, 0.5);
}

// How many stops brighter a place gets for being in a dark part of the picture, or darker in a bright one.
// What is around it at a similar brightness decides, so edges and what surfaces look like stay.
fn evened(light: f32, uv: vec2<f32>) -> f32 {
    let step = step_of(light);
    let found = textureSampleLevel(around, linear_clamp, vec3<f32>(uv, step / 32.0), 0.0);
    let base = mix(log2(max(light, 1e-6)), stops_of(found.r / max(found.g, 1e-6) + 0.5),
        smoothstep(0.0, 0.002, found.g));
    let off = MIDDLE - eyes.x - log2(max(g.post.x, 1e-6)) - base;
    return clamp(off * select(g.eyes.z, g.eyes.y, off > 0.0), -4.0, 4.0);
}

fn encode(c: vec3<f32>) -> vec3<f32> {
    let high = 1.055 * pow(max(c, vec3<f32>(0.0031308)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(high, c * 12.92, c <= vec3<f32>(0.0031308));
}

fn decode(c: vec3<f32>) -> vec3<f32> {
    let high = pow((max(c, vec3<f32>(0.0)) + 0.055) / 1.055, vec3<f32>(2.4));
    return select(high, c / 12.92, c <= vec3<f32>(0.04045));
}

// How much of what `crisp` could do it does where many pictures have added up, and where few have. What moves is
// softer, for it is read between pixels every time.
const CRISPER: f32 = 0.2;
const CRISPEST: f32 = 0.32;

// As `compressed` with the exposure, of which `dim` is one part.
fn told(p: vec2<i32>, dim: f32) -> vec3<f32> {
    let light = textureLoad(scene, p, 0).rgb;
    return light / (dim + max(light.r, max(light.g, light.b)));
}

// Pictures that have added up are a little soft, as each is read between the pixels of the last one. This
// takes away some of the four around, but never so much that a pixel would leave what a screen can show, as
// the documentation of AMD's RCAS describes it. It comes last, so nothing of it adds up.
fn crisp(p: vec2<i32>) -> vec3<f32> {
    let dim = 1.0 / exposure();
    let limit = vec2<i32>(textureDimensions(scene)) - 1;
    let c = told(p, dim);
    let a = told(vec2<i32>(max(p.x - 1, 0), p.y), dim);
    let b = told(vec2<i32>(min(p.x + 1, limit.x), p.y), dim);
    let d = told(vec2<i32>(p.x, max(p.y - 1, 0)), dim);
    let e = told(vec2<i32>(p.x, min(p.y + 1, limit.y)), dim);
    let low = min(min(min(a, b), min(d, e)), c);
    let high = max(max(max(a, b), max(d, e)), c);
    let room = max(-low / (4.0 * high + 1e-4), (1.0 - high) / (4.0 * low - 4.0001));
    let most = mix(CRISPEST, CRISPER, smoothstep(0.25, 0.7, textureLoad(counts, p, 0).r));
    let share = most * clamp(max(room.r, max(room.g, room.b)), -0.1875, 0.0);
    return expanded((c + (a + b + d + e) * share) / (1.0 + 4.0 * share)) * dim;
}

// Catmull-Rom in five fetches. It works on compressed light, so its sharpening does not ring
// around highlights.
fn enlarged(uv: vec2<f32>) -> vec3<f32> {
    let size = vec2<f32>(textureDimensions(scene));
    let at = uv * size;
    let center = floor(at - 0.5) + 0.5;
    let f = at - center;
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let w12 = w1 + w2;
    let t0 = (center - 1.0) / size;
    let t12 = (center + w2 / w12) / size;
    let t3 = (center + 2.0) / size;
    var places = array<vec3<f32>, 5>(
        vec3<f32>(t12.x, t0.y, w12.x * w0.y),
        vec3<f32>(t0.x, t12.y, w0.x * w12.y),
        vec3<f32>(t12.x, t12.y, w12.x * w12.y),
        vec3<f32>(t3.x, t12.y, w3.x * w12.y),
        vec3<f32>(t12.x, t3.y, w12.x * w3.y),
    );
    var sum = vec4<f32>(0.0);
    for (var i = 0; i < 5; i = i + 1) {
        let c = textureSampleLevel(scene, linear_clamp, places[i].xy, 0.0).rgb;
        sum = sum + vec4<f32>(c / (1.0 + max(c.r, max(c.g, c.b))), 1.0) * places[i].z;
    }
    let light = clamp(sum.rgb / sum.a, vec3<f32>(0.0), vec3<f32>(0.995));
    return light / (1.0 - max(light.r, max(light.g, light.b)));
}

// White as it is under warmer or cooler light, then dark, middle and bright parts each with their own colour.
fn balanced(light: vec3<f32>) -> vec3<f32> {
    let even = max(vec3<f32>(dot(g.grade[0].xyz, light), dot(g.grade[1].xyz, light),
        dot(g.grade[2].xyz, light)), vec3<f32>(0.0));
    // In stops from middle grey.
    let stops = log2(max(light_in(even), 1e-6) / 0.18);
    let dark = 1.0 - smoothstep(-3.5, -0.5, stops);
    let bright = smoothstep(0.0, 2.5, stops);
    return even * (g.grade[3].xyz * dark + g.grade[4].xyz * (1.0 - dark - bright) + g.grade[5].xyz * bright);
}

// The colour that the table has in place of this one, between the four closest ones, so that grey stays without
// colour if it has none in the table.
fn looked_up(color: vec3<f32>) -> vec3<f32> {
    let last = i32(textureDimensions(table).x) - 1;
    let place = color * f32(last);
    let low = min(vec3<i32>(place), vec3<i32>(last - 1));
    let part = place - vec3<f32>(low);
    // Along the largest part first, and along the smallest last.
    let r = part.r >= part.g;
    let g = part.g >= part.b;
    let b = part.b > part.r;
    let first = vec3<i32>(i32(r && !b), i32(g && !r), i32(b && !g));
    let last_step = vec3<i32>(i32(!r && b), i32(!g && r), i32(!b && g));
    let high = max(part.r, max(part.g, part.b));
    let least = min(part.r, min(part.g, part.b));
    let middle = part.r + part.g + part.b - high - least;
    return textureLoad(table, low, 0).rgb * (1.0 - high)
        + textureLoad(table, low + first, 0).rgb * (high - middle)
        + textureLoad(table, low + 1 - last_step, 0).rgb * (middle - least)
        + textureLoad(table, low + 1, 0).rgb * least;
}

// Between -1 and 1 and mostly near 0, another one for each place and each picture of a film.
fn grain_at(at: vec2<f32>) -> f32 {
    // As large as a pixel of a screen that is 1080 pixels high.
    let cell = vec2<u32>(at / max(f32(textureDimensions(overlay).y) / 1080.0, 1.0));
    var v = vec3<u32>(cell, u32(fract(g.eye.w / 60.0) * 1440.0)) * 1664525u + 1013904223u;
    v.x = v.x + v.y * v.z;
    v.y = v.y + v.z * v.x;
    v.z = v.z + v.x * v.y;
    v = v ^ (v >> vec3<u32>(16u));
    v.x = v.x + v.y * v.z;
    v.y = v.y + v.z * v.x;
    return (f32(v.x >> 8u) + f32(v.y >> 8u)) / 16777216.0 - 1.0;
}

@fragment
fn fs_present(in: Quad) -> @location(0) vec4<f32> {
    let at = vec2<i32>(in.clip.xy);
    var color: vec3<f32>;
    var alpha: f32;
    if (g.finish.w > 0.5) {
        color = enlarged(in.uv);
        alpha = textureSampleLevel(scene, linear_clamp, in.uv, 0.0).a;
    } else if (g.finish.w < -0.5) {
        color = crisp(at);
        alpha = 1.0;
    } else {
        let texel = textureLoad(scene, at, 0);
        color = texel.rgb;
        alpha = texel.a;
    }
    let off = in.uv - 0.5;
    if (g.grade[1].w > 0.0 && alpha >= 1.0) {
        // Glass bends red less than blue, and the more the farther from the middle.
        let apart = off * dot(off, off) * 0.02 * g.grade[1].w;
        color.r = textureSampleLevel(scene, linear_clamp, in.uv - apart, 0.0).r;
        color.b = textureSampleLevel(scene, linear_clamp, in.uv + apart, 0.0).b;
    }
    if (alpha < 1.0) {
        color = color / max(alpha, 1e-3);
    }
    var stops = 0.0;
    if (any(g.eyes.yz != vec2<f32>(0.0))) {
        stops = evened(light_in(color), in.uv);
    }
    // The lens or the eye spreads a share of the light. It is no more light than before.
    color = mix(color, textureSampleLevel(bloom, linear_clamp, in.uv, 0.0).rgb, g.post.y) * exp2(stops);
    if (g.eyes.x > 0.5) {
        color = color * exp2(eyes.x);
    }
    color = color * g.post.x * (1.0 - g.finish.x * dot(off, off));

    if (g.grade[3].w > 0.5) {
        color = balanced(color);
    }
    let grey = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    color = max(mix(vec3<f32>(grey), color, g.post.z), vec3<f32>(0.0));
    if (g.post.w != 1.0) {
        color = 0.18 * pow(max(color / 0.18, vec3<f32>(1e-6)), vec3<f32>(g.post.w));
    }
    var shown: vec3<f32>;
    if (g.lens.w > 0.5) {
        shown = encode(clamp(color, vec3<f32>(0.0), vec3<f32>(1.0)));
    } else if (g.tint.y > 1.5) {
        shown = encode(natural(color));
    } else if (g.tint.y > 0.5) {
        shown = encode(film(color));
    } else {
        shown = encode(neutral(color));
    }

    if (g.grade[2].w > 0.0) {
        shown = mix(shown, looked_up(clamp(shown, vec3<f32>(0.0), vec3<f32>(1.0))), g.grade[2].w);
    }
    if (g.grade[0].w > 0.0) {
        // Film has the least of it where it is black or white.
        let bright = clamp(dot(shown, vec3<f32>(0.2126, 0.7152, 0.0722)), 0.0, 1.0);
        shown = shown + grain_at(in.clip.xy) * g.grade[0].w * 0.12 * sqrt(4.0 * bright * (1.0 - bright) + 0.05);
    }

    // One level of ordered noise hides banding in smooth skies.
    let noise = fract(52.9829189 * fract(dot(floor(in.clip.xy), vec2<f32>(0.06711056, 0.00583715))));
    shown = clamp(shown + (noise - 0.5) / 255.0, vec3<f32>(0.0), vec3<f32>(1.0));

    let over = textureLoad(overlay, at, 0);
    if (alpha < 1.0) {
        // The colour stays apart from the alpha, as image files have it.
        let kept = alpha * (1.0 - over.a);
        alpha = over.a + kept;
        shown = (over.rgb + shown * kept) / max(alpha, 1e-3);
    } else {
        shown = over.rgb + shown * (1.0 - over.a);
    }
    if (g.finish.z > 0.5) {
        shown = decode(shown);
    }
    return vec4<f32>(shown, alpha);
}
