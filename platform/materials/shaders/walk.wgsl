// The way of the view and of the sunlight through a surface from pictures with real depth. Written once for each
// set of pictures: NAME tells them apart, TAKES and GIVES are what else it takes to find them, and
// HIGH(uv, level) reads the height.
// How deep the surface lies at `uv + by`, from 0 to 1. A loose picture is laid the same way all along such a
// short walk, so `whole` is where its place is in the picture. Each piece has a place of its own.
fn graph_low_NAME(TAKESwhole: vec2<f32>, uv: vec2<f32>, by: vec2<f32>, level: f32, grain: f32, cells: vec2<f32>,
    lay: i32, side: f32) -> f32 {
    if (lay == 0) {
        return 1.0 - HIGH(whole + by, level);
    }
    return 1.0 - HIGH(graph_spots(uv + by, grain, cells, lay, side).first, level);
}
// How far from `uv` the view ends (x and y), how deep that is (z), and how much of the sun gets there (w). `view` and `sun`
// are how far they go along the surface on their way from its top to its bottom, and `whole` is what `graph_whole` says.
fn graph_walk_NAME(TAKESwhole: vec2<f32>, uv: vec2<f32>, view: vec2<f32>, sun: vec2<f32>, steps: f32, shaded: bool, texels: vec2<f32>,
    grain: vec2<f32>, cells: vec2<f32>, lay: i32, side: f32) -> vec4<f32> {
    // The size is chosen before, since there are no neighbours to ask in here.
    let level = max(0.5 * log2(max(grain.y * texels.x * texels.y, 1e-9)), 0.0);
    // Even steps down to the first one below the surface, and then where a line between the last two meets it
    // (Tatarchuk 2006). The sides of stones show the steps without another look there. Those of pebbles do not.
    let part = 1.0 / steps;
    var above = 0.0;
    var above_by = graph_low_NAME(GIVESwhole, uv, vec2<f32>(0.0), level, grain.x, cells, lay, side);
    var low = above_by;
    if (steps > 0.5) {
        low = 0.0;
        for (var k = 1.0; k <= steps; k = k + 1.0) {
            let next = k * part;
            let by = graph_low_NAME(GIVESwhole, uv, -view * next, level, grain.x, cells, lay, side) - next;
            if (by <= 0.0) {
                low = above + part * above_by / max(above_by - by, 1e-6);
                if (lay != 0) {
                    let again = graph_low_NAME(GIVESwhole, uv, -view * low, level, grain.x, cells, lay, side) - low;
                    if (again > 0.0) {
                        low = low + (next - low) * again / max(again - by, 1e-6);
                    } else {
                        low = above + (low - above) * above_by / max(above_by - again, 1e-6);
                    }
                }
                break;
            }
            above = next;
            above_by = by;
        }
    }
    let end = -view * select(0.0, low, steps > 0.5);
    var lit = 1.0;
    if (shaded && low > 0.04) {
        // The farthest that anything stands above the ray says how much of the sun it takes. Among pebbles nobody
        // sees how exact that is.
        let looks = select(SUNWARD, 0.5 * SUNWARD, lay == 0);
        var over = 0.0;
        for (var k = 0.0; k < looks; k = k + 1.0) {
            let ray = low * (1.0 - (k + 0.5) / looks);
            over = max(over, ray - graph_low_NAME(GIVESwhole, uv, end + sun * (low - ray), level, grain.x, cells, lay, side));
        }
        lit = clamp(1.0 - over * 8.0, 0.0, 1.0);
    }
    return vec4<f32>(end, low, lit);
}
