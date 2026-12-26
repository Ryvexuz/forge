@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var scene: texture_2d<f32>;
@group(0) @binding(2) var bloom: texture_2d<f32>;
@group(0) @binding(3) var overlay: texture_2d<f32>;
@group(0) @binding(4) var linear_clamp: sampler;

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

fn encode(c: vec3<f32>) -> vec3<f32> {
    let high = 1.055 * pow(max(c, vec3<f32>(0.0031308)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(high, c * 12.92, c <= vec3<f32>(0.0031308));
}

fn decode(c: vec3<f32>) -> vec3<f32> {
    let high = pow((max(c, vec3<f32>(0.0)) + 0.055) / 1.055, vec3<f32>(2.4));
    return select(high, c / 12.92, c <= vec3<f32>(0.04045));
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

@fragment
fn fs_present(in: Quad) -> @location(0) vec4<f32> {
    let at = vec2<i32>(in.clip.xy);
    var color: vec3<f32>;
    var alpha: f32;
    if (g.finish.w > 0.5) {
        color = enlarged(in.uv);
        alpha = textureSampleLevel(scene, linear_clamp, in.uv, 0.0).a;
    } else {
        let texel = textureLoad(scene, at, 0);
        color = texel.rgb;
        alpha = select(texel.a, 1.0, g.finish.w < -0.5);
    }
    if (alpha < 1.0) {
        color = color / max(alpha, 1e-3);
    }
    color = color + textureSampleLevel(bloom, linear_clamp, in.uv, 0.0).rgb * g.post.y;
    let off = in.uv - 0.5;
    color = color * g.post.x * (1.0 - g.finish.x * dot(off, off));

    let grey = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    color = max(mix(vec3<f32>(grey), color, g.post.z), vec3<f32>(0.0));
    if (g.post.w != 1.0) {
        color = 0.18 * pow(max(color / 0.18, vec3<f32>(1e-6)), vec3<f32>(g.post.w));
    }
    var shown: vec3<f32>;
    if (g.lens.w > 0.5) {
        shown = encode(clamp(color, vec3<f32>(0.0), vec3<f32>(1.0)));
    } else if (g.tint.y > 0.5) {
        shown = encode(film(color));
    } else {
        shown = encode(neutral(color));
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
