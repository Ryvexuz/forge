//! Eight numbers at once, for tracing. Kernels are written once, `#[inline(always)]` and generic over
//! [`Wide`]; the processor's widest instructions are picked when the program runs. The same way of
//! doing it as in our physics engine (`platform/bodies/src/simd.rs`).
//!
//! Every operation gives the same bits on each of them, so a picture does not depend on the processor:
//! there is no fused multiply-add here and no estimated reciprocal, and `min` and `max` answer like SSE
//! does (the second when either is not a number). Keep it so.

use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicU8, Ordering};

/// Eight `f32`, or eight yes-or-no answers with all bits of a lane set or none.
pub trait Wide: Copy {
    fn all(v: f32) -> Self;
    fn from_array(v: &[f32; 8]) -> Self;
    fn to_array(self) -> [f32; 8];
    fn add(self, o: Self) -> Self;
    fn sub(self, o: Self) -> Self;
    fn mul(self, o: Self) -> Self;
    fn div(self, o: Self) -> Self;
    fn min(self, o: Self) -> Self;
    fn max(self, o: Self) -> Self;
    /// Which lanes are smaller than those of `o`, or equal.
    fn at_most(self, o: Self) -> Self;
    fn and(self, o: Self) -> Self;
    fn or(self, o: Self) -> Self;
    /// For answers: bit `i` is lane `i`.
    fn bits(self) -> u32;
    /// Writes those of `all` whose bit is set one behind the other. What stands behind them means nothing.
    #[inline(always)]
    fn pack(all: &[u32; 8], bits: u32, to: &mut [MaybeUninit<u32>; 8]) {
        let mut at = 0;
        for (i, one) in all.iter().enumerate() {
            to[at].write(*one);
            at += (bits >> i & 1) as usize;
        }
    }
}

/// Plain Rust, for processors without the others and as the measure for them.
#[cfg(any(test, not(target_arch = "x86_64")))]
#[derive(Clone, Copy)]
#[repr(align(32))]
pub struct Plain([f32; 8]);

#[cfg(any(test, not(target_arch = "x86_64")))]
impl Plain {
    #[inline(always)]
    fn each(self, o: Self, f: impl Fn(f32, f32) -> f32) -> Self {
        Self(std::array::from_fn(|i| f(self.0[i], o.0[i])))
    }
}

#[cfg(any(test, not(target_arch = "x86_64")))]
impl Wide for Plain {
    #[inline(always)]
    fn all(v: f32) -> Self {
        Self([v; 8])
    }
    #[inline(always)]
    fn from_array(v: &[f32; 8]) -> Self {
        Self(*v)
    }
    #[inline(always)]
    fn to_array(self) -> [f32; 8] {
        self.0
    }
    #[inline(always)]
    fn add(self, o: Self) -> Self {
        self.each(o, |a, b| a + b)
    }
    #[inline(always)]
    fn sub(self, o: Self) -> Self {
        self.each(o, |a, b| a - b)
    }
    #[inline(always)]
    fn mul(self, o: Self) -> Self {
        self.each(o, |a, b| a * b)
    }
    #[inline(always)]
    fn div(self, o: Self) -> Self {
        self.each(o, |a, b| a / b)
    }
    #[inline(always)]
    fn min(self, o: Self) -> Self {
        self.each(o, |a, b| if a < b { a } else { b })
    }
    #[inline(always)]
    fn max(self, o: Self) -> Self {
        self.each(o, |a, b| if a > b { a } else { b })
    }
    #[inline(always)]
    fn at_most(self, o: Self) -> Self {
        self.each(o, |a, b| f32::from_bits(if a <= b { u32::MAX } else { 0 }))
    }
    #[inline(always)]
    fn and(self, o: Self) -> Self {
        self.each(o, |a, b| f32::from_bits(a.to_bits() & b.to_bits()))
    }
    #[inline(always)]
    fn or(self, o: Self) -> Self {
        self.each(o, |a, b| f32::from_bits(a.to_bits() | b.to_bits()))
    }
    #[inline(always)]
    fn bits(self) -> u32 {
        (0..8).fold(0, |all, i| all | (self.0[i].to_bits() >> 31) << i)
    }
}

/// Four numbers in one register, for putting trees together. Every x86-64 has it.
#[derive(Clone, Copy)]
pub struct Four(four::Inner);

macro_rules! four_each {
    ($($(#[$about:meta])* $name:ident)*) => {$(
        $(#[$about])*
        #[inline(always)]
        pub fn $name(self, o: Self) -> Self {
            Self(four::$name(self.0, o.0))
        }
    )*};
}

impl Four {
    #[inline(always)]
    pub fn new(v: [f32; 4]) -> Self {
        Self(four::new(v))
    }
    #[inline(always)]
    pub fn all(v: f32) -> Self {
        Self(four::new([v; 4]))
    }
    #[inline(always)]
    pub fn to_array(self) -> [f32; 4] {
        four::to_array(self.0)
    }
    /// Towards zero.
    #[inline(always)]
    pub fn to_whole(self) -> [i32; 4] {
        four::to_whole(self.0)
    }
    four_each! {
        add
        sub
        mul
        /// The smaller; `o` if either is not a number.
        min
        /// The larger; `o` if either is not a number.
        max
    }
}

impl std::fmt::Debug for Four {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.to_array().fmt(f)
    }
}

#[cfg(target_arch = "x86_64")]
mod four {
    use std::arch::x86_64::*;

    pub type Inner = __m128;

    macro_rules! each {
        ($($name:ident = $what:ident;)*) => {$(
            #[inline(always)]
            pub fn $name(a: Inner, b: Inner) -> Inner {
                // SAFETY: every x86-64 has SSE2.
                unsafe { $what(a, b) }
            }
        )*};
    }
    each! {
        add = _mm_add_ps;
        sub = _mm_sub_ps;
        mul = _mm_mul_ps;
        min = _mm_min_ps;
        max = _mm_max_ps;
    }
    #[inline(always)]
    pub fn new(v: [f32; 4]) -> Inner {
        // SAFETY: every x86-64 has SSE2, and there are four.
        unsafe { _mm_loadu_ps(v.as_ptr()) }
    }
    #[inline(always)]
    pub fn to_array(v: Inner) -> [f32; 4] {
        let mut out = [0.0; 4];
        // SAFETY: every x86-64 has SSE2, and there is room for four.
        unsafe { _mm_storeu_ps(out.as_mut_ptr(), v) };
        out
    }
    #[inline(always)]
    pub fn to_whole(v: Inner) -> [i32; 4] {
        let mut out = [0; 4];
        // SAFETY: every x86-64 has SSE2, and there is room for four.
        unsafe { _mm_storeu_si128(out.as_mut_ptr().cast(), _mm_cvttps_epi32(v)) };
        out
    }
}

#[cfg(not(target_arch = "x86_64"))]
use plain_four as four;

/// [`four`] without any instructions of its own.
#[cfg(any(test, not(target_arch = "x86_64")))]
mod plain_four {
    pub type Inner = [f32; 4];

    macro_rules! each {
        ($($name:ident = $what:expr;)*) => {$(
            #[inline(always)]
            pub fn $name(a: Inner, b: Inner) -> Inner {
                let what: fn(f32, f32) -> f32 = $what;
                std::array::from_fn(|i| what(a[i], b[i]))
            }
        )*};
    }
    each! {
        add = |a, b| a + b;
        sub = |a, b| a - b;
        mul = |a, b| a * b;
        min = |a, b| if a < b { a } else { b };
        max = |a, b| if a > b { a } else { b };
    }
    #[inline(always)]
    pub fn new(v: [f32; 4]) -> Inner {
        v
    }
    #[inline(always)]
    pub fn to_array(v: Inner) -> [f32; 4] {
        v
    }
    /// What does not fit is the least number, as SSE has it.
    #[inline(always)]
    pub fn to_whole(v: Inner) -> [i32; 4] {
        v.map(|v| {
            if (-2_147_483_648.0..2_147_483_648.0).contains(&v) {
                v as i32
            } else {
                i32::MIN
            }
        })
    }
}

#[cfg(target_arch = "x86_64")]
pub use x86::{Avx2, Sse2};

/// Whether [`Avx2`] may be used. Every processor with AVX2 has the small instructions that go with it.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub fn has_avx2() -> bool {
    // Asked for every ray, so once is enough to look: 0 is not known yet, 1 is no, 2 is yes.
    static KNOWN: AtomicU8 = AtomicU8::new(0);
    match KNOWN.load(Ordering::Relaxed) {
        0 => {
            let has = std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("bmi1")
                && std::arch::is_x86_feature_detected!("lzcnt")
                && std::arch::is_x86_feature_detected!("popcnt");
            KNOWN.store(1 + u8::from(has), Ordering::Relaxed);
            has
        }
        known => known == 2,
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::Wide;
    use std::arch::x86_64::*;
    use std::mem::MaybeUninit;

    /// Eight in one register. Name it only behind [`super::has_avx2`].
    #[derive(Clone, Copy)]
    pub struct Avx2(__m256);

    /// Eight in two registers; every x86-64 has them.
    #[derive(Clone, Copy)]
    pub struct Sse2(__m128, __m128);

    macro_rules! avx2_each {
        ($($name:ident = $what:expr;)*) => {$(
            #[inline(always)]
            fn $name(self, o: Self) -> Self {
                // SAFETY: values of this type exist only where AVX2 does.
                Self(unsafe { $what(self.0, o.0) })
            }
        )*};
    }

    /// For each choice of eight, the places of the chosen ones, a byte each.
    static CHOSEN: [u64; 256] = {
        let mut all = [0; 256];
        let mut bits = 0;
        while bits < 256 {
            let (mut i, mut at) = (0, 0);
            while i < 8 {
                if bits >> i & 1 == 1 {
                    all[bits] |= (i as u64) << (8 * at);
                    at += 1;
                }
                i += 1;
            }
            bits += 1;
        }
        all
    };

    impl Wide for Avx2 {
        #[inline(always)]
        fn pack(all: &[u32; 8], bits: u32, to: &mut [MaybeUninit<u32>; 8]) {
            let places = CHOSEN[(bits & 0xff) as usize] as i64;
            // SAFETY: only used where the processor has AVX2; eight are read and there is room for eight.
            unsafe {
                let all = _mm256_loadu_si256(all.as_ptr().cast());
                let places = _mm256_cvtepu8_epi32(_mm_cvtsi64_si128(places));
                _mm256_storeu_si256(
                    to.as_mut_ptr().cast(),
                    _mm256_permutevar8x32_epi32(all, places),
                );
            }
        }
        avx2_each! {
            add = _mm256_add_ps;
            sub = _mm256_sub_ps;
            mul = _mm256_mul_ps;
            div = _mm256_div_ps;
            min = _mm256_min_ps;
            max = _mm256_max_ps;
            and = _mm256_and_ps;
            or = _mm256_or_ps;
            at_most = |a, b| _mm256_cmp_ps::<_CMP_LE_OQ>(a, b);
        }
        #[inline(always)]
        fn all(v: f32) -> Self {
            // SAFETY: only named where the processor has AVX2.
            Self(unsafe { _mm256_set1_ps(v) })
        }
        #[inline(always)]
        fn from_array(v: &[f32; 8]) -> Self {
            // SAFETY: as in `all`; there are eight.
            Self(unsafe { _mm256_loadu_ps(v.as_ptr()) })
        }
        #[inline(always)]
        fn to_array(self) -> [f32; 8] {
            let mut v = [0.0; 8];
            // SAFETY: as in `all`; there is room for eight.
            unsafe { _mm256_storeu_ps(v.as_mut_ptr(), self.0) };
            v
        }
        #[inline(always)]
        fn bits(self) -> u32 {
            // SAFETY: as in `all`.
            unsafe { _mm256_movemask_ps(self.0) as u32 }
        }
    }

    macro_rules! sse2_each {
        ($($name:ident = $what:ident;)*) => {$(
            #[inline(always)]
            fn $name(self, o: Self) -> Self {
                // SAFETY: SSE2 belongs to x86-64.
                unsafe { Self($what(self.0, o.0), $what(self.1, o.1)) }
            }
        )*};
    }

    impl Wide for Sse2 {
        sse2_each! {
            add = _mm_add_ps;
            sub = _mm_sub_ps;
            mul = _mm_mul_ps;
            div = _mm_div_ps;
            min = _mm_min_ps;
            max = _mm_max_ps;
            and = _mm_and_ps;
            or = _mm_or_ps;
            at_most = _mm_cmple_ps;
        }
        #[inline(always)]
        fn all(v: f32) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { Self(_mm_set1_ps(v), _mm_set1_ps(v)) }
        }
        #[inline(always)]
        fn from_array(v: &[f32; 8]) -> Self {
            // SAFETY: SSE2 belongs to x86-64, and there are twice four.
            unsafe { Self(_mm_loadu_ps(v.as_ptr()), _mm_loadu_ps(v.as_ptr().add(4))) }
        }
        #[inline(always)]
        fn to_array(self) -> [f32; 8] {
            let mut v = [0.0; 8];
            // SAFETY: SSE2 belongs to x86-64, and there is room for twice four.
            unsafe {
                _mm_storeu_ps(v.as_mut_ptr(), self.0);
                _mm_storeu_ps(v.as_mut_ptr().add(4), self.1);
            }
            v
        }
        #[inline(always)]
        fn bits(self) -> u32 {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { (_mm_movemask_ps(self.0) | _mm_movemask_ps(self.1) << 4) as u32 }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn everything<W: Wide>(a: &[f32; 8], b: &[f32; 8]) -> Vec<u32> {
        let (x, y) = (W::from_array(a), W::from_array(b));
        let all = [
            x.add(y),
            x.sub(y),
            x.mul(y),
            x.div(y),
            x.min(y),
            x.max(y),
            x.at_most(y).and(x),
            x.at_most(y).or(y),
        ];
        let numbers = all.into_iter().flat_map(|v| v.to_array());
        let mut out: Vec<u32> = numbers
            .map(|v| if v.is_nan() { 1 } else { v.to_bits() })
            .collect();
        out.push(x.at_most(y).bits());
        out
    }

    #[test]
    fn every_width_gives_the_same_bits() {
        let hard = [
            0.0,
            -0.0,
            1.5,
            -7.25e20,
            f32::INFINITY,
            f32::NAN,
            3.0e-39,
            0.1,
        ];
        for i in 0..64 {
            let a = std::array::from_fn(|k| hard[(i + k) % 8]);
            let b = std::array::from_fn(|k| hard[(i / 8 + k * 3) % 8]);
            let plain = everything::<Plain>(&a, &b);
            #[cfg(target_arch = "x86_64")]
            {
                assert_eq!(plain, everything::<Sse2>(&a, &b));
                if has_avx2() {
                    assert_eq!(plain, everything::<Avx2>(&a, &b));
                }
            }
            assert_eq!(plain.len(), 65);
        }
    }

    #[test]
    fn those_with_a_bit_come_one_behind_the_other() {
        fn packed<W: Wide>(bits: u32) -> Vec<u32> {
            let mut to = [MaybeUninit::new(0); 8];
            W::pack(&[10, 11, 12, 13, 14, 15, 16, 17], bits, &mut to);
            // SAFETY: all of them were written above.
            to[..bits.count_ones() as usize]
                .iter()
                .map(|v| unsafe { v.assume_init() })
                .collect()
        }
        for bits in 0..256 {
            let right: Vec<u32> = (0..8)
                .filter(|i| bits >> i & 1 == 1)
                .map(|i| 10 + i)
                .collect();
            assert_eq!(packed::<Plain>(bits), right);
            #[cfg(target_arch = "x86_64")]
            if has_avx2() {
                assert_eq!(packed::<Avx2>(bits), right);
            }
        }
    }

    #[test]
    fn four_are_the_same_with_and_without_a_register() {
        let hard = [
            0.0,
            -0.0,
            1.5,
            -7.25e20,
            f32::INFINITY,
            f32::NAN,
            3.0e-39,
            -2.75,
        ];
        let bits = |v: [f32; 4]| v.map(|v| if v.is_nan() { 1 } else { v.to_bits() });
        for i in 0..64 {
            let a: [f32; 4] = std::array::from_fn(|k| hard[(i + k) % 8]);
            let b: [f32; 4] = std::array::from_fn(|k| hard[(i / 8 + k * 3) % 8]);
            let (x, y) = (Four::new(a), Four::new(b));
            assert_eq!(bits(x.add(y).to_array()), bits(plain_four::add(a, b)));
            assert_eq!(bits(x.sub(y).to_array()), bits(plain_four::sub(a, b)));
            assert_eq!(bits(x.mul(y).to_array()), bits(plain_four::mul(a, b)));
            assert_eq!(bits(x.min(y).to_array()), bits(plain_four::min(a, b)));
            assert_eq!(bits(x.max(y).to_array()), bits(plain_four::max(a, b)));
            assert_eq!(x.to_whole(), plain_four::to_whole(a));
            assert_eq!(bits(plain_four::to_array(plain_four::new(a))), bits(a));
        }
    }
}
