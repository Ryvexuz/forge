// Shared by every scene pipeline. `Globals` in renderer.rs has the same layout.
struct Light {
    position: vec4<f32>,    // w: range
    color: vec4<f32>,       // w: cosine of the outer cone angle
    axis: vec4<f32>,        // from the light; w: 1 / (cos inner - cos outer)
    size: vec4<f32>,        // radius, first tile of its shadow or -1, 1 for six tiles, texel at 1 m
    across: vec4<f32>,      // from the middle of a panel to its edges; w: 1 for a panel
    along: vec4<f32>,
};

struct Globals {
    view_proj: mat4x4<f32>,
    shadow: array<mat4x4<f32>, 3>,
    texels: vec4<f32>,      // metres per shadow texel; w: 1 / map size
    eye: vec4<f32>,         // w: seconds
    right: vec4<f32>,       // scaled to the edge of the view at one metre; w: metres per pixel there
    up: vec4<f32>,          // the same upwards; w: near plane
    forward: vec4<f32>,     // w: 1 when light is stored in the compact format
    sun_dir: vec4<f32>,     // towards the sun
    sun_color: vec4<f32>,   // w: disc radiance
    // Sky colours are in display space, where blends between them look even.
    zenith: vec4<f32>,
    horizon: vec4<f32>,
    below: vec4<f32>,
    haze: vec4<f32>,
    glow: vec4<f32>,        // w: strength
    cloud: vec4<f32>,       // w: cover
    ground: vec4<f32>,      // linear; w: ambient scale
    tint: vec4<f32>,        // how much of its colour the light of the painted sky keeps, 1 for the film curve,
                            // tangent of half the sun's width for soft shadows
    fog: vec4<f32>,         // start, 1 / range, limit, falloff
    air: vec4<f32>,         // fog floor, wind x, wind z, light count
    volume_origin: vec4<f32>,   // w: 1 / spacing
    volume_size: vec4<f32>, // w: 1 when there is a volume
    post: vec4<f32>,        // exposure, bloom, saturation, contrast
    finish: vec4<f32>,      // vignette, occlusion, 1 when the target encodes sRGB, 1 when enlarged
    lens: vec4<f32>,        // 1 for a parallel view, how far away it looks, half its depth,
                            // 1 without light
    surround: vec4<f32>,    // cosine and sine of the panorama's turn, strength, 1 when it is shown
    lights: array<Light, 16>,
    lamps: array<mat4x4<f32>, 8>,   // world to each tile of the lamp shadows
};
