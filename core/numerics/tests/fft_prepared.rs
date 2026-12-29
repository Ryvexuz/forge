use numerics::NumericsError;
use numerics::fft::{Complex, FftComplex, FftPlan, PreparedFft, fft_std, ifft_std};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::f64::consts::TAU;
use std::hint::black_box;

thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

struct CountingAllocator;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

// SAFETY: Forward requests unchanged to System. The const-initialized thread-local
// counter needs no allocation. GlobalAlloc's default realloc and alloc_zeroed
// implementations also go through alloc.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|count| count.set(count.get().wrapping_add(1)));
        // SAFETY: The caller supplied a valid layout for this allocation.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: The pointer was allocated by System with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

fn samples(n: usize) -> Vec<Complex> {
    (0..n)
        .map(|i| {
            let t = i as f64;
            Complex::new((0.31 * t + 0.2).sin(), (0.73 * t - 0.4).cos())
        })
        .collect()
}

fn direct_dft(input: &[Complex], inverse: bool) -> Vec<Complex> {
    let n = input.len();
    let step = if inverse { TAU } else { -TAU } / n as f64;
    let divisor = if inverse { n as f64 } else { 1.0 };
    (0..n)
        .map(|k| {
            let mut re = 0.0;
            let mut im = 0.0;
            for (j, x) in input.iter().enumerate() {
                let (sin, cos) = (step * (j * k) as f64).sin_cos();
                re += x.re * cos - x.im * sin;
                im += x.im * cos + x.re * sin;
            }
            Complex::new(re / divisor, im / divisor)
        })
        .collect()
}

fn assert_close(actual: &[Complex], expected: &[Complex]) {
    assert_eq!(actual.len(), expected.len());
    for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (a.re - b.re).hypot(a.im - b.im) <= 1e-10,
            "length {}, index {i}: {a:?} vs {b:?}",
            actual.len()
        );
    }
}

fn check_transform(mut plan: PreparedFft, n: usize) {
    let input = samples(n);
    let mut buf = input.clone();
    plan.forward_in_place(&mut buf).unwrap();
    assert_close(&buf, &direct_dft(&input, false));
    plan.inverse_in_place(&mut buf).unwrap();
    assert_close(&buf, &input);

    buf.copy_from_slice(&input);
    plan.inverse_in_place(&mut buf).unwrap();
    assert_close(&buf, &direct_dft(&input, true));
}

#[test]
fn rustfft_matches_direct_dft_and_reconstructs() {
    for n in [1, 2, 8, 64, 7, 37] {
        check_transform(PreparedFft::rustfft(n).unwrap(), n);
    }
}

#[test]
fn radix2_matches_direct_dft_and_reconstructs() {
    for n in [1, 2, 8, 64] {
        check_transform(PreparedFft::radix2(n).unwrap(), n);
    }
}

#[test]
fn unsupported_lengths_are_rejected() {
    assert!(matches!(
        PreparedFft::rustfft(0),
        Err(NumericsError::InvalidInput(_))
    ));
    for n in [0, 7, 37] {
        assert!(matches!(
            PreparedFft::radix2(n),
            Err(NumericsError::InvalidInput(_))
        ));
    }
}

#[test]
fn wrong_sizes_leave_samples_unchanged() {
    for mut plan in [
        PreparedFft::rustfft(8).unwrap(),
        PreparedFft::radix2(8).unwrap(),
    ] {
        for n in [0, 7, 9, 16] {
            let original = samples(n);
            let mut buf = original.clone();
            let error = NumericsError::DimensionMismatch {
                expected: "8".into(),
                got: n.to_string(),
            };
            assert_eq!(plan.forward_in_place(&mut buf), Err(error.clone()));
            assert_eq!(buf, original);
            assert_eq!(plan.inverse_in_place(&mut buf), Err(error));
            assert_eq!(buf, original);
        }
        check_transform(plan, 8);
    }
}

#[test]
fn prepared_pairs_allocate_nothing_after_setup() {
    for (mut plan, n) in [
        (PreparedFft::rustfft(37).unwrap(), 37),
        (PreparedFft::rustfft(64).unwrap(), 64),
        (PreparedFft::radix2(64).unwrap(), 64),
    ] {
        let input = samples(n);
        let before_clone = ALLOCATIONS.get();
        let mut buf = black_box(input.clone());
        let before = ALLOCATIONS.get();
        assert!(
            before > before_clone,
            "counter missed the buffer allocation"
        );
        for _ in 0..100 {
            plan.forward_in_place(black_box(&mut buf)).unwrap();
            plan.inverse_in_place(black_box(&mut buf)).unwrap();
        }
        assert_eq!(ALLOCATIONS.get() - before, 0, "length {n}");
        assert_close(&buf, &input);
    }
}

#[test]
fn fft_plan_with_scratch_allocates_nothing() {
    for n in [37usize, 64, 1024] {
        let plan = FftPlan::new(n).unwrap();
        let mut scratch = vec![FftComplex::new(0.0, 0.0); plan.scratch_len()];
        let input = samples(n);
        let mut buf = black_box(input.clone());
        let before = ALLOCATIONS.get();
        for _ in 0..50 {
            plan.forward_in_place_with_scratch(black_box(&mut buf), &mut scratch)
                .unwrap();
            plan.inverse_in_place_with_scratch(black_box(&mut buf), &mut scratch)
                .unwrap();
        }
        assert_eq!(ALLOCATIONS.get() - before, 0, "FftPlan length {n}");
        assert_close(&buf, &input);
    }
}

#[test]
fn std_singleton_is_identity() {
    let singleton = [Complex::new(-0.75, 0.5)];
    assert_eq!(fft_std(&singleton).unwrap(), singleton);
    assert_eq!(ifft_std(&singleton).unwrap(), singleton);
}
