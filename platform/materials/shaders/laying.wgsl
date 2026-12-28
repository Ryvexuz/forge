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
// Where in the picture a place is that is laid loosely. Where pictures go over into each other, the one that counts
// most says how high it is there.
fn graph_whole(spots: GraphSpots) -> vec2<f32> {
    let most = max(spots.shares.x, max(spots.shares.y, spots.shares.z));
    return select(select(spots.third, spots.second, spots.shares.y >= most), spots.first, spots.shares.x >= most);
}
// How a surface with a depth in metres is walked through.
struct GraphDeep {
    // How far the view and the light of the sun go along the surface on their way from its top to its bottom.
    view: vec3<f32>,
    sun: vec3<f32>,
    // The same in pixels.
    view_pixels: vec2<f32>,
    sun_pixels: vec2<f32>,
    steps: f32,
    shaded: bool,
    // Less than 1 where pixels are almost as large as the depth, and 0 where there is nothing to walk through.
    share: f32,
};
// How often a ray to the sun looks whether something is in its way.
const SUNWARD: f32 = 4.0;
// A direction along a surface in pixels to the right and down.
fn graph_pixels(dx: vec3<f32>, dy: vec3<f32>, way: vec3<f32>) -> vec2<f32> {
    let xx = dot(dx, dx);
    let xy = dot(dx, dy);
    let yy = dot(dy, dy);
    let x = dot(way, dx);
    let y = dot(way, dy);
    return vec2<f32>(x * yy - y * xy, y * xx - x * xy) / max(xx * yy - xy * xy, 1e-20 * xx * yy + 1e-30);
}
fn graph_deep(dx: vec3<f32>, dy: vec3<f32>, normal: vec3<f32>, view: vec3<f32>, sun: vec3<f32>,
    depth: f32) -> GraphDeep {
    var out: GraphDeep;
    out.share = 0.0;
    if (depth <= 0.0) {
        return out;
    }
    let steep = dot(view, normal);
    // Metres of a pixel, seen straight on.
    let pixel = sqrt(length(cross(dx, dy)) * max(steep, 0.01));
    out.share = smoothstep(1.2, 3.0, depth / max(pixel, 1e-9));
    if (out.share <= 0.0) {
        return out;
    }
    let real = depth * out.share;
    // Where the view only grazes the surface it goes no farther than this.
    out.view = (view - normal * steep) * (real / max(steep, 0.15));
    out.view_pixels = graph_pixels(dx, dy, out.view);
    // Nothing that is wider than two pixels is stepped over, but from very close by.
    let far = length(out.view_pixels);
    out.steps = select(0.0, clamp(ceil(far * 0.5), 2.0, 16.0), far > 0.25);
    let high = dot(sun, normal);
    out.shaded = high > 0.0;
    out.sun = (sun - normal * high) * (real / max(high, 0.15));
    out.sun_pixels = graph_pixels(dx, dy, out.sun);
    return out;
}
