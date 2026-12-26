// How surfaces from pictures are laid, by materials of nodes and by the ground of a level.
// Where in a picture to look for a place, up to three times, and how much each counts.
struct GraphSpots {
    first: vec2<f32>,
    second: vec2<f32>,
    third: vec2<f32>,
    shares: vec3<f32>,
    piece: f32,
};
fn graph_spots(uv: vec2<f32>, grain: f32, cells: vec2<f32>, lay: i32, side: f32) -> GraphSpots {
    if (lay == 0) {
        // Around each point of a grid of triangles the picture is moved by chance (Mikkelsen 2022).
        let p = uv * 1.5;
        let q = vec2<f32>(p.x - p.y * 0.57735027, p.y * 1.15470054);
        let base = floor(q);
        let f = q - base;
        let half = step(1.0, f.x + f.y);
        let turn = 2.0 * half - 1.0;
        var w = vec3<f32>((f.x + f.y - 1.0) * turn, half - f.y * turn, half - f.x * turn);
        w = w * w;
        w = w * w;
        w = w * w;
        // Most places need one picture, and all do where a pixel holds much of it: it is even there.
        let least = mix(0.12, 0.33, smoothstep(0.004, 0.02, grain));
        w = max(w / (w.x + w.y + w.z) - least, vec3<f32>(0.0));
        w = w / (w.x + w.y + w.z);
        let a = graph_three(graph_chance(graph_cell(vec3<f32>(base + half, side))));
        let b = graph_three(graph_chance(graph_cell(vec3<f32>(base + vec2<f32>(half, 1.0 - half), side))));
        let c = graph_three(graph_chance(graph_cell(vec3<f32>(base + vec2<f32>(1.0 - half, half), side))));
        return GraphSpots(uv + a.xy, uv + b.xy, uv + c.xy, w, dot(w, vec3<f32>(a.z, b.z, c.z)));
    }
    // Every piece is another one of those in the picture.
    var p = uv * cells;
    let row = floor(p.y);
    if (lay == 1 || lay == 4) {
        p.x = p.x + 0.5 * (row - 2.0 * floor(row * 0.5));
    } else if (lay == 3) {
        p.x = p.x + graph_three(graph_chance(graph_cell(vec3<f32>(row, 5.0, side)))).x;
    }
    let piece = floor(p);
    let by = graph_three(graph_chance(graph_cell(vec3<f32>(piece, side))));
    let at = (floor(by.xy * cells * 0.999) + p - piece) / cells;
    // Where a pixel holds several of them they are all alike.
    let near = clamp(2.0 - grain * max(cells.x, cells.y) * 3.0, 0.0, 1.0);
    return GraphSpots(at, at, at, vec3<f32>(1.0, 0.0, 0.0), mix(0.5, by.z, near));
}
// The top of a picture that lies on something. The rows of a roof go up its slope.
fn graph_ahead(normal: vec3<f32>, lay: i32) -> vec3<f32> {
    if (lay == 4 && max(abs(normal.x), abs(normal.z)) > 0.1) {
        if (abs(normal.x) > abs(normal.z)) {
            return vec3<f32>(-sign(normal.x), 0.0, 0.0);
        }
        return vec3<f32>(0.0, 0.0, -sign(normal.z));
    }
    return vec3<f32>(0.0, 0.0, -1.0);
}
