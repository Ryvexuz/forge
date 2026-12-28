// Shared by every scene pipeline. `Globals` in renderer.rs has the same layout.
struct Globals {
    view_proj: mat4x4<f32>,
    shadow: array<mat4x4<f32>, 3>,
    texels: vec4<f32>,      // metres per shadow texel; w: 1 / side of a layer
    eye: vec4<f32>,         // w: seconds
    right: vec4<f32>,       // scaled to the edge of the view at one metre; w: metres per pixel there
    up: vec4<f32>,          // the same upwards; w: near plane
    forward: vec4<f32>,     // w: 1 when light is stored in the compact format
    sun_dir: vec4<f32>,     // towards the sun; w: 1 when surfaces have their depth
    sun_color: vec4<f32>,   // w: disc radiance
    // Sky colours are in display space, where blends between them look even. With a computed sky `below` is the
    // colour of the land around, then how far below the horizon it ends, `haze` what each metre of air takes,
    // then half the width of the sun, and `glow` the light of the sun above the air,
    // then how bright stars are.
    zenith: vec4<f32>,
    horizon: vec4<f32>,
    below: vec4<f32>,
    haze: vec4<f32>,
    glow: vec4<f32>,        // w: strength
    cloud: vec4<f32>,       // w: cover
    ground: vec4<f32>,      // linear; w: ambient scale
    tint: vec4<f32>,        // how much of its colour the light of the painted sky keeps, 1 for the film curve,
                            // tangent of half the sun's width for soft shadows, 1 when the sky is computed
    fog: vec4<f32>,         // start, 1 / range, limit, falloff
    air: vec4<f32>,         // fog floor, wind x, wind z, share of a side that a shadow map of the sun
                            // takes of its layer
    volume_origin: vec4<f32>,   // w: 1 / spacing
    volume_size: vec4<f32>, // w: 1 when there is a volume
    post: vec4<f32>,        // exposure, bloom, saturation, contrast
    finish: vec4<f32>,      // vignette, occlusion, 1 when the target encodes sRGB, 1 when enlarged and
                            // -1 when pictures add up, whose alpha is how much has
    lens: vec4<f32>,        // 1 for a parallel view, how far away it looks, half its depth,
                            // 1 without light
    surround: vec4<f32>,    // cosine and sine of the panorama's turn, strength, 1 when it is shown
    cells: vec4<f32>,       // from the logarithm of the distance to the slice: factor and offset;
                            // words of each cell, and the first lamp that stands for something that glows
    decals: vec4<f32>,      // the same for decals, how many there are, and which of their layers the ground takes
    probes: array<vec4<f32>, 3>,    // where the lowest probe of each grid is, in steps, and the metres of a step
    bounced: vec4<f32>,     // how much of the light that falls on them surfaces pass on, or nothing without probes
    // Where the last picture had things, for mirrors and for pictures that add up over time.
    before: mat4x4<f32>,    // from metres around the eye to the clip space of the last picture
    shift: vec4<f32>,       // how far this picture is moved in clip space, a number that moves noise,
                            // levels of textures that are added to what the picture asks for
    past: vec4<f32>,        // seconds at the last picture, how long a pixel is for textures, 1 when the
                            // last picture is of use to add to
    mirrors: vec4<f32>,     // how much of what stands around surfaces mirror, the roughness at which that
                            // ends, and how many steps a ray takes at most
    mist: vec4<f32>,        // 1 when light hangs in the air; w: the first lamp that stands for something that glows
    eyes: vec4<f32>,        // 1 when exposure follows the picture, and how much of the way to middle grey dark
                            // and bright parts go
    // Clouds with depth, as `cloud_map.wgsl` reads them: 1 when there are any, which two pictures are shown and
    // how much of the second; how far what the eye sees has moved since each, for a height of one; where the
    // corners of the two pictures of their shade are; how far a ray of the sun goes sideways for each metre up,
    // how much of the sun gets through on average, 1 / the width of those; and the heights that they are for, then
    // 1 when there is one of what the picture itself shows of them.
    clouds: array<vec4<f32>, 5>,
    // What the finished picture goes through, for present.wgsl: three rows that balance white, with how much grain,
    // colour fringes and colours from the table there are; then what dark, middle and bright parts are multiplied
    // by, the first with 1 when any of this is to be done.
    grade: array<vec4<f32>, 6>,
    outlooks: array<vec4<f32>, 2>,  // the lowest cell of each grid of outlooks, and the metres along a cell, or nothing
    // With a computed sky `sun_dir`, `sun_color` and `glow` are of the sun, or of the moon once that has set. Towards the
    // moon, then half its width, or nothing without one; the light of its face, then 1 when it is full; towards the
    // other of the two, then 1 when there is one; its light above the air; the light of the sun's disc, then 1 when
    // the sun has set.
    moon: array<vec4<f32>, 5>,
};
