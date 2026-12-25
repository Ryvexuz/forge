// How wind bends plants. `plant` is what `Placement` has for them in models.rs: how high they are,
// how far above the foot their rows put them, a number that differs between neighbours, and how far
// they bend. `air` is seconds and the wind along x and z. Every pass has to get the same positions.
fn swayed(world: vec3<f32>, base: vec3<f32>, plant: vec4<f32>, air: vec3<f32>) -> vec3<f32> {
    if (plant.w <= 0.0) {
        return world;
    }
    let rel = world - vec3<f32>(base.x, base.y - plant.y, base.z);
    let up = clamp(rel.y / plant.x, 0.0, 1.0);
    // Gusts travel with the wind, and tall plants are slower.
    let slow = 1.0 / sqrt(max(plant.x, 0.25));
    let turn = plant.z * 6.2832 - dot(base.xz, air.yz) * 0.12;
    let gust = sin(air.x * 1.9 * slow + turn) + 0.45 * sin(air.x * 4.3 * slow + turn * 2.7);
    let bend = air.yz * (plant.w * plant.x * up * up * (0.022 + 0.016 * gust));
    // What is far from the stem flutters.
    let loose = clamp(length(rel.xz) / (0.15 * plant.x), 0.0, 1.0) * up;
    let strength = plant.w * loose * min(length(air.yz), 2.0) * min(0.02 * plant.x, 0.035);
    let at = dot(rel, vec3<f32>(2.3, 1.7, 2.9)) + plant.z * 40.0;
    let flutter = vec3<f32>(sin(air.x * 5.3 + at), 0.6 * sin(air.x * 6.7 + at * 1.3), cos(air.x * 4.9 + at));
    // It gets no longer by bending.
    let drop = dot(bend, bend) / (2.0 * max(rel.y, 0.1));
    return world + vec3<f32>(bend.x, -drop, bend.y) + flutter * strength;
}
