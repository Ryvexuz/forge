// Of a triangle that is there in part, that share of the rays hits it.
fn is_there(i: u32, there: u32, u: f32, v: f32) -> bool {
    return there == 255u || chance() * 255.0 < f32(there);
}
