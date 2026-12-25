//! Random numbers that depend only on the effect's seed, the number of the particle and what
//! they are for, so that a particle is the same no matter how many others there are. The mixing
//! is PCG-3D by Jarzynski and Olano (2020), which shaders can repeat bit by bit.

/// Three numbers from 0 up to but not including 1.
pub fn three(seed: u32, particle: u32, purpose: u32) -> [f32; 3] {
    let mix = |v: u32| v.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    let [mut x, mut y, mut z] = [mix(seed), mix(particle), mix(purpose)];
    let turn = |x: &mut u32, y: &mut u32, z: &mut u32| {
        *x = x.wrapping_add(y.wrapping_mul(*z));
        *y = y.wrapping_add(z.wrapping_mul(*x));
        *z = z.wrapping_add(x.wrapping_mul(*y));
    };
    turn(&mut x, &mut y, &mut z);
    x ^= x >> 16;
    y ^= y >> 16;
    z ^= z >> 16;
    turn(&mut x, &mut y, &mut z);
    [x, y, z].map(|v| (v >> 8) as f32 / 16_777_216.0)
}

#[cfg(test)]
mod tests {
    use super::three;

    #[test]
    fn numbers_are_spread_evenly_and_do_not_go_together() {
        let count = 20_000;
        let mut sums = [0.0f64; 3];
        let mut squares = [0.0f64; 3];
        let mut products = [0.0f64; 3];
        for n in 0..count {
            let v = three(7, n, 1).map(f64::from);
            assert!(v.iter().all(|v| (0.0..1.0).contains(v)));
            for i in 0..3 {
                sums[i] += v[i];
                squares[i] += (v[i] - 0.5).powi(2);
                products[i] += (v[i] - 0.5) * (v[(i + 1) % 3] - 0.5);
            }
        }
        for i in 0..3 {
            assert!((sums[i] / f64::from(count) - 0.5).abs() < 0.01);
            assert!((squares[i] / f64::from(count) - 1.0 / 12.0).abs() < 0.002);
            assert!((products[i] / f64::from(count)).abs() < 0.002);
        }
        assert_ne!(three(7, 3, 1), three(8, 3, 1));
        assert_ne!(three(7, 3, 1), three(7, 3, 2));
    }
}
