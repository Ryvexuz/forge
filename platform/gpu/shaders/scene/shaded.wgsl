// A surface before light falls on it.
struct Bare {
    base: vec3<f32>,
    metalness: f32,
    roughness: f32,
    soft: f32,              // how much its relief spreads highlights beyond that, as alpha squared
    normal: vec3<f32>,
    face: vec3<f32>,        // the normal without relief
    open: f32,              // share of the surroundings that reaches it
    sun: f32,               // share of the sun that what stands on it leaves
    even: f32,              // and of the light from all around
    thin: f32,              // share of sunlight that passes through
    glow: vec3<f32>,        // its own light
};

// Light that a surface sends to the eye.
fn shaded(b: Bare, pos: vec3<f32>, clip: vec4<f32>) -> vec3<f32> {
    if (is_flat()) {
        return b.base + b.glow;
    }
    var s: Lit;
    s.view = toward_eye(pos);
    s.normal = b.normal;
    s.n_dot_v = max(dot(s.normal, s.view), 1e-3);
    let metal = clamp(b.metalness, 0.0, 1.0);
    s.albedo = b.base * (1.0 - metal);
    s.f0 = mix(vec3<f32>(0.04), b.base, metal);
    s.f90 = 1.0;
    // Normals that turn quickly across a pixel hold more highlight than one sample can catch, so
    // spread it instead of letting it sparkle (Tokuyoshi and Kaplanyan 2019).
    let nx = dpdx(s.normal);
    let ny = dpdy(s.normal);
    let spread = min(0.25 * (dot(nx, nx) + dot(ny, ny)), 0.18) + b.soft;
    let rough = clamp(b.roughness, 0.0, 1.0);
    s.alpha = max(sqrt(clamp(rough * rough * rough * rough + spread, 0.0, 1.0)), 1e-4);
    let roughness = sqrt(s.alpha);
    let table = split_at(roughness, s.n_dot_v).xy;
    s.more = regained(table);
    s.gloss = relief_seen(s.normal, b.face, s.view);

    var gaps = gaps_near(clip, pos);
    let glow_held = pack_color(b.glow, b.even);
    let place_held = pack2x16unorm(gaps.at);
    // Corners of its own colour pass light on. What stands on it, such as grass, has another one.
    let free = b.open * gaps.open;
    let turn = turn_at(clip.xy);
    var lit = 0.0;
    let facing = dot(b.face, g.sun_dir.xyz);
    let shines = max(g.sun_color.r, max(g.sun_color.g, g.sun_color.b)) > 0.0;
    if (shines && ((facing > -0.05 && faces(s.normal, sun_ray())) || b.thin > 0.0)) {
        lit = sunlight(pos, b.face * select(1.0, -1.0, facing < 0.0), turn) * gaps.sun * b.sun;
    }
    let sun = g.sun_color.rgb * lit;
    var color = sun * reflect_light(s, sun_ray());
    // Light through leaves is spread evenly and takes their colour twice.
    let behind = clamp(0.35 - 0.65 * dot(s.normal, g.sun_dir.xyz), 0.0, 1.0);
    color = color + sun * s.albedo * sqrt(max(b.base, vec3<f32>(0.0))) * (b.thin * behind / PI);
    let mirror_dir = reflect(-s.view, s.normal);
    var walk = lamps_at(pos);
    for (var i = next_lamp_on(&walk); i >= 0; i = next_lamp_on(&walk)) {
        let light = lights[i];
        let ray = local_light(light, pos, mirror_dir, s.alpha);
        if (ray.power > 0.0 && faces(s.normal, ray)) {
            let reach = ray.power * lamplight(light, pos, b.face, turn, gaps.lamps);
            color = color + light.color.rgb * reach * reflect_light(s, ray);
        }
    }

    let lobe = above(leaning(mirror_dir, s, roughness, table), b.face);
    let once = s.f0 * table.x + table.y;
    // What the surface layer sends back does not reach the matte body below it.
    let plain = 0.04 * table.x + table.y + scattered_again(vec3<f32>(0.04), table).x;
    let held = hold(s, b.face, roughness, table, 1.0 - plain, free);
    let color_held = pack_color(color, 0.0);
    let here = once_more(pos);
    let shown = hold_shown(shown_on(clip, here, b.face, s.normal, lobe, s.view, roughness, once, false));

    let face = unpack_direction(held.ways.y);
    gaps.at = unpack2x16unorm(place_held);
    let near = nearby(gaps, here, face, toward_eye(here));
    let indirect = baked(here, face);
    let r = release(held, toward_eye(here));
    let own = unpack_color(glow_held);
    let open = r.open * own.w;
    let mirrors = r.s.f0 * r.table.x + r.table.y;
    var mirror = reflected_near(release_shown(shown), near, r.s.normal, lobe, r.roughness, indirect,
        narrowed(r.s.n_dot_v, open, r.roughness));
    var around = surrounding_near(near, r.s.normal, indirect);
    mirror = over(mirror, mirrors, around * r.s.albedo * r.left, r.s, face, r.roughness);
    around = around * beside(r.s.normal, face, r.s.albedo);
    let again = scattered_again(r.s.f0, r.table);
    color = unpack_color(color_held).rgb + own.rgb + mirror * mirrors
        + around * (again * open + r.s.albedo * r.left * own.w * kept_in(r.open, r.s.albedo))
        + nearby_shine(near, r.s, mirrors, gain(r.s)) * open;
    // Last, where little else is held.
    return glow_lamps(color, r.s, here, gaps);
}
