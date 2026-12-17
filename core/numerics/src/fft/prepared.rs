use super::{
    Complex, FftPlan, NumericsError, RustFftComplex, check_len, check_radix2_len, radix2_in_place,
};

/// Fixed-length, in-place transforms on [`Complex`] samples.
///
/// Choose a backend at construction. Successful transforms reuse the plan's
/// storage and allocate nothing. A length mismatch leaves the samples unchanged.
pub struct PreparedFft(Backend);

enum Backend {
    RustFft {
        plan: FftPlan,
        work: Vec<RustFftComplex<f64>>,
        scratch: Vec<RustFftComplex<f64>>,
    },
    Radix2 {
        len: usize,
    },
}

impl PreparedFft {
    /// Prepare RustFFT for any nonzero length, including prime lengths.
    pub fn rustfft(len: usize) -> Result<Self, NumericsError> {
        let plan = FftPlan::new(len)?;
        let scratch = vec![RustFftComplex::default(); plan.scratch_len()];
        Ok(Self(Backend::RustFft {
            plan,
            work: Vec::with_capacity(len),
            scratch,
        }))
    }

    /// Prepare the std-only radix-2 transform. Rejects non-powers of two and zero.
    pub fn radix2(len: usize) -> Result<Self, NumericsError> {
        check_radix2_len(len)?;
        Ok(Self(Backend::Radix2 { len }))
    }

    /// Replace the samples with their unscaled forward transform.
    pub fn forward_in_place(&mut self, buf: &mut [Complex]) -> Result<(), NumericsError> {
        self.process(buf, false)
    }

    /// Replace the spectrum with its inverse transform, normalized by `1 / len`.
    pub fn inverse_in_place(&mut self, buf: &mut [Complex]) -> Result<(), NumericsError> {
        self.process(buf, true)
    }

    fn process(&mut self, buf: &mut [Complex], inverse: bool) -> Result<(), NumericsError> {
        match &mut self.0 {
            Backend::RustFft {
                plan,
                work,
                scratch,
            } => plan.process_with_buffers(buf, scratch, work, inverse),
            Backend::Radix2 { len } => {
                check_len(*len, buf.len())?;
                radix2_in_place(buf, inverse);
                Ok(())
            }
        }
    }
}
