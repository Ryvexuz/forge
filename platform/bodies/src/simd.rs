//! Eight numbers at once. Kernels are written once, `#[inline(always)]` and generic over [`Wide`],
//! and [`on_widest!`] makes the function that picks AVX2, SSE2 or plain Rust when it runs.
//!
//! Every operation gives the same bits on each of them, so a world does not depend on the
//! processor: there is no fused multiply-add here, no estimated root or reciprocal, and `min` and
//! `max` answer like SSE does (the second when either is not a number). Keep it so.

/// Eight `f32`, or eight yes-or-no answers with all bits of a lane set or none.
pub trait Wide: Copy {
    fn all(v: f32) -> Self;
    fn from_array(v: [f32; 8]) -> Self;
    fn to_array(self) -> [f32; 8];
    fn add(self, o: Self) -> Self;
    fn sub(self, o: Self) -> Self;
    fn mul(self, o: Self) -> Self;
    fn div(self, o: Self) -> Self;
    fn sqrt(self) -> Self;
    /// The smaller; `o` if either is not a number.
    fn min(self, o: Self) -> Self;
    /// The larger; `o` if either is not a number.
    fn max(self, o: Self) -> Self;
    /// Which lanes are smaller than those of `o`.
    fn less(self, o: Self) -> Self;
    /// Which lanes are smaller than those of `o`, or equal.
    fn at_most(self, o: Self) -> Self;
    fn and(self, o: Self) -> Self;
    fn or(self, o: Self) -> Self;
    /// For answers: `yes` where this is set and `no` elsewhere.
    fn pick(self, yes: Self, no: Self) -> Self;
    /// For answers: bit `i` is lane `i`.
    fn bits(self) -> u32;
    /// The largest of the eight. None may be NaN.
    fn most(self) -> f32;
    /// Rows to columns.
    fn turn(rows: [Self; 8]) -> [Self; 8];

    /// Reads eight rows from anywhere and turns them into columns.
    ///
    /// # Safety
    /// Each of `rows` points to eight numbers that nobody changes meanwhile.
    #[inline(always)]
    unsafe fn read_columns(rows: [*const [f32; 8]; 8]) -> [Self; 8] {
        // SAFETY: the caller promises that they are there.
        Self::turn(rows.map(|row| Self::from_array(unsafe { *row })))
    }

    /// Turns columns into rows and writes those that `which` has a bit for.
    ///
    /// # Safety
    /// Each of these `rows` points to eight numbers that nobody else reads or writes meanwhile.
    #[inline(always)]
    unsafe fn write_rows(columns: [Self; 8], rows: [*mut [f32; 8]; 8], which: u8) {
        for (i, (row, to)) in Self::turn(columns).into_iter().zip(rows).enumerate() {
            if which >> i & 1 != 0 {
                // SAFETY: the caller promises that they are there and nobody else's.
                unsafe { *to = row.to_array() };
            }
        }
    }

    #[inline(always)]
    fn zero() -> Self {
        Self::all(0.0)
    }
    #[inline(always)]
    fn neg(self) -> Self {
        Self::all(0.0).sub(self)
    }
    #[inline(always)]
    fn abs(self) -> Self {
        self.max(self.neg())
    }
    /// `self * a + b`, rounded twice.
    #[inline(always)]
    fn mul_add(self, a: Self, b: Self) -> Self {
        self.mul(a).add(b)
    }
}

/// Eight vectors.
#[derive(Clone, Copy)]
pub struct Wide3<W> {
    pub x: W,
    pub y: W,
    pub z: W,
}

impl<W: Wide> Wide3<W> {
    #[inline(always)]
    pub fn new(x: W, y: W, z: W) -> Self {
        Self { x, y, z }
    }
    #[inline(always)]
    pub fn from_arrays([x, y, z]: &[[f32; 8]; 3]) -> Self {
        Self::new(W::from_array(*x), W::from_array(*y), W::from_array(*z))
    }
    #[inline(always)]
    pub fn to_arrays(self) -> [[f32; 8]; 3] {
        [self.x.to_array(), self.y.to_array(), self.z.to_array()]
    }
    #[inline(always)]
    pub fn all(v: crate::math::Vec3) -> Self {
        Self::new(W::all(v.x), W::all(v.y), W::all(v.z))
    }
    #[inline(always)]
    pub fn zero() -> Self {
        Self::new(W::zero(), W::zero(), W::zero())
    }
    #[inline(always)]
    pub fn dot(self, o: Self) -> W {
        self.x.mul(o.x).add(self.y.mul(o.y)).add(self.z.mul(o.z))
    }
    #[inline(always)]
    pub fn cross(self, o: Self) -> Self {
        Self::new(
            self.y.mul(o.z).sub(self.z.mul(o.y)),
            self.z.mul(o.x).sub(self.x.mul(o.z)),
            self.x.mul(o.y).sub(self.y.mul(o.x)),
        )
    }
    /// For answers, as [`Wide::pick`].
    #[inline(always)]
    pub fn pick(which: W, yes: Self, no: Self) -> Self {
        Self::new(
            which.pick(yes.x, no.x),
            which.pick(yes.y, no.y),
            which.pick(yes.z, no.z),
        )
    }
}

impl<W: Wide> std::ops::Add for Wide3<W> {
    type Output = Self;
    #[inline(always)]
    fn add(self, o: Self) -> Self {
        Self::new(self.x.add(o.x), self.y.add(o.y), self.z.add(o.z))
    }
}

impl<W: Wide> std::ops::Sub for Wide3<W> {
    type Output = Self;
    #[inline(always)]
    fn sub(self, o: Self) -> Self {
        Self::new(self.x.sub(o.x), self.y.sub(o.y), self.z.sub(o.z))
    }
}

impl<W: Wide> std::ops::Mul<W> for Wide3<W> {
    type Output = Self;
    #[inline(always)]
    fn mul(self, s: W) -> Self {
        Self::new(self.x.mul(s), self.y.mul(s), self.z.mul(s))
    }
}

/// Plain Rust, for processors without the others and as the measure for them.
#[derive(Clone, Copy)]
#[repr(align(32))]
pub struct Plain([f32; 8]);

impl Plain {
    #[inline(always)]
    fn each(self, o: Self, f: impl Fn(f32, f32) -> f32) -> Self {
        Self(std::array::from_fn(|i| f(self.0[i], o.0[i])))
    }
    #[inline(always)]
    fn bitwise(self, o: Self, f: impl Fn(u32, u32) -> u32) -> Self {
        self.each(o, |a, b| f32::from_bits(f(a.to_bits(), b.to_bits())))
    }
}

/// All bits, or none.
#[inline(always)]
fn answer(yes: bool) -> f32 {
    f32::from_bits(if yes { u32::MAX } else { 0 })
}

impl Wide for Plain {
    #[inline(always)]
    fn all(v: f32) -> Self {
        Self([v; 8])
    }
    #[inline(always)]
    fn from_array(v: [f32; 8]) -> Self {
        Self(v)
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
    fn sqrt(self) -> Self {
        Self(self.0.map(f32::sqrt))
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
    fn less(self, o: Self) -> Self {
        self.each(o, |a, b| answer(a < b))
    }
    #[inline(always)]
    fn at_most(self, o: Self) -> Self {
        self.each(o, |a, b| answer(a <= b))
    }
    #[inline(always)]
    fn and(self, o: Self) -> Self {
        self.bitwise(o, |a, b| a & b)
    }
    #[inline(always)]
    fn or(self, o: Self) -> Self {
        self.bitwise(o, |a, b| a | b)
    }
    #[inline(always)]
    fn pick(self, yes: Self, no: Self) -> Self {
        Self(std::array::from_fn(|i| {
            if self.0[i].to_bits() == 0 {
                no.0[i]
            } else {
                yes.0[i]
            }
        }))
    }
    #[inline(always)]
    fn bits(self) -> u32 {
        (0..8).fold(0, |all, i| all | (self.0[i].to_bits() >> 31) << i)
    }
    #[inline(always)]
    fn most(self) -> f32 {
        self.0
            .iter()
            .fold(self.0[0], |m, &v| if v > m { v } else { m })
    }
    #[inline(always)]
    fn turn(rows: [Self; 8]) -> [Self; 8] {
        std::array::from_fn(|i| Self(std::array::from_fn(|j| rows[j].0[i])))
    }
}

/// Which instructions a test wants for what this thread does, see [`run_with`].
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum With {
    Widest,
    /// Without AVX2.
    Less,
    /// Plain Rust.
    None,
}

#[cfg(test)]
thread_local!(static WITH: std::cell::Cell<With> = const { std::cell::Cell::new(With::Widest) });

#[cfg(test)]
pub fn with() -> With {
    WITH.get()
}

/// Lets all kernels that `run` calls on this thread use other instructions than the widest.
#[cfg(test)]
pub fn run_with<T>(with: With, run: impl FnOnce() -> T) -> T {
    let before = WITH.replace(with);
    let result = run();
    WITH.set(before);
    result
}

/// Four numbers in one register, where no kernel for eight pays off. Needs no choice when it runs:
/// every x86-64 has it. `min`, `max` and comparisons answer as those of [`Wide`].
#[derive(Clone, Copy)]
pub struct Four(four::Inner);

impl std::fmt::Debug for Four {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.to_array().fmt(f)
    }
}

impl Four {
    #[inline(always)]
    pub const fn new(v: [f32; 4]) -> Self {
        Self(four::new(v))
    }
    /// A vector, and what lies behind it.
    #[inline(always)]
    pub const fn of(v: crate::math::Vec3, last: f32) -> Self {
        Self::new([v.x, v.y, v.z, last])
    }
    #[inline(always)]
    pub fn to_array(self) -> [f32; 4] {
        four::to_array(self.0)
    }
    /// With another fourth lane.
    #[inline(always)]
    pub fn with_last(self, last: f32) -> Self {
        Self(four::with_last(self.0, last))
    }
    /// The first three.
    #[inline(always)]
    pub fn vec(self) -> crate::math::Vec3 {
        let [x, y, z, _] = self.to_array();
        crate::math::Vec3::new(x, y, z)
    }
    #[inline(always)]
    pub fn min(self, o: Self) -> Self {
        Self(four::min(self.0, o.0))
    }
    #[inline(always)]
    pub fn max(self, o: Self) -> Self {
        Self(four::max(self.0, o.0))
    }
    /// Bit `i` says whether lane `i` is smaller than that of `o`, or equal.
    #[inline(always)]
    pub fn at_most(self, o: Self) -> u32 {
        four::at_most(self.0, o.0)
    }
}

impl std::ops::Add for Four {
    type Output = Self;
    #[inline(always)]
    fn add(self, o: Self) -> Self {
        Self(four::add(self.0, o.0))
    }
}

impl std::ops::Sub for Four {
    type Output = Self;
    #[inline(always)]
    fn sub(self, o: Self) -> Self {
        Self(four::sub(self.0, o.0))
    }
}

impl std::ops::Mul for Four {
    type Output = Self;
    #[inline(always)]
    fn mul(self, o: Self) -> Self {
        Self(four::mul(self.0, o.0))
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
    pub const fn new(v: [f32; 4]) -> Inner {
        // SAFETY: both are four numbers in a row, whatever their bits.
        unsafe { std::mem::transmute::<[f32; 4], Inner>(v) }
    }
    #[inline(always)]
    pub fn with_last(v: Inner, last: f32) -> Inner {
        // SAFETY: every x86-64 has SSE2.
        unsafe {
            let end = _mm_unpackhi_ps(v, _mm_set1_ps(last));
            _mm_movelh_ps(v, end)
        }
    }
    #[inline(always)]
    pub fn to_array(v: Inner) -> [f32; 4] {
        let mut out = [0.0; 4];
        // SAFETY: every x86-64 has SSE2, and there is room for four.
        unsafe { _mm_storeu_ps(out.as_mut_ptr(), v) };
        out
    }
    #[inline(always)]
    pub fn at_most(a: Inner, b: Inner) -> u32 {
        // SAFETY: every x86-64 has SSE2.
        unsafe { _mm_movemask_ps(_mm_cmple_ps(a, b)) as u32 }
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
    pub const fn new(v: [f32; 4]) -> Inner {
        v
    }
    #[inline(always)]
    pub fn with_last([x, y, z, _]: Inner, last: f32) -> Inner {
        [x, y, z, last]
    }
    #[inline(always)]
    pub fn to_array(v: Inner) -> [f32; 4] {
        v
    }
    #[inline(always)]
    pub fn at_most(a: Inner, b: Inner) -> u32 {
        (0..4).map(|i| u32::from(a[i] <= b[i]) << i).sum()
    }
}

/// Asks the memory for something that is soon to be read, and does not wait for it.
#[inline(always)]
pub fn fetch<T>(there: &T) {
    #[cfg(target_arch = "x86_64")]
    for line in (0..size_of::<T>()).step_by(64) {
        use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
        // SAFETY: SSE is part of x86-64, the place is inside of `there`, and nothing is read or
        // written for the program.
        unsafe { _mm_prefetch::<_MM_HINT_T0>((&raw const *there).cast::<i8>().add(line)) };
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = there;
}

/// Whether [`Avx2`] may be used.
#[inline]
pub fn has_avx2() -> bool {
    #[cfg(test)]
    if with() != With::Widest {
        return false;
    }
    #[cfg(target_arch = "x86_64")]
    return std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    false
}

#[cfg(target_arch = "x86_64")]
pub use x86::{Avx2, Sse2};

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::Wide;
    use std::arch::x86_64::*;

    /// Eight in one register. Name it only behind [`super::has_avx2`], as [`on_widest!`] does.
    #[derive(Clone, Copy)]
    pub struct Avx2(__m256);

    /// Eight in two registers; every x86-64 has them.
    #[derive(Clone, Copy)]
    pub struct Sse2(__m128, __m128);

    impl Wide for Avx2 {
        #[inline(always)]
        fn all(v: f32) -> Self {
            // SAFETY: values of this type exist only where AVX2 does.
            Self(unsafe { _mm256_set1_ps(v) })
        }
        #[inline(always)]
        fn from_array(v: [f32; 8]) -> Self {
            // SAFETY: as in `all`; the array has eight.
            Self(unsafe { _mm256_loadu_ps(v.as_ptr()) })
        }
        #[inline(always)]
        fn to_array(self) -> [f32; 8] {
            let mut v = [0.0; 8];
            // SAFETY: as in `all`; the array has eight.
            unsafe { _mm256_storeu_ps(v.as_mut_ptr(), self.0) };
            v
        }
        #[inline(always)]
        fn add(self, o: Self) -> Self {
            // SAFETY: as in `all`.
            Self(unsafe { _mm256_add_ps(self.0, o.0) })
        }
        #[inline(always)]
        fn sub(self, o: Self) -> Self {
            // SAFETY: as in `all`.
            Self(unsafe { _mm256_sub_ps(self.0, o.0) })
        }
        #[inline(always)]
        fn mul(self, o: Self) -> Self {
            // SAFETY: as in `all`.
            Self(unsafe { _mm256_mul_ps(self.0, o.0) })
        }
        #[inline(always)]
        fn div(self, o: Self) -> Self {
            // SAFETY: as in `all`.
            Self(unsafe { _mm256_div_ps(self.0, o.0) })
        }
        #[inline(always)]
        fn min(self, o: Self) -> Self {
            // SAFETY: as in `all`.
            Self(unsafe { _mm256_min_ps(self.0, o.0) })
        }
        #[inline(always)]
        fn max(self, o: Self) -> Self {
            // SAFETY: as in `all`.
            Self(unsafe { _mm256_max_ps(self.0, o.0) })
        }
        #[inline(always)]
        fn less(self, o: Self) -> Self {
            // SAFETY: as in `all`.
            Self(unsafe { _mm256_cmp_ps::<_CMP_LT_OQ>(self.0, o.0) })
        }
        #[inline(always)]
        fn at_most(self, o: Self) -> Self {
            // SAFETY: as in `all`.
            Self(unsafe { _mm256_cmp_ps::<_CMP_LE_OQ>(self.0, o.0) })
        }
        #[inline(always)]
        fn and(self, o: Self) -> Self {
            // SAFETY: as in `all`.
            Self(unsafe { _mm256_and_ps(self.0, o.0) })
        }
        #[inline(always)]
        fn or(self, o: Self) -> Self {
            // SAFETY: as in `all`.
            Self(unsafe { _mm256_or_ps(self.0, o.0) })
        }
        #[inline(always)]
        fn sqrt(self) -> Self {
            // SAFETY: as in `all`.
            Self(unsafe { _mm256_sqrt_ps(self.0) })
        }
        #[inline(always)]
        fn pick(self, yes: Self, no: Self) -> Self {
            // SAFETY: as in `all`.
            Self(unsafe { _mm256_blendv_ps(no.0, yes.0, self.0) })
        }
        #[inline(always)]
        fn bits(self) -> u32 {
            // SAFETY: as in `all`.
            unsafe { _mm256_movemask_ps(self.0) as u32 }
        }
        #[inline(always)]
        fn most(self) -> f32 {
            // SAFETY: as in `all`.
            unsafe {
                let high = _mm256_extractf128_ps::<1>(self.0);
                let four = _mm_max_ps(_mm256_castps256_ps128(self.0), high);
                let two = _mm_max_ps(four, _mm_movehl_ps(four, four));
                _mm_cvtss_f32(_mm_max_ss(two, _mm_shuffle_ps::<1>(two, two)))
            }
        }
        #[inline(always)]
        fn turn(r: [Self; 8]) -> [Self; 8] {
            // SAFETY: as in `all`.
            unsafe {
                let low = |a: usize, b: usize| _mm256_unpacklo_ps(r[a].0, r[b].0);
                let high = |a: usize, b: usize| _mm256_unpackhi_ps(r[a].0, r[b].0);
                let (a, b, c, d) = (low(0, 1), high(0, 1), low(2, 3), high(2, 3));
                let (e, f, g, h) = (low(4, 5), high(4, 5), low(6, 7), high(6, 7));
                let front = |x, y| _mm256_shuffle_ps::<0x44>(x, y);
                let back = |x, y| _mm256_shuffle_ps::<0xEE>(x, y);
                let top = [front(a, c), back(a, c), front(b, d), back(b, d)];
                let bottom = [front(e, g), back(e, g), front(f, h), back(f, h)];
                std::array::from_fn(|i| {
                    let (x, y) = (top[i & 3], bottom[i & 3]);
                    Self(if i < 4 {
                        _mm256_permute2f128_ps::<0x20>(x, y)
                    } else {
                        _mm256_permute2f128_ps::<0x31>(x, y)
                    })
                })
            }
        }

        // Halves that are put together while they are read need a third fewer shuffles than whole
        // rows, and processors do few of those at once.
        #[inline(always)]
        unsafe fn read_columns(rows: [*const [f32; 8]; 8]) -> [Self; 8] {
            // SAFETY: as in `all`; the caller promises that the rows are there, and `at` is 0 or 4.
            let half = |i: usize, at: usize| unsafe {
                let low = _mm_loadu_ps(rows[i].cast::<f32>().add(at));
                let high = _mm_loadu_ps(rows[i + 4].cast::<f32>().add(at));
                _mm256_insertf128_ps::<1>(_mm256_castps128_ps256(low), high)
            };
            let [a, b, c, d] = turn_halves([half(0, 0), half(1, 0), half(2, 0), half(3, 0)]);
            let [e, f, g, h] = turn_halves([half(0, 4), half(1, 4), half(2, 4), half(3, 4)]);
            [a, b, c, d, e, f, g, h].map(Self)
        }

        #[inline(always)]
        unsafe fn write_rows(columns: [Self; 8], rows: [*mut [f32; 8]; 8], which: u8) {
            let [a, b, c, d, e, f, g, h] = columns.map(|c| c.0);
            let first = turn_halves([a, b, c, d]);
            let second = turn_halves([e, f, g, h]);
            for i in 0..4 {
                if which >> i & 1 != 0 {
                    let to = rows[i].cast::<f32>();
                    // SAFETY: as in `all`; the caller promises that the row is there and theirs.
                    unsafe {
                        _mm_storeu_ps(to, _mm256_castps256_ps128(first[i]));
                        _mm_storeu_ps(to.add(4), _mm256_castps256_ps128(second[i]));
                    }
                }
                if which >> (i + 4) & 1 != 0 {
                    let to = rows[i + 4].cast::<f32>();
                    // SAFETY: as above.
                    unsafe {
                        _mm_storeu_ps(to, _mm256_extractf128_ps::<1>(first[i]));
                        _mm_storeu_ps(to.add(4), _mm256_extractf128_ps::<1>(second[i]));
                    }
                }
            }
        }
    }

    /// Turns four times four numbers in the lower halves, and as many in the upper ones.
    #[inline(always)]
    fn turn_halves([a, b, c, d]: [__m256; 4]) -> [__m256; 4] {
        // SAFETY: only [`Avx2`] uses it, and where that exists the processor can do this.
        unsafe {
            let (ab, ab2) = (_mm256_unpacklo_ps(a, b), _mm256_unpackhi_ps(a, b));
            let (cd, cd2) = (_mm256_unpacklo_ps(c, d), _mm256_unpackhi_ps(c, d));
            [
                _mm256_shuffle_ps::<0x44>(ab, cd),
                _mm256_shuffle_ps::<0xEE>(ab, cd),
                _mm256_shuffle_ps::<0x44>(ab2, cd2),
                _mm256_shuffle_ps::<0xEE>(ab2, cd2),
            ]
        }
    }

    impl Wide for Sse2 {
        #[inline(always)]
        fn all(v: f32) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { Self(_mm_set1_ps(v), _mm_set1_ps(v)) }
        }
        #[inline(always)]
        fn from_array(v: [f32; 8]) -> Self {
            // SAFETY: SSE2 belongs to x86-64, and the array has twice four.
            unsafe { Self(_mm_loadu_ps(v.as_ptr()), _mm_loadu_ps(v.as_ptr().add(4))) }
        }
        #[inline(always)]
        fn to_array(self) -> [f32; 8] {
            let mut v = [0.0; 8];
            // SAFETY: SSE2 belongs to x86-64, and the array has twice four.
            unsafe {
                _mm_storeu_ps(v.as_mut_ptr(), self.0);
                _mm_storeu_ps(v.as_mut_ptr().add(4), self.1);
            }
            v
        }
        #[inline(always)]
        fn add(self, o: Self) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { Self(_mm_add_ps(self.0, o.0), _mm_add_ps(self.1, o.1)) }
        }
        #[inline(always)]
        fn sub(self, o: Self) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { Self(_mm_sub_ps(self.0, o.0), _mm_sub_ps(self.1, o.1)) }
        }
        #[inline(always)]
        fn mul(self, o: Self) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { Self(_mm_mul_ps(self.0, o.0), _mm_mul_ps(self.1, o.1)) }
        }
        #[inline(always)]
        fn div(self, o: Self) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { Self(_mm_div_ps(self.0, o.0), _mm_div_ps(self.1, o.1)) }
        }
        #[inline(always)]
        fn min(self, o: Self) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { Self(_mm_min_ps(self.0, o.0), _mm_min_ps(self.1, o.1)) }
        }
        #[inline(always)]
        fn max(self, o: Self) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { Self(_mm_max_ps(self.0, o.0), _mm_max_ps(self.1, o.1)) }
        }
        #[inline(always)]
        fn less(self, o: Self) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { Self(_mm_cmplt_ps(self.0, o.0), _mm_cmplt_ps(self.1, o.1)) }
        }
        #[inline(always)]
        fn at_most(self, o: Self) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { Self(_mm_cmple_ps(self.0, o.0), _mm_cmple_ps(self.1, o.1)) }
        }
        #[inline(always)]
        fn and(self, o: Self) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { Self(_mm_and_ps(self.0, o.0), _mm_and_ps(self.1, o.1)) }
        }
        #[inline(always)]
        fn or(self, o: Self) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { Self(_mm_or_ps(self.0, o.0), _mm_or_ps(self.1, o.1)) }
        }
        #[inline(always)]
        fn sqrt(self) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { Self(_mm_sqrt_ps(self.0), _mm_sqrt_ps(self.1)) }
        }
        #[inline(always)]
        fn pick(self, yes: Self, no: Self) -> Self {
            // SAFETY: SSE2 belongs to x86-64.
            let one = |m, y, n| unsafe { _mm_or_ps(_mm_and_ps(m, y), _mm_andnot_ps(m, n)) };
            Self(one(self.0, yes.0, no.0), one(self.1, yes.1, no.1))
        }
        #[inline(always)]
        fn bits(self) -> u32 {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe { (_mm_movemask_ps(self.0) | _mm_movemask_ps(self.1) << 4) as u32 }
        }
        #[inline(always)]
        fn most(self) -> f32 {
            // SAFETY: SSE2 belongs to x86-64.
            unsafe {
                let four = _mm_max_ps(self.0, self.1);
                let two = _mm_max_ps(four, _mm_movehl_ps(four, four));
                _mm_cvtss_f32(_mm_max_ss(two, _mm_shuffle_ps::<1>(two, two)))
            }
        }
        #[inline(always)]
        fn turn(r: [Self; 8]) -> [Self; 8] {
            // SAFETY: SSE2 belongs to x86-64.
            let four = |mut a, mut b, mut c, mut d| unsafe {
                _MM_TRANSPOSE4_PS(&mut a, &mut b, &mut c, &mut d);
                [a, b, c, d]
            };
            let first = four(r[0].0, r[1].0, r[2].0, r[3].0);
            let second = four(r[4].0, r[5].0, r[6].0, r[7].0);
            let third = four(r[0].1, r[1].1, r[2].1, r[3].1);
            let fourth = four(r[4].1, r[5].1, r[6].1, r[7].1);
            std::array::from_fn(|i| {
                if i < 4 {
                    Self(first[i], second[i])
                } else {
                    Self(third[i - 4], fourth[i - 4])
                }
            })
        }
    }
}

/// Makes a function out of a kernel, `#[inline(always)] fn kernel<W: Wide>(…)`, that runs it with the
/// widest instructions the processor has:
///
/// ```text
/// on_widest! {
///     /// What it does.
///     pub fn solve(points: &mut [Point], h: f32) = solve_wide;
/// }
/// ```
///
/// The choice costs a load and a jump, so make it once for many, not for each contact.
macro_rules! on_widest {
    ($(#[$about:meta])* $vis:vis unsafe fn $name:ident($($arg:ident: $of:ty),* $(,)?) $(-> $out:ty)? = $kernel:ident;) => {
        $(#[$about])*
        $vis unsafe fn $name($($arg: $of),*) $(-> $out)? {
            #[cfg(test)]
            if $crate::simd::with() == $crate::simd::With::None {
                // SAFETY: passed on to the caller.
                return unsafe { $kernel::<$crate::simd::Plain>($($arg),*) };
            }
            #[cfg(target_arch = "x86_64")]
            {
                #[target_feature(enable = "avx2")]
                unsafe fn avx2($($arg: $of),*) $(-> $out)? {
                    // SAFETY: passed on to the caller.
                    unsafe { $kernel::<$crate::simd::Avx2>($($arg),*) }
                }
                if $crate::simd::has_avx2() {
                    // SAFETY: the processor has just said that it can. The rest is the caller's.
                    unsafe { avx2($($arg),*) }
                } else {
                    // SAFETY: passed on to the caller.
                    unsafe { $kernel::<$crate::simd::Sse2>($($arg),*) }
                }
            }
            // SAFETY: passed on to the caller.
            #[cfg(not(target_arch = "x86_64"))]
            unsafe { $kernel::<$crate::simd::Plain>($($arg),*) }
        }
    };
    ($(#[$about:meta])* $vis:vis fn $name:ident($($arg:ident: $of:ty),* $(,)?) $(-> $out:ty)? = $kernel:ident;) => {
        $(#[$about])*
        $vis fn $name($($arg: $of),*) $(-> $out)? {
            #[cfg(test)]
            if $crate::simd::with() == $crate::simd::With::None {
                return $kernel::<$crate::simd::Plain>($($arg),*);
            }
            #[cfg(target_arch = "x86_64")]
            {
                #[target_feature(enable = "avx2")]
                fn avx2($($arg: $of),*) $(-> $out)? {
                    $kernel::<$crate::simd::Avx2>($($arg),*)
                }
                if $crate::simd::has_avx2() {
                    // SAFETY: the processor has just said that it can.
                    unsafe { avx2($($arg),*) }
                } else {
                    $kernel::<$crate::simd::Sse2>($($arg),*)
                }
            }
            #[cfg(not(target_arch = "x86_64"))]
            $kernel::<$crate::simd::Plain>($($arg),*)
        }
    };
}
#[allow(unused_imports)]
pub(crate) use on_widest;

#[cfg(test)]
mod tests {
    use super::*;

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
            1.0,
        ];
        let some = |i: usize| std::array::from_fn(|k| hard[(i * (k + 3) + k * k) % 8]);
        let bits = |v: [f32; 4]| v.map(|v| if v.is_nan() { 1 } else { v.to_bits() });
        type Two = (fn(Four, Four) -> Four, fn([f32; 4], [f32; 4]) -> [f32; 4]);
        let all: [Two; 5] = [
            (|a, b| a + b, plain_four::add),
            (|a, b| a - b, plain_four::sub),
            (|a, b| a * b, plain_four::mul),
            (Four::min, plain_four::min),
            (Four::max, plain_four::max),
        ];
        for i in 0..64 {
            let (a, b) = (some(i), some(i / 8));
            let (x, y) = (Four::new(a), Four::new(b));
            for (quick, plain) in all {
                let plain = plain(plain_four::new(a), plain_four::new(b));
                assert_eq!(
                    bits(quick(x, y).to_array()),
                    bits(plain_four::to_array(plain))
                );
            }
            assert_eq!(x.at_most(y), plain_four::at_most(a, b));
            let (quick, plain) = (x.with_last(b[0]), plain_four::with_last(a, b[0]));
            assert_eq!(bits(quick.to_array()), bits(plain));
        }
    }

    /// Every operation on numbers that are easy, hard and none at all.
    #[inline(always)]
    fn everything<W: Wide>(a: &[f32; 8], b: &[f32; 8]) -> Vec<u32> {
        let (x, y) = (W::from_array(*a), W::from_array(*b));
        let mut out = Vec::new();
        for v in [
            x.add(y),
            x.sub(y),
            x.mul(y),
            x.div(y),
            x.abs().sqrt(),
            x.min(y),
            x.max(y),
            x.less(y).pick(x, y),
            x.at_most(y).pick(y, x),
            x.less(y).and(y.less(W::all(3.0))).pick(x, y),
            x.less(y).or(y.less(W::all(3.0))).pick(x, y),
            x.neg(),
            x.mul_add(y, x),
            Wide3::new(x, y, x).cross(Wide3::new(y, x, x)).z,
        ] {
            // Which NaN it is may differ, that it is one may not.
            out.extend(
                v.to_array()
                    .map(|v| if v.is_nan() { 1 } else { v.to_bits() }),
            );
        }
        out.push(x.less(y).bits());
        // Of real numbers only, and zero may have either sign.
        let real = x.at_most(x).pick(x, W::zero());
        out.push((real.most() + 0.0).to_bits());
        let rows = std::array::from_fn(|i| x.add(W::all(i as f32 * 16.0)));
        for row in W::turn(rows) {
            out.extend(
                row.to_array()
                    .map(|v| if v.is_nan() { 1 } else { v.to_bits() }),
            );
        }
        out
    }

    /// Reads rows as columns, changes them, and writes most of them back.
    #[inline(always)]
    fn there_and_back<W: Wide>(rows: &mut [[f32; 8]; 8]) {
        let from = std::array::from_fn(|i| std::ptr::from_ref(&rows[i]));
        // SAFETY: they are borrowed.
        let columns = unsafe { W::read_columns(from) }.map(|c| c.mul(W::all(3.0)));
        let to = std::array::from_fn(|i| std::ptr::from_mut(&mut rows[i]));
        // SAFETY: they are borrowed for this alone.
        unsafe { W::write_rows(columns, to, 0b1011_0110) };
    }

    on_widest! { fn there_and_back_widest(rows: &mut [[f32; 8]; 8]) = there_and_back; }

    #[test]
    fn rows_are_read_as_columns_and_written_as_rows() {
        let rows: [[f32; 8]; 8] =
            std::array::from_fn(|i| std::array::from_fn(|j| (i * 8 + j) as f32));
        for with in [With::Widest, With::Less, With::None] {
            let mut all = rows;
            run_with(with, || there_and_back_widest(&mut all));
            for (i, (now, then)) in all.iter().zip(&rows).enumerate() {
                let times = if 0b1011_0110 >> i & 1 != 0 { 3.0 } else { 1.0 };
                assert_eq!(*now, then.map(|v| v * times), "row {i} with {with:?}");
            }
        }
    }

    on_widest! { fn widest(a: &[f32; 8], b: &[f32; 8]) -> Vec<u32> = everything; }

    #[test]
    fn all_instructions_give_the_same_bits() {
        let sets = [
            [1.0, -2.0, 3.5, 0.1, 1e-20, 7.0, -0.3, 2.0],
            [0.3, 4.0, 3.5, -0.7, 1e20, 0.0, -0.0, 1.0 / 3.0],
            [
                f32::NAN,
                0.0,
                f32::INFINITY,
                -0.0,
                5.0,
                f32::MIN_POSITIVE,
                9.0,
                -8.0,
            ],
        ];
        for a in &sets {
            for b in &sets {
                let plain = everything::<Plain>(a, b);
                assert_eq!(plain, widest(a, b));
                #[cfg(target_arch = "x86_64")]
                assert_eq!(plain, everything::<Sse2>(a, b));
            }
        }
    }

    #[test]
    fn turning_makes_rows_of_columns() {
        let rows = std::array::from_fn(|i| Plain(std::array::from_fn(|j| (i * 8 + j) as f32)));
        let turned = Plain::turn(rows);
        assert_eq!(turned[2].0[5], 42.0);
    }
}
