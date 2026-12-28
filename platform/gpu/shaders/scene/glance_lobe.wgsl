// A rough surface is made of small mirrors that face many ways. Each pixel of a smooth one takes one of them for the ray
// that it sends, and glance_soften.wgsl puts together what those of the pixels around it have found.

// Below this roughness all of them face the same way, as far as anyone can see.
const GLANCE_SHARP: f32 = 0.04;

// Which of 16 mirrors a pixel takes: another one for each in a square of four by four, and others in each picture where
// pictures add up, which `g.shift.z` counts in steps of 5.588238.
fn mirror_of(pixel: vec2<u32>) -> vec2<f32> {
    let x = pixel.x & 3u;
    let y = pixel.y & 3u;
    // Neighbours are far apart in this order.
    let a = x ^ y;
    let i = ((a & 1u) << 3u) | ((y & 1u) << 2u) | (a & 2u) | (y >> 1u);
    let bits = ((i & 1u) << 3u) | ((i & 2u) << 1u) | ((i & 4u) >> 1u) | (i >> 3u);
    let even = (vec2<f32>(f32(i), f32(bits)) + 0.5) / 16.0;
    return fract(even + vec2<f32>(0.754877669, 0.569840296) * (g.shift.z / 5.588238));
}

// Where the ray of a pixel goes that sees the surface from `view`. The mirrors are chosen as often as they are seen from
// there (Dupuy and Benyoub 2023, "Sampling Visible GGX Normals with Spherical Caps").
fn lobe_ray(wish: Wish, view: vec3<f32>, pixel: vec2<u32>) -> vec3<f32> {
    if (wish.roughness < GLANCE_SHARP) {
        return above(reflect(-view, wish.normal), wish.face);
    }
    let alpha = wish.roughness * wish.roughness;
    let n = wish.normal;
    let side = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(n.x) > 0.7);
    let t = normalize(cross(side, n));
    let b = cross(n, t);
    let v = normalize(vec3<f32>(dot(view, t) * alpha, dot(view, b) * alpha, max(dot(view, n), 1e-3)));
    let u = mirror_of(pixel);
    // The last tenth is spread so wide that single rays there would be specks.
    let z = 1.0 - 0.9 * u.y * (1.0 + v.z);
    let around = 2.0 * PI * u.x;
    let s = sqrt(clamp(1.0 - z * z, 0.0, 1.0));
    let h = vec3<f32>(s * cos(around), s * sin(around), z) + v;
    let mirror = normalize(t * (h.x * alpha) + b * (h.y * alpha) + n * max(h.z, 1e-4));
    return above(reflect(-view, mirror), wish.face);
}

// How rough the part of the surface looks that one ray stands for.
fn ray_rough(roughness: f32) -> f32 {
    return select(0.5 * roughness, roughness, roughness < GLANCE_SHARP);
}
