// One number for each cell. Neighbours only add to it, so that corners cost little.
const GRAPH_NEXT: vec3<u32> = vec3<u32>(0x9e3779b1u, 0x85ebca77u, 0xc2b2ae3du);
fn graph_cell(p: vec3<f32>) -> u32 {
    let at = bitcast<vec3<u32>>(vec3<i32>(floor(p))) * GRAPH_NEXT;
    return at.x + at.y + at.z;
}
// Bits that look like chance, with multipliers that Chris Wellons and TheIronBorn found.
fn graph_chance(cell: u32) -> u32 {
    var v = (cell ^ (cell >> 16u)) * 0x21f0aaadu;
    v = (v ^ (v >> 15u)) * 0x735a2d97u;
    return v ^ (v >> 15u);
}
// Three numbers from 0 to 1 out of them.
fn graph_three(bits: u32) -> vec3<f32> {
    return vec3<f32>(vec3<u32>(bits, bits >> 11u, bits >> 22u) & vec3<u32>(2047u, 2047u, 1023u))
        * vec3<f32>(1.0 / 2047.0, 1.0 / 2047.0, 1.0 / 1023.0);
}
