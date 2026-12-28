// Local lights, and which of them reach a place. `g`, `lights` and `cells` are bound elsewhere.

// This is in lamps.rs as well.
struct Light {
    position: vec4<f32>,    // w: range
    color: vec4<f32>,       // w: cosine of the outer cone angle
    axis: vec4<f32>,        // from the light; w: 1 / (cos inner - cos outer)
    size: vec4<f32>,        // radius, first tile of its shadow or -1, 1 for six tiles, texel at 1 m
    across: vec4<f32>,      // from the middle of a panel to its edges; w: 1 for a panel
    along: vec4<f32>,       // for a lamp x: one more than its channel in `near_open`, if it has one; w: what is nearer is not in its shadow maps; below zero for something that is seen itself
};

// Goes through the lamps that may reach a part of the view.
struct Walk {
    first: u32,
    word: u32,
    bits: u32,
};

// The part of the view that holds a place, of so many across and up and 16 into the distance. `rule`
// leads from its distance to a slice.
fn cell_at(pos: vec3<f32>, rule: vec2<f32>, grid: vec2<f32>) -> u32 {
    let clip = g.view_proj * vec4<f32>(pos, 1.0);
    let deep = max(clip.w, 1e-4);
    let at = clamp((clip.xy / deep * 0.5 + 0.5) * grid, vec2<f32>(0.0), grid - 1.0);
    let slice = clamp(log2(deep) * rule.x + rule.y, 0.0, 15.0);
    return (u32(slice) * u32(grid.y) + u32(at.y)) * u32(grid.x) + u32(at.x);
}

fn lamps_at(pos: vec3<f32>) -> Walk {
    let words = u32(g.cells.z);
    if (words == 0u) {
        return Walk(0u, 0u, 0u);
    }
    let first = cell_at(pos, g.cells.xy, vec2<f32>(16.0, 9.0)) * words;
    return Walk(first, first, cells[first]);
}

// The channel of `near_open` that has the shadow of a lamp where it leads, or -1.
fn channel_of(light: Light) -> i32 {
    return select(-1, i32(light.along.x) - 1, light.across.w < 0.5);
}

// Its place in `lights`, or -1 after the last. Of what glows only the strongest are among them, see nearby.wgsl.
fn next_lamp(walk: ptr<function, Walk>) -> i32 {
    let i = next_light(walk);
    return select(i, -1, i >= i32(g.cells.w));
}

// The same for all of them.
fn next_light(walk: ptr<function, Walk>) -> i32 {
    while ((*walk).bits == 0u) {
        (*walk).word = (*walk).word + 1u;
        if ((*walk).word >= (*walk).first + u32(g.cells.z)) {
            return -1;
        }
        (*walk).bits = cells[(*walk).word];
    }
    let bit = firstTrailingBit((*walk).bits);
    (*walk).bits = (*walk).bits & ((*walk).bits - 1u);
    return i32(((*walk).word - (*walk).first) * 32u + bit);
}
