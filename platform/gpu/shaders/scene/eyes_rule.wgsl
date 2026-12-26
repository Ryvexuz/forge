// As in eyes.rs, for the shaders there.
struct Rule {
    share: f32,     // of the way to an even brightness that exposure goes
    lowest: f32,    // in stops
    highest: f32,
    step: f32,      // seconds since the last picture, or less than nothing for a new start
    darker: f32,    // stops a second when it gets brighter, and when it gets darker
    brighter: f32,
    covers: f32,    // 1 when alpha says how much of a pixel there is
    pad: f32,
};
