// How much light figures hide from what is around them. `Figures` in figures.rs has the same layout.
struct Rod {
    from_radius: vec4<f32>, // where it begins, and its radius
    to: vec4<f32>,
};

struct Figure {
    ball: vec4<f32>,        // its middle, and how far from there it matters
    rods: vec4<f32>,        // the first, how many there are, how many follow for light from all around,
                            // and how much they count
    hull: Rod,              // around all of them
};

struct Figures {
    rule: vec4<f32>,        // for `cell_at`, and how many there are
    figures: array<Figure, 32>,
    rods: array<Rod, 704>,
    cells: array<vec4<u32>, 576>,
};

// What figures send back themselves is light too, though less than what they hide.
const HIDES: f32 = 0.85;

// How narrow light is, from how long the mean of the ways it comes from is. That is the density on a sphere that
// says nothing beyond that mean (von Mises and Fisher; Banerjee et al. 2005 for the fit).
fn narrowness(mean: f32) -> f32 {
    let r = min(mean, 0.9);
    return r * (3.0 - r * r) / (1.0 - r * r);
}

// A bit for each that matters at a place.
fn figures_at(pos: vec3<f32>) -> u32 {
    if (figures.rule.z == 0.0) {
        return 0u;
    }
    let cell = cell_at(pos, figures.rule.xy, vec2<f32>(16.0, 9.0));
    return figures.cells[cell / 4u][cell % 4u];
}

// Whether one of them keeps light away from a place at all.
fn by_figures(pos: vec3<f32>) -> bool {
    for (var bits = figures_at(pos); bits != 0u; bits = bits & (bits - 1u)) {
        let ball = figures.figures[firstTrailingBit(bits)].ball;
        let off = ball.xyz - pos;
        if (dot(off, off) < ball.w * ball.w) {
            return true;
        }
    }
    return false;
}

// Share of the light around a surface at `pos` that these figures leave. `mean` is the mean of the ways that light comes from,
// and `even` what a surface would get if as much came evenly from everywhere, as a share of what this one gets.
fn past_figures(around: u32, pos: vec3<f32>, face: vec3<f32>, mean: vec3<f32>, even: f32) -> f32 {
    var open = 1.0;
    let long = length(mean);
    let way = mean / max(long, 1e-6);
    let narrow = narrowness(long);
    for (var bits = around; bits != 0u; bits = bits & (bits - 1u)) {
        let i = firstTrailingBit(bits);
        let ball = figures.figures[i].ball;
        let off = ball.xyz - pos;
        let near = 1.0 - dot(off, off) / (ball.w * ball.w);
        if (near <= 0.0) {
            continue;
        }
        let rods = figures.figures[i].rods;
        let counts = HIDES * rods.w * smoothstep(0.0, 0.5, near);
        for (var k = u32(rods.x + rods.y); k < u32(rods.x + rods.y + rods.z); k = k + 1u) {
            let radius = figures.rods[k].from_radius.w;
            var a = figures.rods[k].from_radius.xyz - pos;
            var b = figures.rods[k].to.xyz - pos;
            // Only what is above the surface.
            let above = vec2<f32>(dot(a, face), dot(b, face));
            if (max(above.x, above.y) <= 0.0) {
                continue;
            }
            let share = above.x / (above.x - above.y);
            if (above.x < 0.0) {
                a = mix(a, b, share);
            } else if (above.y < 0.0) {
                b = mix(a, b, share);
            }
            // A rod is seen as wide as it is thick. Over its length, the cosine at the surface times the angle that it
            // takes up has an integral.
            let along = b - a;
            let size = max(length(along), 1e-4);
            let t = along / size;
            let first = dot(a, t);
            let last = first + size;
            let foot = a - t * first;
            let h2 = max(dot(foot, foot), radius * radius);
            let h = sqrt(h2);
            let ends = 1.0 / (h2 + vec2<f32>(first * first, last * last));
            let angle = atan2(size * h, h2 + first * last);
            let across = (last * ends.y - first * ends.x + angle / h) / (2.0 * h2);
            let sideways = 0.5 * (ends.x - ends.y);
            let sum = foot * across + t * sideways;
            let hidden = max(2.0 * radius * h / PI * dot(face, sum), 0.0);
            // Light that is narrower than the rod looks from here is as good as light that is as wide.
            let wide = narrow / (1.0 + 0.5 * narrow * radius * radius / h2);
            var more = 1.0;
            if (wide > 0.01) {
                more = 2.0 * wide * exp(wide * (dot(normalize(sum), way) - 1.0)) / (1.0 - exp(-2.0 * wide));
            }
            open = open * (1.0 - min(hidden * more * even * counts, 1.0));
        }
    }
    return open;
}

// Where a rod from `a` to `b` comes closest to a ray from the origin that is so long, and in w how close.
fn closest(a: vec3<f32>, b: vec3<f32>, dir: vec3<f32>, long: f32) -> vec4<f32> {
    let along = b - a;
    let whole = max(dot(along, along), 1e-8);
    let turned = dot(along, dir);
    let apart = max(whole - turned * turned, 1e-4 * whole);
    let first = a + along * clamp((turned * dot(a, dir) - dot(a, along)) / apart, 0.0, 1.0);
    let on = dir * clamp(dot(first, dir), 0.0, long);
    let at = a + along * clamp(dot(on - a, along) / whole, 0.0, 1.0);
    return vec4<f32>(at, length(at - on));
}

// Share of the light of a lamp `way` from a surface that these figures leave.
fn lamp_past_figures(around: u32, pos: vec3<f32>, face: vec3<f32>, way: vec3<f32>, size: f32) -> f32 {
    var open = 1.0;
    let long = length(way);
    let dir = way / long;
    for (var bits = around; bits != 0u; bits = bits & (bits - 1u)) {
        let i = firstTrailingBit(bits);
        let hull = figures.figures[i].hull;
        let near = hull.from_radius.w + size;
        let past = closest(hull.from_radius.xyz - pos, hull.to.xyz - pos, dir, long);
        if (past.w > near) {
            continue;
        }
        let ball = figures.figures[i].ball;
        let off = ball.xyz - pos;
        let rods = figures.figures[i].rods;
        let counts = rods.w * smoothstep(0.0, 0.3, 1.0 - dot(off, off) / (ball.w * ball.w));
        for (var k = u32(rods.x); k < u32(rods.x + rods.y); k = k + 1u) {
            let radius = figures.rods[k].from_radius.w;
            let at = closest(figures.rods[k].from_radius.xyz - pos, figures.rods[k].to.xyz - pos, dir, long);
            let t = clamp(dot(at.xyz, dir), 0.0, long);
            // What it belongs to does not lie in its shadow.
            let above = smoothstep(0.0, 0.7 * radius, dot(at.xyz, face));
            if (above <= 0.0 || t <= 0.0) {
                continue;
            }
            // How much of the width of the lamp it covers, as seen from here.
            let aside = at.w / t;
            let half = radius / t;
            let lamp = max(size / long, 0.01);
            let hidden = (min(aside + half, lamp) - max(aside - half, -lamp)) / (2.0 * lamp);
            open = open * (1.0 - smoothstep(0.0, 1.0, hidden) * above * counts);
        }
    }
    return open;
}
