//! Automatic differentiation: forward-mode dual numbers and reverse-mode tape.

use crate::dense::DMatrix;
use crate::NumericsError;
use core::cell::RefCell;
use core::fmt;
use core::ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Sub, SubAssign};

/// Forward-mode dual number `val + deriv * eps` (`eps^2 = 0`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Dual {
    pub val: f64,
    pub deriv: f64,
}

impl Dual {
    #[inline]
    pub const fn new(val: f64, deriv: f64) -> Self {
        Self { val, deriv }
    }

    #[inline]
    pub const fn constant(val: f64) -> Self {
        Self { val, deriv: 0.0 }
    }

    #[inline]
    pub const fn variable(val: f64) -> Self {
        Self { val, deriv: 1.0 }
    }

    #[inline]
    pub fn sin(self) -> Self {
        Self::new(self.val.sin(), self.val.cos() * self.deriv)
    }

    #[inline]
    pub fn cos(self) -> Self {
        Self::new(self.val.cos(), -self.val.sin() * self.deriv)
    }

    #[inline]
    pub fn tan(self) -> Self {
        let c = self.val.cos();
        Self::new(self.val.tan(), self.deriv / (c * c))
    }

    #[inline]
    pub fn exp(self) -> Self {
        let e = self.val.exp();
        Self::new(e, e * self.deriv)
    }

    #[inline]
    pub fn ln(self) -> Self {
        Self::new(self.val.ln(), self.deriv / self.val)
    }

    #[inline]
    pub fn sqrt(self) -> Self {
        let s = self.val.sqrt();
        Self::new(s, self.deriv / (2.0 * s))
    }

    #[inline]
    pub fn powf(self, p: f64) -> Self {
        let deriv = if p == 0.0 {
            0.0
        } else {
            p * self.val.powf(p - 1.0) * self.deriv
        };
        Self::new(self.val.powf(p), deriv)
    }

    /// Dual power `self^exp` (assumes `self.val > 0` when `exp.deriv != 0`).
    #[inline]
    pub fn pow_dual(self, exp: Self) -> Self {
        if exp.deriv == 0.0 {
            return self.powf(exp.val);
        }
        let v = self.val.powf(exp.val);
        let d_self = if exp.val == 0.0 {
            0.0
        } else {
            exp.val * self.val.powf(exp.val - 1.0) * self.deriv
        };
        let d_exp = v * self.val.ln() * exp.deriv;
        Self::new(v, d_self + d_exp)
    }

    #[inline]
    pub fn abs(self) -> Self {
        let s = if self.val >= 0.0 { 1.0 } else { -1.0 };
        Self::new(self.val.abs(), self.deriv * s)
    }

    #[inline]
    pub fn tanh(self) -> Self {
        let t = self.val.tanh();
        Self::new(t, (1.0 - t * t) * self.deriv)
    }

    #[inline]
    pub fn recip(self) -> Self {
        Self::new(1.0 / self.val, -self.deriv / (self.val * self.val))
    }
}

impl Neg for Dual {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.val, -self.deriv)
    }
}

impl Add for Dual {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::new(self.val + rhs.val, self.deriv + rhs.deriv)
    }
}

impl Add<f64> for Dual {
    type Output = Self;
    #[inline]
    fn add(self, rhs: f64) -> Self {
        Self::new(self.val + rhs, self.deriv)
    }
}

impl Add<Dual> for f64 {
    type Output = Dual;
    #[inline]
    fn add(self, rhs: Dual) -> Dual {
        Dual::new(self + rhs.val, rhs.deriv)
    }
}

impl Sub for Dual {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.val - rhs.val, self.deriv - rhs.deriv)
    }
}

impl Sub<f64> for Dual {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: f64) -> Self {
        Self::new(self.val - rhs, self.deriv)
    }
}

impl Sub<Dual> for f64 {
    type Output = Dual;
    #[inline]
    fn sub(self, rhs: Dual) -> Dual {
        Dual::new(self - rhs.val, -rhs.deriv)
    }
}

impl Mul for Dual {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        Self::new(
            self.val * rhs.val,
            self.deriv * rhs.val + self.val * rhs.deriv,
        )
    }
}

impl Mul<f64> for Dual {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: f64) -> Self {
        Self::new(self.val * rhs, self.deriv * rhs)
    }
}

impl Mul<Dual> for f64 {
    type Output = Dual;
    #[inline]
    fn mul(self, rhs: Dual) -> Dual {
        Dual::new(self * rhs.val, self * rhs.deriv)
    }
}

impl Div for Dual {
    type Output = Self;
    #[inline]
    fn div(self, rhs: Self) -> Self {
        Self::new(
            self.val / rhs.val,
            (self.deriv * rhs.val - self.val * rhs.deriv) / (rhs.val * rhs.val),
        )
    }
}

impl Div<f64> for Dual {
    type Output = Self;
    #[inline]
    fn div(self, rhs: f64) -> Self {
        Self::new(self.val / rhs, self.deriv / rhs)
    }
}

impl Div<Dual> for f64 {
    type Output = Dual;
    #[inline]
    fn div(self, rhs: Dual) -> Dual {
        Dual::new(self / rhs.val, -self * rhs.deriv / (rhs.val * rhs.val))
    }
}

impl AddAssign for Dual {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

impl AddAssign<f64> for Dual {
    #[inline]
    fn add_assign(&mut self, rhs: f64) {
        self.val += rhs;
    }
}

impl SubAssign for Dual {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        *self = *self - rhs;
    }
}

impl SubAssign<f64> for Dual {
    #[inline]
    fn sub_assign(&mut self, rhs: f64) {
        self.val -= rhs;
    }
}

impl MulAssign for Dual {
    #[inline]
    fn mul_assign(&mut self, rhs: Self) {
        *self = *self * rhs;
    }
}

impl MulAssign<f64> for Dual {
    #[inline]
    fn mul_assign(&mut self, rhs: f64) {
        *self = *self * rhs;
    }
}

impl DivAssign for Dual {
    #[inline]
    fn div_assign(&mut self, rhs: Self) {
        *self = *self / rhs;
    }
}

impl DivAssign<f64> for Dual {
    #[inline]
    fn div_assign(&mut self, rhs: f64) {
        *self = *self / rhs;
    }
}

/// Compute `(f(x), grad f(x))` using forward-mode dual numbers.
pub fn gradient_forward<F>(mut f: F, x: &[f64]) -> (f64, Vec<f64>)
where
    F: FnMut(&[Dual]) -> Dual,
{
    let n = x.len();
    if n == 0 {
        return (f(&[]).val, Vec::new());
    }
    let mut seed: Vec<Dual> = x.iter().map(|&v| Dual::constant(v)).collect();
    let mut grad = Vec::with_capacity(n);
    let mut val = 0.0;
    for i in 0..n {
        seed[i].deriv = 1.0;
        let out = f(&seed);
        if i == 0 {
            val = out.val;
        }
        grad.push(out.deriv);
        seed[i].deriv = 0.0;
    }
    (val, grad)
}

/// Compute `(F(x), J_F(x))` using forward-mode dual numbers (`J` is `m x n`).
pub fn jacobian_forward<F>(mut f: F, x: &[f64]) -> Result<(Vec<f64>, DMatrix), NumericsError>
where
    F: FnMut(&[Dual]) -> Vec<Dual>,
{
    let n = x.len();
    if n == 0 {
        let out = f(&[]);
        let m = out.len();
        return Ok((out.into_iter().map(|d| d.val).collect(), DMatrix::zeros(m, 0)));
    }
    let mut seed: Vec<Dual> = x.iter().map(|&v| Dual::constant(v)).collect();
    let mut vals = Vec::new();
    let mut jac = DMatrix::zeros(0, 0);
    let mut m = 0usize;

    for col in 0..n {
        seed[col].deriv = 1.0;
        let out = f(&seed);
        if col == 0 {
            m = out.len();
            vals = out.iter().map(|d| d.val).collect();
            jac = DMatrix::zeros(m, n);
        } else if out.len() != m {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{m}"),
                got: format!("{}", out.len()),
            });
        }
        for (row, d) in out.iter().enumerate() {
            jac[(row, col)] = d.deriv;
        }
        seed[col].deriv = 0.0;
    }
    Ok((vals, jac))
}

#[derive(Debug, Clone, Copy)]
struct TapeNode {
    parents: [(usize, f64); 2],
    arity: u8,
}

/// Wengert tape for reverse-mode automatic differentiation.
#[derive(Debug, Default)]
pub struct Tape {
    nodes: RefCell<Vec<TapeNode>>,
}

/// Reverse-mode differentiated variable tied to a [`Tape`].
#[derive(Clone, Copy)]
pub struct Var<'t> {
    tape: &'t Tape,
    id: usize,
    val: f64,
}

impl fmt::Debug for Var<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Var")
            .field("id", &self.id)
            .field("val", &self.val)
            .finish()
    }
}

/// Adjoint gradients returned by [`Tape::backward`].
#[derive(Debug, Clone)]
pub struct Gradients {
    adjoints: Vec<f64>,
}

impl Gradients {
    #[inline]
    pub fn wrt(&self, v: Var<'_>) -> f64 {
        self.adjoints[v.id]
    }

    #[inline]
    pub fn as_slice(&self) -> &[f64] {
        &self.adjoints
    }
}

impl Tape {
    pub fn new() -> Self {
        Self {
            nodes: RefCell::new(Vec::new()),
        }
    }

    pub fn var(&self, val: f64) -> Var<'_> {
        let mut nodes = self.nodes.borrow_mut();
        let id = nodes.len();
        nodes.push(TapeNode {
            parents: [(0, 0.0), (0, 0.0)],
            arity: 0,
        });
        Var {
            tape: self,
            id,
            val,
        }
    }

    pub fn constant(&self, val: f64) -> Var<'_> {
        self.var(val)
    }

    fn push_unary(&self, val: f64, p0: usize, w0: f64) -> Var<'_> {
        let mut nodes = self.nodes.borrow_mut();
        let id = nodes.len();
        nodes.push(TapeNode {
            parents: [(p0, w0), (0, 0.0)],
            arity: 1,
        });
        Var {
            tape: self,
            id,
            val,
        }
    }

    fn push_binary(&self, val: f64, p0: usize, w0: f64, p1: usize, w1: f64) -> Var<'_> {
        let mut nodes = self.nodes.borrow_mut();
        let id = nodes.len();
        nodes.push(TapeNode {
            parents: [(p0, w0), (p1, w1)],
            arity: 2,
        });
        Var {
            tape: self,
            id,
            val,
        }
    }

    /// Run reverse-mode accumulation starting from `output` (`d(output)/d(output) = 1.0`).
    pub fn backward(&self, output: Var<'_>) -> Gradients {
        assert!(
            core::ptr::eq(self, output.tape),
            "Var does not belong to this Tape"
        );
        let nodes = self.nodes.borrow();
        let mut adjoints = vec![0.0_f64; nodes.len()];
        adjoints[output.id] = 1.0;
        for i in (0..=output.id).rev() {
            let adj = adjoints[i];
            if adj == 0.0 {
                continue;
            }
            let node = nodes[i];
            if node.arity >= 1 {
                let (p0, w0) = node.parents[0];
                adjoints[p0] += adj * w0;
            }
            if node.arity >= 2 {
                let (p1, w1) = node.parents[1];
                adjoints[p1] += adj * w1;
            }
        }
        Gradients { adjoints }
    }
}

impl<'t> Var<'t> {
    #[inline]
    pub fn val(self) -> f64 {
        self.val
    }

    #[inline]
    pub fn id(self) -> usize {
        self.id
    }

    #[inline]
    fn assert_same_tape(self, rhs: Self) {
        assert!(
            core::ptr::eq(self.tape, rhs.tape),
            "cannot combine Vars from different Tapes"
        );
    }

    #[inline]
    pub fn sin(self) -> Self {
        self.tape
            .push_unary(self.val.sin(), self.id, self.val.cos())
    }

    #[inline]
    pub fn cos(self) -> Self {
        self.tape
            .push_unary(self.val.cos(), self.id, -self.val.sin())
    }

    #[inline]
    pub fn tan(self) -> Self {
        let c = self.val.cos();
        self.tape
            .push_unary(self.val.tan(), self.id, 1.0 / (c * c))
    }

    #[inline]
    pub fn exp(self) -> Self {
        let e = self.val.exp();
        self.tape.push_unary(e, self.id, e)
    }

    #[inline]
    pub fn ln(self) -> Self {
        self.tape.push_unary(self.val.ln(), self.id, 1.0 / self.val)
    }

    #[inline]
    pub fn sqrt(self) -> Self {
        let s = self.val.sqrt();
        self.tape.push_unary(s, self.id, 0.5 / s)
    }

    #[inline]
    pub fn powf(self, p: f64) -> Self {
        let w = if p == 0.0 {
            0.0
        } else {
            p * self.val.powf(p - 1.0)
        };
        self.tape.push_unary(self.val.powf(p), self.id, w)
    }

    #[inline]
    pub fn pow_var(self, exp: Self) -> Self {
        self.assert_same_tape(exp);
        let v = self.val.powf(exp.val);
        let w0 = if exp.val == 0.0 {
            0.0
        } else {
            exp.val * self.val.powf(exp.val - 1.0)
        };
        let w1 = v * self.val.ln();
        self.tape.push_binary(v, self.id, w0, exp.id, w1)
    }

    #[inline]
    pub fn abs(self) -> Self {
        let s = if self.val >= 0.0 { 1.0 } else { -1.0 };
        self.tape.push_unary(self.val.abs(), self.id, s)
    }

    #[inline]
    pub fn tanh(self) -> Self {
        let t = self.val.tanh();
        self.tape.push_unary(t, self.id, 1.0 - t * t)
    }

    #[inline]
    pub fn recip(self) -> Self {
        self.tape
            .push_unary(1.0 / self.val, self.id, -1.0 / (self.val * self.val))
    }
}

impl<'t> Neg for Var<'t> {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        self.tape.push_unary(-self.val, self.id, -1.0)
    }
}

impl<'t> Add for Var<'t> {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        self.assert_same_tape(rhs);
        self.tape
            .push_binary(self.val + rhs.val, self.id, 1.0, rhs.id, 1.0)
    }
}

impl<'t> Add<f64> for Var<'t> {
    type Output = Self;
    #[inline]
    fn add(self, rhs: f64) -> Self {
        self.tape.push_unary(self.val + rhs, self.id, 1.0)
    }
}

impl<'t> Add<Var<'t>> for f64 {
    type Output = Var<'t>;
    #[inline]
    fn add(self, rhs: Var<'t>) -> Var<'t> {
        rhs.tape.push_unary(self + rhs.val, rhs.id, 1.0)
    }
}

impl<'t> Sub for Var<'t> {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        self.assert_same_tape(rhs);
        self.tape
            .push_binary(self.val - rhs.val, self.id, 1.0, rhs.id, -1.0)
    }
}

impl<'t> Sub<f64> for Var<'t> {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: f64) -> Self {
        self.tape.push_unary(self.val - rhs, self.id, 1.0)
    }
}

impl<'t> Sub<Var<'t>> for f64 {
    type Output = Var<'t>;
    #[inline]
    fn sub(self, rhs: Var<'t>) -> Var<'t> {
        rhs.tape.push_unary(self - rhs.val, rhs.id, -1.0)
    }
}

impl<'t> Mul for Var<'t> {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: Self) -> Self {
        self.assert_same_tape(rhs);
        self.tape
            .push_binary(self.val * rhs.val, self.id, rhs.val, rhs.id, self.val)
    }
}

impl<'t> Mul<f64> for Var<'t> {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: f64) -> Self {
        self.tape.push_unary(self.val * rhs, self.id, rhs)
    }
}

impl<'t> Mul<Var<'t>> for f64 {
    type Output = Var<'t>;
    #[inline]
    fn mul(self, rhs: Var<'t>) -> Var<'t> {
        rhs.tape.push_unary(self * rhs.val, rhs.id, self)
    }
}

impl<'t> Div for Var<'t> {
    type Output = Self;
    #[inline]
    fn div(self, rhs: Self) -> Self {
        self.assert_same_tape(rhs);
        self.tape.push_binary(
            self.val / rhs.val,
            self.id,
            1.0 / rhs.val,
            rhs.id,
            -self.val / (rhs.val * rhs.val),
        )
    }
}

impl<'t> Div<f64> for Var<'t> {
    type Output = Self;
    #[inline]
    fn div(self, rhs: f64) -> Self {
        self.tape.push_unary(self.val / rhs, self.id, 1.0 / rhs)
    }
}

impl<'t> Div<Var<'t>> for f64 {
    type Output = Var<'t>;
    #[inline]
    fn div(self, rhs: Var<'t>) -> Var<'t> {
        rhs.tape
            .push_unary(self / rhs.val, rhs.id, -self / (rhs.val * rhs.val))
    }
}

/// Compute `(f(x), grad f(x))` using reverse-mode automatic differentiation.
pub fn gradient_reverse<F>(mut f: F, x: &[f64]) -> (f64, Vec<f64>)
where
    F: for<'a, 't> FnMut(&'a [Var<'t>]) -> Var<'t>,
{
    let tape = Tape::new();
    let vars: Vec<Var<'_>> = x.iter().map(|&v| tape.var(v)).collect();
    let out = f(&vars);
    let grads = tape.backward(out);
    let g = vars.iter().map(|&v| grads.wrt(v)).collect();
    (out.val(), g)
}

/// Compute `(F(x), J_F(x))` using reverse-mode automatic differentiation (`J` is `m x n`).
pub fn jacobian_reverse<F>(mut f: F, x: &[f64]) -> Result<(Vec<f64>, DMatrix), NumericsError>
where
    F: for<'a, 't> FnMut(&'a [Var<'t>]) -> Vec<Var<'t>>,
{
    let tape = Tape::new();
    let vars: Vec<Var<'_>> = x.iter().map(|&v| tape.var(v)).collect();
    let out = f(&vars);
    let m = out.len();
    let n = x.len();
    let vals: Vec<f64> = out.iter().map(|v| v.val()).collect();
    let mut jac = DMatrix::zeros(m, n);
    for (row, &o) in out.iter().enumerate() {
        let grads = tape.backward(o);
        for (col, &v) in vars.iter().enumerate() {
            jac[(row, col)] = grads.wrt(v);
        }
    }
    Ok((vals, jac))
}
