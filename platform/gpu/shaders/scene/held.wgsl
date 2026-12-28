// What is known of a surface and has to outlast the way of a ray through the picture and to the probes, in a third of
// the registers. That way takes many itself, and with more than 96 in all fewer pixels can be on their way at once, see
// README.md. Needs packed.wgsl and light.wgsl.
struct Held {
    ways: vec2<u32>,        // the normal, and that without relief
    shape: vec3<u32>,       // roughness and cosine to the eye; the table for these; gloss and what is left for the
                            // matte body
    albedo: vec2<u32>,      // with f90
    f0: vec2<u32>,          // with how open it is
};

// Half a step up. Cards leave off what half floats have no room for, so all of them would be a little too small.
const ROUNDED: f32 = 1.0 + 1.0 / 4096.0;

// Three half floats and one more.
fn pack_color(color: vec3<f32>, more: f32) -> vec2<u32> {
    let c = min(vec4<f32>(color, more), vec4<f32>(65000.0)) * ROUNDED;
    return vec2<u32>(pack2x16float(c.xy), pack2x16float(c.zw));
}

fn unpack_color(bits: vec2<u32>) -> vec4<f32> {
    return vec4<f32>(unpack2x16float(bits.x), unpack2x16float(bits.y));
}

fn hold(s: Lit, face: vec3<f32>, roughness: f32, table: vec2<f32>, left: f32, open: f32) -> Held {
    return Held(vec2<u32>(pack_direction(s.normal), pack_direction(face)),
        vec3<u32>(pack2x16float(vec2<f32>(roughness, s.n_dot_v) * ROUNDED), pack2x16float(table * ROUNDED),
            pack2x16float(vec2<f32>(s.gloss, left) * ROUNDED)),
        pack_color(s.albedo, s.f90), pack_color(s.f0, open));
}

struct Released {
    s: Lit,
    roughness: f32,
    table: vec2<f32>,
    left: f32,
    open: f32,
};

fn release(held: Held, view: vec3<f32>) -> Released {
    var out: Released;
    let shape = unpack2x16float(held.shape.x);
    let gloss = unpack2x16float(held.shape.z);
    let albedo = unpack_color(held.albedo);
    let f0 = unpack_color(held.f0);
    out.roughness = shape.x;
    out.table = unpack2x16float(held.shape.y);
    out.left = gloss.y;
    out.open = f0.w;
    out.s = Lit(unpack_direction(held.ways.x), view, shape.y, albedo.rgb, f0.rgb, albedo.w, shape.x * shape.x,
        regained(out.table), gloss.x);
    return out;
}

// The same for what mirrors have found.
struct HeldShown {
    scene: vec2<u32>,       // with its share
    sight: vec2<u32>,       // with its w
    rest: vec2<u32>,        // how firm the first is, how far the other, and its share
};

fn hold_shown(s: Shown) -> HeldShown {
    return HeldShown(pack_color(s.scene.light, s.scene.share), pack_color(s.sight.light.rgb, s.sight.light.w),
        vec2<u32>(pack2x16float(vec2<f32>(s.scene.firm, s.sight.far) * ROUNDED),
            pack2x16float(vec2<f32>(s.share, 0.0) * ROUNDED)));
}

fn release_shown(held: HeldShown) -> Shown {
    let scene = unpack_color(held.scene);
    let rest = unpack2x16float(held.rest.x);
    return Shown(Mirrored(scene.rgb, scene.w, rest.x, FARTHEST), Sighted(unpack_color(held.sight), rest.y),
        unpack2x16float(held.rest.y).x);
}

// A place as if it were another one. Compilers put the same steps together wherever they are, and then hold what they
// find, such as the way from the eye, in the registers of all that lies between.
fn once_more(pos: vec3<f32>) -> vec3<f32> {
    return max(pos, vec3<f32>(-1e9));
}
