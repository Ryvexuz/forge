// The light on blades of grass, once for each. Its vertices only take it from here, as most of it is the same for
// all of them.
@group(2) @binding(0) var<storage, read> blades: array<array<u32, 6>>;         // `PackedBlade` in grass.rs
@group(2) @binding(1) var<storage, read_write> lit: array<array<u32, 3>>;      // at the root, half way and the tip

// Whether nothing of a ball is in the picture.
fn is_beside(center: vec3<f32>, radius: f32) -> bool {
    if (is_parallel()) {
        return false;
    }
    let rel = center - g.eye.xyz;
    let z = dot(rel, g.forward.xyz);
    // `right` and `up` are as long as the picture is wide and high.
    let wide = vec2<f32>(dot(g.right.xyz, g.right.xyz), dot(g.up.xyz, g.up.xyz));
    let at = abs(vec2<f32>(dot(rel, g.right.xyz), dot(rel, g.up.xyz)));
    return z < -radius || any(at > z * wide + radius * sqrt(wide * (1.0 + wide)));
}

@compute @workgroup_size(64)
fn cs_grass(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= arrayLength(&blades)) {
        return;
    }
    let blade = blades[id.x];
    let root = bitcast<vec3<f32>>(vec3<u32>(blade[0], blade[1], blade[2]));
    let shape = unpack4x8unorm(blade[3]);
    let tint = unpack4x8unorm(blade[4]).rgb;
    let size = unpack2x16float(blade[5]);
    let dist = looks_away(distance(g.eye.xyz, root));
    let reach = blade_end(shape.w, size, dist);
    let lean = blade_lean(root, shape, g.eye.w);
    // As far as it can be from its root, and its width.
    let bend = length(lean);
    let far = size.y * (1.0 + bend + 0.25 * bend * bend) + 0.1 + widened(dist) * g.right.w * 2.0;
    if (dist > reach || is_beside(root, far)) {
        return;
    }
    let tall = size.y * smoothstep(reach, reach * 0.72, dist);
    let sun = g.sun_color.rgb * (sunlight_at(root + vec3<f32>(0.0, tall * 0.6, 0.0)) / PI);
    let back = pow(max(dot(-toward_eye(root), g.sun_dir.xyz), 0.0), 2.0);

    let middle = normalize(vec3<f32>(lean.x * 0.25, 1.0, lean.z * 0.25));
    let even = surrounding_seen(root, middle, baked(root, vec3<f32>(0.0, 1.0, 0.0)));
    var lamps = vec3<f32>(0.0);
    var walk = lamps_at(root);
    for (var i = next_lamp(&walk); i >= 0; i = next_lamp(&walk)) {
        let ray = local_light(lights[i], root, middle, 1.0);
        lamps = lamps + lights[i].color.rgb * (ray.power * (0.3 + 0.7 * max(ray.matte.y, 0.0)) / PI);
    }

    for (var i = 0u; i < 3u; i = i + 1u) {
        let along = f32(i) * 0.5;
        let up = normalize(vec3<f32>(lean.x * along * 0.5, 1.0, lean.z * along * 0.5));
        let direct = sun * (max(dot(up, g.sun_dir.xyz), 0.0) * 0.75 + back * along * 0.9) * (0.4 + 0.6 * along);
        let albedo = tint * tint * mix(0.28, 1.0, along);
        let color = (direct + even * (0.45 + 0.55 * along) + lamps) * albedo;
        let pos = blade_middle(root, along, size.y, tall / max(size.y, 1e-6), lean);
        lit[id.x][i] = pack_light(select(hazed(color, pos), albedo, is_flat()));
    }
}
