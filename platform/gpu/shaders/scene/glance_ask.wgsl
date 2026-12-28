// Looks for what smooth surfaces mirror along the depth of the picture, and lists the pixels that need a ray.
struct Asked {
    light: vec2<u32>,   // what the picture says, and how much of all it is, as half floats
    pixel: u32,
    away: f32,          // metres to that
};

// What the card needs to know to go through the list.
struct Order {
    groups: atomic<u32>,
    y: u32,
    z: u32,
    count: atomic<u32>,
};

@group(1) @binding(0) var wishes: texture_2d<u32>;
@group(1) @binding(1) var light_out: texture_storage_2d<rgba16float, write>;
@group(1) @binding(2) var<storage, read_write> asked: array<Asked>;
@group(1) @binding(3) var<storage, read_write> order: Order;

@compute @workgroup_size(8, 8)
fn cs_ask(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(wishes);
    if (any(id.xy >= size)) {
        return;
    }
    let bits = textureLoad(wishes, id.xy, 0);
    if (bits.z == 0u) {
        textureStore(light_out, id.xy, vec4<f32>(0.0));
        return;
    }
    let wish = wish_of(bits);
    let pos = wished_at(id.xy, size, wish.away);
    let dir = lobe_ray(wish, toward_eye(pos), id.xy);
    let found = mirrored_in(pos, wish.face, dir, ray_rough(wish.roughness), wish.once, 0, 0.25);
    let sure = found.share * found.firm;
    if (sure > 0.99) {
        textureStore(light_out, id.xy, vec4<f32>(found.light, max(found.away, 0.001)));
        return;
    }
    let i = atomicAdd(&order.count, 1u);
    if (i >= arrayLength(&asked)) {
        textureStore(light_out, id.xy, vec4<f32>(0.0));
        return;
    }
    if (i % 64u == 0u) {
        atomicAdd(&order.groups, 1u);
    }
    let light = vec2<u32>(pack2x16float(found.light.rg), pack2x16float(vec2<f32>(found.light.b, sure)));
    asked[i] = Asked(light, id.x | (id.y << 16u), max(found.away, 0.001));
}
