// Lines, a grid and outlines over the finished picture, for editors. They know the depth of the
// scene, so parts behind something can be fainter.
struct Mark {
    screen: vec4<f32>,      // pixels across and down, and one over that
    color: vec4<f32>,
    style: vec4<f32>,       // width, what is left of it behind things
    at: vec4<f32>,          // where two lines of the grid cross
    across: vec4<f32>,      // along the lines that cross it; w: 1 / size of a cell
    along: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var depth: Depths;
@group(0) @binding(2) var<uniform> mark: Mark;
@group(0) @binding(3) var mask: texture_2d<f32>;    // the shape to outline, and what is seen of it
@group(0) @binding(4) var smoothed: sampler;

// One when a depth is not behind another.
fn above(own: f32, there: f32) -> f32 {
    let limit = select(there * 0.997, there - 0.0015 * g.lens.y / g.lens.z, is_parallel());
    return select(0.0, 1.0, own >= limit);
}

// Share of a pixel in which nothing is nearer than a point. What lies on a surface counts as seen.
fn seen_at(clip: vec4<f32>) -> f32 {
    let size = vec2<f32>(textureDimensions(depth));
    let place = clip.xy * mark.screen.zw * size;
    let at = vec2<i32>(place);
    var sum = 0.0;
    if (SAMPLES == 1) {
        // The four around it, which a picture that adds up over time has moved.
        let moved = place + g.shift.xy * vec2<f32>(0.5, -0.5) * size - 0.5;
        let f = fract(moved);
        for (var i = 0; i < 4; i = i + 1) {
            let step = vec2<i32>(i & 1, i >> 1u);
            let near = clamp(vec2<i32>(floor(moved)) + step, vec2<i32>(0), vec2<i32>(size) - 1);
            let share = mix(1.0 - f, f, vec2<f32>(step));
            sum = sum + share.x * share.y * above(clip.z, textureLoad(depth, near, 0));
        }
        return sum;
    }
    for (var i = 0; i < SAMPLES; i = i + 1) {
        sum = sum + above(clip.z, textureLoad(depth, at, i)) / f32(SAMPLES);
    }
    return sum;
}

fn shown_as(color: vec4<f32>, share: f32) -> vec4<f32> {
    // Colours are linear, and so is what a target takes that encodes them itself.
    let c = max(color.rgb, vec3<f32>(0.0));
    let high = 1.055 * pow(max(c, vec3<f32>(0.0031308)), vec3<f32>(1.0 / 2.4)) - 0.055;
    let encoded = select(high, c * 12.92, c <= vec3<f32>(0.0031308));
    return vec4<f32>(select(encoded, c, g.finish.z > 0.5), color.a * share);
}

// ---- Lines --------------------------------------------------------------------------------------

struct LineOut {
    @builtin(position) clip: vec4<f32>,
    // Pixels from the middle of the line, and from its start.
    @location(0) @interpolate(linear) place: vec2<f32>,
    @location(1) @interpolate(flat) size: vec2<f32>,    // half its width, its length
    @location(2) @interpolate(flat) color: vec4<f32>,
    @location(3) @interpolate(flat) faint: f32,
};

@vertex
fn vs_line(
    @builtin(vertex_index) index: u32,
    @location(0) start: vec4<f32>,      // w: width
    @location(1) end: vec4<f32>,        // w: what is left of it behind things
    @location(2) color: vec4<f32>,
) -> LineOut {
    var out: LineOut;
    out.clip = vec4<f32>(0.0, 0.0, -1.0, 1.0);
    var a = g.view_proj * vec4<f32>(start.xyz, 1.0);
    var b = g.view_proj * vec4<f32>(end.xyz, 1.0);
    if (!is_parallel()) {
        let near = g.up.w;
        if (max(a.w, b.w) <= near) {
            return out;
        }
        // Without what is behind the eye.
        if (a.w < near) {
            a = mix(a, b, (near - a.w) / (b.w - a.w));
        } else if (b.w < near) {
            b = mix(b, a, (near - b.w) / (a.w - b.w));
        }
    }
    let half_screen = mark.screen.xy * 0.5;
    let way = (b.xy / b.w - a.xy / a.w) * half_screen;
    let size = length(way);
    let t = select(vec2<f32>(1.0, 0.0), way / max(size, 1e-6), size > 1e-4);
    let half_width = max(start.w, 0.0) * 0.5;
    // Room for smooth edges.
    let grow = half_width + 1.0;
    let far = (index & 1u) == 1u;
    let side = f32(index >> 1u) * 2.0 - 1.0;
    let off = vec2<f32>(-t.y, t.x) * (side * grow) + t * select(-grow, grow, far);
    let p = select(a, b, far);
    out.clip = vec4<f32>(p.xy + off / half_screen * p.w, p.zw);
    out.place = vec2<f32>(side * grow, select(-grow, size + grow, far));
    out.size = vec2<f32>(half_width, size);
    out.color = color;
    out.faint = end.w;
    return out;
}

@fragment
fn fs_line(in: LineOut) -> @location(0) vec4<f32> {
    let edge = in.size.x + 0.5;
    let beyond = max(-in.place.y, in.place.y - in.size.y);
    let cover = clamp(edge - abs(in.place.x), 0.0, 1.0) * clamp(edge - beyond, 0.0, 1.0);
    if (cover <= 0.0) {
        discard;
    }
    return shown_as(in.color, cover * mix(in.faint, 1.0, seen_at(in.clip)));
}

// ---- Grid ---------------------------------------------------------------------------------------

@fragment
fn fs_grid(in: Quad) -> @location(0) vec4<f32> {
    let ndc = vec2<f32>(in.uv.x * 2.0 - 1.0, 1.0 - in.uv.y * 2.0);
    let off = g.right.xyz * ndc.x + g.up.xyz * ndc.y;
    let origin = g.eye.xyz + off * g.lens.x;
    let ray = g.forward.xyz + off * (1.0 - g.lens.x);
    let normal = normalize(cross(mark.along.xyz, mark.across.xyz));
    let lean = dot(ray, normal);
    let away = dot(mark.at.xyz - origin, normal) / select(lean, 1e-9, abs(lean) < 1e-9);
    let pos = origin - mark.at.xyz + ray * away;
    let p = vec2<f32>(dot(pos, mark.across.xyz), dot(pos, mark.along.xyz)) * mark.across.w;
    let dx = dpdx(p);
    let dy = dpdy(p);
    let cells = max(vec2<f32>(length(vec2<f32>(dx.x, dy.x)), length(vec2<f32>(dx.y, dy.y))),
        vec2<f32>(1e-9));       // in a pixel

    // Lines of a size too fine to tell apart fade out before they can flicker, and every tenth
    // line stays.
    var cover = 0.0;
    var size = 1.0;
    for (var i = 0; i < 5; i = i + 1) {
        let pixels = size / cells;
        let gap = abs(fract(p / size - 0.5) - 0.5) * pixels;
        let line = clamp(mark.style.x * 0.5 + 0.5 - gap, vec2<f32>(0.0), vec2<f32>(1.0))
            * smoothstep(vec2<f32>(4.0), vec2<f32>(24.0), pixels);
        cover = max(cover, max(line.x, line.y) * min(0.4 + 0.3 * f32(i), 1.0));
        size = size * 10.0;
    }
    let flat = is_parallel();
    cover = cover * smoothstep(0.0, 0.08, abs(lean) / length(ray));
    if (cover <= 0.0 || abs(lean) < 1e-6 || (!flat && away <= g.up.w)) {
        discard;
    }
    let z = select(g.up.w / max(away, 1e-6), 0.5 - 0.5 * away / g.lens.z, flat);
    let seen = seen_at(vec4<f32>(in.clip.xy, z, 1.0));
    return shown_as(mark.color, cover * mix(mark.style.y, 1.0, seen));
}

// ---- Outlines -----------------------------------------------------------------------------------

@fragment
fn fs_outline(in: Quad) -> @location(0) vec4<f32> {
    let inside = textureSampleLevel(mask, smoothed, in.uv, 0.0).r;
    if (inside >= 1.0) {
        discard;
    }
    var most = vec2<f32>(0.0);
    for (var i = 0; i < 24; i = i + 1) {
        // Two thirds of the samples on the outer ring.
        let outer = i < 16;
        let angle = f32(i) * select(0.7853982, 0.3926991, outer);
        let reach = mark.style.x * select(0.5, 1.0, outer);
        let off = vec2<f32>(cos(angle), sin(angle)) * reach * mark.screen.zw;
        most = max(most, textureSampleLevel(mask, smoothed, in.uv + off, 0.0).rg);
    }
    let cover = most.r * (1.0 - inside);
    if (cover <= 0.0) {
        discard;
    }
    return shown_as(mark.color, cover * mix(mark.style.y, 1.0, clamp(most.g / most.r, 0.0, 1.0)));
}
