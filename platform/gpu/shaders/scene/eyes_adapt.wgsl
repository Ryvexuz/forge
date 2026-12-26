struct Rule {
    share: f32,     // of the way to an even brightness that exposure goes
    lowest: f32,    // in stops
    highest: f32,
    step: f32,      // seconds since the last picture, or less than nothing for a new start
    darker: f32,    // stops a second when it gets brighter, and when it gets darker
    brighter: f32,
    pad: vec2<f32>,
};

@group(0) @binding(0) var<uniform> rule: Rule;
@group(0) @binding(1) var<storage, read_write> counts: array<atomic<u32>, 32>;
@group(0) @binding(2) var<storage, read_write> eyes: vec4<f32>;     // stops of exposure, 1 once they are known

const STEPS: u32 = 32u;

// Turns the brightness of the picture as a whole into exposure. The darkest and the brightest parts do
// not count.
@compute @workgroup_size(1)
fn cs_adapt() {
    var held: array<f32, 32>;
    var all = 0.0;
    for (var i = 0u; i < STEPS; i = i + 1u) {
        held[i] = f32(atomicExchange(&counts[i], 0u));
        all = all + held[i];
    }
    if (all <= 0.0) {
        return;
    }
    let range = vec2<f32>(0.1, 0.92) * all;
    var before = 0.0;
    var sum = 0.0;
    for (var i = 0u; i < STEPS; i = i + 1u) {
        let part = max(min(before + held[i], range.y) - max(before, range.x), 0.0);
        sum = sum + part * f32(i);
        before = before + held[i];
    }
    let mean = stops_of(sum / (range.y - range.x) + 0.5);
    let goal = clamp((MIDDLE - mean) * rule.share, rule.lowest, rule.highest);
    if (rule.step < 0.0 || eyes.y < 0.5) {
        eyes = vec4<f32>(goal, 1.0, mean, 0.0);
        return;
    }
    // They hurry when there is far to go, and arrive softly.
    let gap = goal - eyes.x;
    let speed = select(rule.darker, rule.brighter, gap > 0.0);
    let way = gap * (1.0 - exp(-rule.step * speed));
    eyes = vec4<f32>(eyes.x + way, 1.0, mean, 0.0);
}
