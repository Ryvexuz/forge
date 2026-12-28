// What triangles look like where a ray of a mirror meets them. bounce/swatch.rs has the same layout.
struct Skin {
    uvs: array<u32, 3>,
    tile: u32,
    normals: array<u32, 3>,
    paint: u32,
};

@group(2) @binding(3) var<storage, read> skins: array<Skin>;
@group(2) @binding(4) var swatches: texture_2d_array<f32>;

const SMOOTH: u32 = 65536u;
const SWATCH_SIDE: f32 = 128.0;

fn laid(skin: Skin, u: f32, v: f32) -> vec2<f32> {
    return unpack2x16float(skin.uvs[0]) * (1.0 - u - v) + unpack2x16float(skin.uvs[1]) * u
        + unpack2x16float(skin.uvs[2]) * v;
}

// A leaf in a picture is there or not, by what the picture says.
fn is_there(i: u32, there: u32, u: f32, v: f32) -> bool {
    if (there == 255u) {
        return true;
    }
    let tile = skins[i].tile;
    if ((tile & 0xffffu) == 0u || (tile >> 17u) == 0u) {
        return there > 127u;
    }
    let least = f32(tile >> 17u) / 127.0;
    let found = textureSampleLevel(swatches, tiled, laid(skins[i], u, v), (tile & 0xffffu) - 1u, 0.0).a;
    return found >= least;
}

struct Skinned {
    paint: vec3<f32>,   // square roots, as in Triangle
    normal: vec3<f32>,  // of the thing, or nothing if it is flat
};

// `p` is on the triangle, and `wide` how much of it one pixel covers, both as large as the thing itself.
fn skinned(i: u32, t: Triangle, across: vec3<f32>, p: vec3<f32>, wide: f32) -> Skinned {
    let skin = skins[i];
    let all = max(dot(across, across), 1e-30);
    let u = dot(cross(p - t.a, t.c - t.a), across) / all;
    let v = dot(cross(t.b - t.a, p - t.a), across) / all;
    let root = unpack4x8unorm(t.color).rgb;
    var out = Skinned(root * root, vec3<f32>(0.0));
    if ((skin.tile & 0xffffu) != 0u) {
        let a = unpack2x16float(skin.uvs[0]);
        let b = unpack2x16float(skin.uvs[1]) - a;
        let c = unpack2x16float(skin.uvs[2]) - a;
        let area = abs(b.x * c.y - b.y * c.x);
        let level = log2(max(wide * SWATCH_SIDE * sqrt(area / sqrt(all)), 1.0));
        let paint = unpack4x8unorm(skin.paint).rgb;
        let texel = textureSampleLevel(swatches, tiled, laid(skin, u, v), (skin.tile & 0xffffu) - 1u, level).rgb;
        out.paint = paint * paint * texel;
    }
    if ((skin.tile & SMOOTH) != 0u) {
        out.normal = unpack_direction(skin.normals[0]) * (1.0 - u - v) + unpack_direction(skin.normals[1]) * u
            + unpack_direction(skin.normals[2]) * v;
    }
    return out;
}
