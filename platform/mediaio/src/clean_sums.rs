//! The sums of the net that cleans pictures, see `clean_net.rs`: maps of numbers, and steps from one map to the next.
//!
//! Sums over three by three pixels are counted out as in Lavin and Gray 2016, "Fast Algorithms for
//! Convolutional Neural Networks", after Winograd: four pixels at once out of sixteen, with sixteen products
//! for each pair of numbers instead of thirty-six. Every number is made of the same steps in the same order on
//! every processor and by any number of threads.

use std::cell::RefCell;

use threads::Pool;

/// Outputs of a step are counted out in blocks of so many, for so many sums at once.
const BLOCK: usize = 16;
const AT_ONCE: usize = 6;
/// So many squares of four pixels beside each other are worked on together: what they need stays close
/// to the processor.
const SQUARES: usize = 24;

type Block = [f32; BLOCK];

/// The threads that do the work, and memory of maps that are no longer needed: memory asked for anew costs
/// more time than some steps do.
pub(crate) struct Bench<'a> {
    pub pool: &'a Pool,
    free: RefCell<Vec<Vec<f32>>>,
}

impl<'a> Bench<'a> {
    pub fn new(pool: &'a Pool) -> Self {
        Self {
            pool,
            free: RefCell::default(),
        }
    }
    /// At least `length` numbers of any value.
    fn take(&self, length: usize) -> Vec<f32> {
        let mut free = self.free.borrow_mut();
        let fits = (0..free.len())
            .filter(|&i| free[i].len() >= length)
            .min_by_key(|&i| free[i].len());
        match fits {
            Some(i) => free.swap_remove(i),
            None => vec![0.0; length],
        }
    }
    pub fn give(&self, map: Map) {
        self.free.borrow_mut().push(map.all);
    }
}

/// `wide` by `high` pixels of `deep` numbers each, with one empty pixel around them.
pub(crate) struct Map {
    pub wide: usize,
    pub high: usize,
    pub deep: usize,
    all: Vec<f32>,
}

impl Map {
    fn row_length(&self) -> usize {
        (self.wide + 2) * self.deep
    }
    /// Makes a map row by row on all threads.
    pub fn new(
        size: (usize, usize),
        deep: usize,
        bench: &Bench<'_>,
        fill: impl Fn(usize, &mut [f32]) + Sync,
    ) -> Self {
        Self::in_strips(size, deep, 1, bench, |y, rows| {
            for row in rows {
                fill(y, row);
            }
        })
    }
    /// The same with `each` rows at once, or what is left of them at the end.
    fn in_strips(
        size: (usize, usize),
        deep: usize,
        each: usize,
        bench: &Bench<'_>,
        fill: impl Fn(usize, &mut [&mut [f32]]) + Sync,
    ) -> Self {
        let (wide, high) = size;
        let length = (wide + 2) * deep;
        let mut all = bench.take(length * (high + 2));
        all[..length].fill(0.0);
        all[length * (high + 1)..length * (high + 2)].fill(0.0);
        let strips: Vec<(usize, &mut [f32])> = all[length..length * (high + 1)]
            .chunks_mut(length * each)
            .enumerate()
            .collect();
        bench.pool.map(strips, |(strip, rows)| {
            let mut rows: Vec<&mut [f32]> = rows
                .chunks_exact_mut(length)
                .map(|row| {
                    row[..deep].fill(0.0);
                    row[length - deep..].fill(0.0);
                    &mut row[deep..length - deep]
                })
                .collect();
            fill(strip * each, &mut rows);
        });
        Self {
            wide,
            high,
            deep,
            all,
        }
    }
    /// Without the empty pixels.
    pub fn row(&self, y: usize) -> &[f32] {
        let from = (y + 1) * self.row_length() + self.deep;
        &self.all[from..from + self.wide * self.deep]
    }
    pub fn at(&self, x: usize, y: usize) -> &[f32] {
        &self.row(y)[x * self.deep..][..self.deep]
    }
}

/// One step of the net: each number of a pixel is a sum over those of the pixels around it.
pub struct Layer {
    /// How many numbers a pixel has before and after it.
    pub from: usize,
    pub to: usize,
    /// 1 or 3 pixels in each direction. After a step with 3, what is below zero is zero.
    pub side: usize,
    /// For each block of outputs: for each row, pixel and input, the weights of the block.
    weights: Vec<Block>,
    more: Vec<Block>,
    /// With 3 pixels: for each block of outputs, each of the sixteen products and each input, its weights.
    quick: Vec<Block>,
}

impl Layer {
    /// Takes its numbers in the order in which PyTorch writes them.
    pub(crate) fn read(
        numbers: &mut impl Iterator<Item = f32>,
        from: usize,
        to: usize,
        side: usize,
    ) -> Option<Self> {
        let each = side * side * from;
        let blocks = to.div_ceil(BLOCK);
        let mut weights = vec![[0.0; BLOCK]; blocks * each];
        for o in 0..to {
            for i in 0..from {
                for place in 0..side * side {
                    weights[o / BLOCK * each + place * from + i][o % BLOCK] = numbers.next()?;
                }
            }
        }
        let mut more = vec![[0.0; BLOCK]; blocks];
        for o in 0..to {
            more[o / BLOCK][o % BLOCK] = numbers.next()?;
        }
        let mut layer = Self {
            from,
            to,
            side,
            weights,
            more,
            quick: Vec::new(),
        };
        if side == 3 {
            layer.quick = layer.quick_weights();
        }
        Some(layer)
    }

    fn quick_weights(&self) -> Vec<Block> {
        let four = |a: f32, b: f32, c: f32| [a, 0.5 * (a + b + c), 0.5 * (a - b + c), c];
        let mut quick = vec![[0.0; BLOCK]; self.more.len() * 16 * self.from];
        for o in 0..self.more.len() * BLOCK {
            for i in 0..self.from {
                let at = |row: usize, column: usize| self.weight(o, 3 * row + column, i);
                let columns: [[f32; 4]; 3] =
                    std::array::from_fn(|c| four(at(0, c), at(1, c), at(2, c)));
                for row in 0..4 {
                    let all = four(columns[0][row], columns[1][row], columns[2][row]);
                    for (column, v) in all.into_iter().enumerate() {
                        let place = o / BLOCK * 16 + 4 * row + column;
                        quick[place * self.from + i][o % BLOCK] = v;
                    }
                }
            }
        }
        quick
    }

    /// How much of the number `from` of the pixel at `place`, counted row by row, goes into `to`.
    #[must_use]
    pub fn weight(&self, to: usize, place: usize, from: usize) -> f32 {
        let each = self.side * self.side * self.from;
        self.weights[to / BLOCK * each + place * self.from + from][to % BLOCK]
    }

    /// What is added to the sum for `to`.
    #[must_use]
    pub fn more(&self, to: usize) -> f32 {
        self.more[to / BLOCK][to % BLOCK]
    }

    pub(crate) fn run(&self, x: &Map, bench: &Bench<'_>) -> Map {
        assert_eq!(x.deep, self.from);
        let rows = if self.side == 3 { 2 } else { 1 };
        Map::in_strips((x.wide, x.high), self.to, rows, bench, |y, out| {
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                #[target_feature(enable = "avx2")]
                fn wide(layer: &Layer, x: &Map, y: usize, out: &mut [&mut [f32]]) {
                    layer.strip(x, y, out);
                }
                // SAFETY: this processor has what the function needs, as was just asked.
                return unsafe { wide(self, x, y, out) };
            }
            self.strip(x, y, out);
        })
    }

    #[inline(always)]
    fn strip(&self, x: &Map, y: usize, out: &mut [&mut [f32]]) {
        if self.side == 3 {
            self.around(x, y, out);
        } else {
            self.alone(x.row(y), out[0]);
        }
    }

    /// Sums over the numbers of one pixel, for a row of pixels.
    #[inline(always)]
    fn alone(&self, x: &[f32], out: &mut [f32]) {
        let many = x.len() / self.from;
        let mut some = [[0.0; BLOCK]; AT_ONCE];
        for from in (0..many).step_by(AT_ONCE) {
            let some = &mut some[..AT_ONCE.min(many - from)];
            for (b, more) in self.more.iter().enumerate() {
                let weights = &self.weights[b * self.from..][..self.from];
                sums(&x[from * self.from..], weights, more, some);
                let count = BLOCK.min(self.to - b * BLOCK);
                for (p, sum) in some.iter().enumerate() {
                    out[(from + p) * self.to + b * BLOCK..][..count].copy_from_slice(&sum[..count]);
                }
            }
        }
    }

    /// Sums over nine pixels, for the rows `y` and `y + 1`.
    #[inline(always)]
    fn around(&self, x: &Map, y: usize, out: &mut [&mut [f32]]) {
        let (deep, length) = (self.from, x.row_length());
        // The last two may lie outside, where nothing is.
        let nothing = vec![0.0; length + 2 * deep];
        let rows: [&[f32]; 4] = std::array::from_fn(|k| {
            x.all[..length * (x.high + 2)]
                .chunks_exact(length)
                .nth(y + k)
        })
        .map(|row| row.unwrap_or(&nothing[..length]));
        let mut down = [(); 4].map(|()| vec![0.0; (2 * SQUARES + 2) * deep]);
        // For each of the sixteen products: the inputs of all squares, and the sums.
        let mut inputs = vec![0.0; 16 * SQUARES * deep];
        let mut products = [[[0.0; BLOCK]; SQUARES]; 16];
        let many = x.wide.div_ceil(2);
        for from in (0..many).step_by(SQUARES) {
            let now = SQUARES.min(many - from);
            // The last pixel may lie outside as well.
            let begin = 2 * from * deep;
            let long = ((2 * now + 2) * deep).min(length - begin);
            {
                let [a, b, c, d] = rows.map(|row| &row[begin..begin + long]);
                let [e, f, g, h] = &mut down;
                for v in [&mut *e, &mut *f, &mut *g, &mut *h] {
                    v[long..].fill(0.0);
                }
                let (e, f, g, h) = (
                    &mut e[..long],
                    &mut f[..long],
                    &mut g[..long],
                    &mut h[..long],
                );
                for i in 0..long {
                    e[i] = a[i] - c[i];
                    f[i] = b[i] + c[i];
                    g[i] = c[i] - b[i];
                    h[i] = d[i] - b[i];
                }
            }
            for (down, to) in down.iter().zip(inputs.chunks_exact_mut(4 * SQUARES * deep)) {
                let (e, to) = to.split_at_mut(SQUARES * deep);
                let (f, to) = to.split_at_mut(SQUARES * deep);
                let (g, h) = to.split_at_mut(SQUARES * deep);
                for square in 0..now {
                    let at = square * deep;
                    let [a, b, c, d] =
                        std::array::from_fn(|k| &down[(2 * square + k) * deep..][..deep]);
                    let (e, f, g, h) = (
                        &mut e[at..at + deep],
                        &mut f[at..at + deep],
                        &mut g[at..at + deep],
                        &mut h[at..at + deep],
                    );
                    for i in 0..deep {
                        e[i] = a[i] - c[i];
                        f[i] = b[i] + c[i];
                        g[i] = c[i] - b[i];
                        h[i] = d[i] - b[i];
                    }
                }
            }
            for (block, more) in self.more.iter().enumerate() {
                for (place, product) in products.iter_mut().enumerate() {
                    let weights = &self.quick[(16 * block + place) * deep..][..deep];
                    let inputs = &inputs[place * SQUARES * deep..][..now * deep];
                    for (inputs, sum) in inputs
                        .chunks(AT_ONCE * deep)
                        .zip(product.chunks_mut(AT_ONCE))
                    {
                        let count = inputs.len() / deep;
                        sums(inputs, weights, &[0.0; BLOCK], &mut sum[..count]);
                    }
                }
                for square in 0..now {
                    let sixteen = products.each_ref().map(|product| &product[square]);
                    let of = |row: usize, column: usize| sixteen[4 * row + column];
                    let mut two = [[[0.0; BLOCK]; 4]; 2];
                    for column in 0..4 {
                        let (a, b, c, d) =
                            (of(0, column), of(1, column), of(2, column), of(3, column));
                        for i in 0..BLOCK {
                            two[0][column][i] = a[i] + b[i] + c[i];
                            two[1][column][i] = b[i] - c[i] + d[i];
                        }
                    }
                    for (row, [a, b, c, d]) in out.iter_mut().zip(&two) {
                        let mut both = [[0.0; BLOCK]; 2];
                        for i in 0..BLOCK {
                            both[0][i] = (more[i] + a[i] + b[i] + c[i]).max(0.0);
                            both[1][i] = (more[i] + b[i] - c[i] + d[i]).max(0.0);
                        }
                        let pixels = row.chunks_exact_mut(self.to).skip(2 * (from + square));
                        for (pixel, sum) in pixels.zip(&both) {
                            let to = &mut pixel[block * BLOCK..];
                            let count = BLOCK.min(to.len());
                            to[..count].copy_from_slice(&sum[..count]);
                        }
                    }
                }
            }
        }
    }
}

/// One block of outputs for each of `sums`: the inputs of one lie behind those of the one before.
#[inline(always)]
fn sums(inputs: &[f32], weights: &[Block], more: &Block, sums: &mut [Block]) {
    #[inline(always)]
    fn some<const N: usize>(inputs: &[f32], weights: &[Block], more: &Block) -> [Block; N] {
        let deep = weights.len();
        let mut sums = [*more; N];
        let inputs: [&[f32]; N] = std::array::from_fn(|p| &inputs[p * deep..][..deep]);
        for (k, weights) in weights.iter().enumerate() {
            for (sum, input) in sums.iter_mut().zip(&inputs) {
                let v = input[k];
                for (s, w) in sum.iter_mut().zip(weights) {
                    *s += v * w;
                }
            }
        }
        sums
    }
    if sums.len() == AT_ONCE {
        sums.copy_from_slice(&some::<AT_ONCE>(inputs, weights, more));
    } else {
        for (p, sum) in sums.iter_mut().enumerate() {
            [*sum] = some::<1>(&inputs[p * weights.len()..], weights, more);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against the sums as they are written down, for maps of all kinds of sides.
    #[test]
    fn quick_sums_are_the_plain_ones() {
        let mut seed = 1_u32;
        let mut any = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / 16_777_216.0 - 0.5
        };
        for (wide, high, from, to) in [(1, 1, 3, 5), (2, 3, 7, 16), (51, 6, 5, 40), (97, 9, 20, 32)]
        {
            let numbers: Vec<f32> = (0..(9 * from + 1) * to).map(|_| any()).collect();
            let layer = Layer::read(&mut numbers.iter().copied(), from, to, 3).expect("enough");
            let pixels: Vec<f32> = (0..wide * high * from).map(|_| any()).collect();
            let pool = Pool::new(3);
            let bench = Bench::new(&pool);
            let map = Map::new((wide, high), from, &bench, |y, row| {
                row.copy_from_slice(&pixels[y * wide * from..][..wide * from]);
            });
            let answer = layer.run(&map, &bench);
            for (x, y) in (0..high).flat_map(|y| (0..wide).map(move |x| (x, y))) {
                for o in 0..to {
                    let mut sum = f64::from(layer.more(o));
                    for place in 0..9 {
                        let (i, j) = (x + place % 3, y + place / 3);
                        if (1..=wide).contains(&i) && (1..=high).contains(&j) {
                            let pixel = map.at(i - 1, j - 1);
                            sum += (0..from)
                                .map(|k| f64::from(layer.weight(o, place, k)) * f64::from(pixel[k]))
                                .sum::<f64>();
                        }
                    }
                    let far = f64::from(answer.at(x, y)[o]) - sum.max(0.0);
                    assert!(far.abs() < 1e-5, "{wide}x{high} at {x} {y}, {o}: {far}");
                }
            }
        }
    }
}
