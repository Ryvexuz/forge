// Puts together what the rays of pixels next to each other have found, as in "Stochastic Screen-Space Reflections"
// (Stachowiak 2015): each ray has met something at a place, and counts as much as this pixel would see of that place.
// What touches the surface stays sharp by that, and what is far from it gets soft.
@group(1) @binding(0) var wishes: texture_2d<u32>;
@group(1) @binding(1) var light_out: texture_storage_2d<rgba16float, write>;
@group(1) @binding(2) var found: texture_2d<f32>;      // w: metres to it, or nothing

// How many mirrors of a surface face like `h`, but for a factor.
fn facing_so(h: vec3<f32>, normal: vec3<f32>, alpha: f32) -> f32 {
    let c = clamp(dot(h, normal), 1e-3, 1.0);
    let c2 = c * c;
    let wide = alpha * alpha * c2 + (1.0 - c2);
    return alpha * alpha / max(wide * wide, 1e-12);
}

@compute @workgroup_size(8, 8)
fn cs_soften(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(wishes);
    if (any(id.xy >= size)) {
        return;
    }
    let bits = textureLoad(wishes, id.xy, 0);
    let own = textureLoad(found, id.xy, 0);
    if (bits.z == 0u || own.w <= 0.0) {
        textureStore(light_out, id.xy, vec4<f32>(0.0));
        return;
    }
    let wish = wish_of(bits);
    if (wish.roughness < GLANCE_SHARP) {
        textureStore(light_out, id.xy, vec4<f32>(own.rgb, 1.0));
        return;
    }
    let pos = wished_at(id.xy, size, wish.away);
    let view = toward_eye(pos);
    let alpha = wish.roughness * wish.roughness;
    // Half of the light comes from a part of the picture so many pixels wide.
    let pixel_wide = 2.0 * g.right.w * widened(wish.away);
    let seen = 2.0 * alpha * own.w * wish.away / ((own.w + wish.away) * pixel_wide);
    // An odd number takes all of the 16 ways.
    let pace = select(1, 3, seen > 6.0);
    var sum = vec4<f32>(0.0);
    for (var k = 0; k < 25; k = k + 1) {
        let by = vec2<i32>(k % 5 - 2, k / 5 - 2);
        let step = by * pace;
        // The first and the last of five take the same ways, so each of them counts half. That way all 16 count the same.
        let even = select(1.0, 0.5, abs(by.x) == 2) * select(1.0, 0.5, abs(by.y) == 2);
        let at = vec2<i32>(id.xy) + step;
        if (any(at < vec2<i32>(0)) || any(at >= vec2<i32>(size))) {
            continue;
        }
        let pixel = vec2<u32>(at);
        let there = textureLoad(found, pixel, 0);
        if (there.w <= 0.0) {
            continue;
        }
        let other = wish_of(textureLoad(wishes, pixel, 0));
        let beside = wished_at(pixel, size, other.away);
        let gap = beside - pos;
        let bend = dot(wish.normal, other.normal);
        // The same surface, and as rough.
        if (abs(dot(gap, wish.face)) > 0.02 * wish.away + 0.1 * length(gap) || bend < 0.9
            || abs(other.roughness - wish.roughness) > 0.1) {
            continue;
        }
        let beside_view = toward_eye(beside);
        let ray = lobe_ray(other, beside_view, pixel);
        let here = normalize(gap + ray * there.w);
        if (dot(here, wish.face) <= 0.0) {
            continue;
        }
        let other_alpha = other.roughness * other.roughness;
        let weight = facing_so(normalize(here + view), wish.normal, alpha)
            / max(facing_so(normalize(ray + beside_view), other.normal, other_alpha), 1e-6);
        sum = sum + vec4<f32>(there.rgb, 1.0) * (even * min(weight, 4.0));
    }
    textureStore(light_out, id.xy, vec4<f32>(select(own.rgb, sum.rgb / sum.w, sum.w > 0.01), 1.0));
}
