//! Deterministic fuzz/property checks for overlay robustness.

use gis_core::overlay::{MultiPolygon, Polygon, difference, intersection, is_valid, union};

struct Lcg(u64);

impl Lcg {
    fn next_f(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((self.0 >> 33) as f64) / ((1u64 << 31) as f64)
    }
}

fn random_rect(rng: &mut Lcg) -> MultiPolygon {
    let x0 = rng.next_f() * 10.0;
    let y0 = rng.next_f() * 10.0;
    let w = 0.2 + rng.next_f() * 3.0;
    let h = 0.2 + rng.next_f() * 3.0;
    MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[x0, y0], [x0 + w, y0], [x0 + w, y0 + h], [x0, y0 + h]]).unwrap(),
    )
}

#[test]
fn fuzz_rectangle_boolean_identities() {
    let mut rng = Lcg(0xC0FFEE);
    for i in 0..64 {
        let a = random_rect(&mut rng);
        let b = random_rect(&mut rng);
        assert!(is_valid(&a).valid, "case {i} A invalid");
        assert!(is_valid(&b).valid, "case {i} B invalid");
        let u = union(&a, &b).unwrap();
        let i_ab = intersection(&a, &b).unwrap();
        let d = difference(&a, &b).unwrap();
        let area_u = u.area();
        let area_i = i_ab.area();
        let area_d = d.area();
        let expected_u = a.area() + b.area() - area_i;
        assert!(
            (area_u - expected_u).abs() <= 1e-4 * expected_u.max(1.0),
            "case {i}: union {area_u} != A+B-I {expected_u}"
        );
        assert!(
            (area_d + area_i - a.area()).abs() <= 1e-4 * a.area().max(1.0),
            "case {i}: difference+intersection {} != A {}",
            area_d + area_i,
            a.area()
        );
        assert!(area_i <= a.area() + 1e-6 && area_i <= b.area() + 1e-6);
    }
}

#[test]
fn fuzz_adversarial_sliver_and_duplicate_vertices() {
    let sliver = MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1e-9], [0.0, 1e-9]]).unwrap(),
    );
    let square = MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]).unwrap(),
    );
    let i = intersection(&sliver, &square).unwrap();
    assert!(i.area() >= 0.0);

    let dup = MultiPolygon::from_polygon(
        Polygon::from_exterior(&[
            [0.0, 0.0],
            [0.0, 0.0],
            [1.0, 0.0],
            [1.0, 1.0],
            [1.0, 1.0],
            [0.0, 1.0],
            [0.0, 0.0],
        ])
        .unwrap(),
    );
    let u = union(&dup, &square).unwrap();
    assert!((u.area() - 1.0).abs() < 1e-6);
}

#[test]
fn fuzz_bowtie_does_not_panic() {
    let bowtie = MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[0.0, 0.0], [1.0, 1.0], [1.0, 0.0], [0.0, 1.0]]).unwrap(),
    );
    let square = MultiPolygon::from_polygon(
        Polygon::from_exterior(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]).unwrap(),
    );
    let _ = union(&bowtie, &square);
    let _ = intersection(&bowtie, &square);
}
