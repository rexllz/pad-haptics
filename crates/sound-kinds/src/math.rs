//! The arithmetic of the model: tables multiplied, and the few curves it needs.
//!
//! Nearly all the time of a look goes into multiplying tables, so that is written for the
//! widest registers the processor has, found when the program runs. Every width computes the
//! same sums in the same order of terms, with a difference only in rounding.

/// Columns of a table that are kept side by side in memory for [`Table`].
pub const BLOCK: usize = 64;

/// A table of a layer as it is multiplied: for every `BLOCK` columns all rows together, so
/// that one pass over a block reads memory in one line.
pub struct Table {
    pub inputs: usize,
    pub outputs: usize,
    blocks: Vec<f32>,
    /// What every row of a result starts from.
    pub start: Vec<f32>,
}

impl Table {
    /// From the table as a model file holds it, a row for every output.
    pub fn new(by_output: &[f32], inputs: usize, outputs: usize, start: Vec<f32>) -> Table {
        assert_eq!(by_output.len(), inputs * outputs);
        assert_eq!(start.len(), outputs);
        let count = outputs.div_ceil(BLOCK);
        let mut blocks = vec![0.0; count * inputs * BLOCK];
        for output in 0..outputs {
            for input in 0..inputs {
                blocks[(output / BLOCK * inputs + input) * BLOCK + output % BLOCK] =
                    by_output[output * inputs + input];
            }
        }
        Table { inputs, outputs, blocks, start }
    }

    /// `rows` rows of `inputs` numbers in, `rows` rows of `outputs` numbers out.
    pub fn apply(&self, from: &[f32], rows: usize, to: &mut [f32]) {
        assert!(from.len() >= rows * self.inputs && to.len() >= rows * self.outputs);
        for (block, table) in self.blocks.chunks_exact(self.inputs * BLOCK).enumerate() {
            let first = block * BLOCK;
            let columns = BLOCK.min(self.outputs - first);
            // SAFETY: `from` holds `rows` rows of `inputs`, `table` holds `inputs` rows of
            // `BLOCK` of which `columns` are used, the start holds `columns` from `first`,
            // and `to` holds `rows` rows of `outputs`, each written from `first` on for
            // `columns`, as was checked above.
            unsafe {
                multiply(
                    (from.as_ptr(), self.inputs),
                    rows,
                    self.inputs,
                    (table.as_ptr(), BLOCK),
                    columns,
                    self.start[first..].as_ptr(),
                    (to.as_mut_ptr().add(first), self.outputs),
                );
            }
        }
    }
}

/// `rows` rows of `inputs` numbers times a table of `inputs` rows of `columns` numbers.
pub fn times(from: &[f32], rows: usize, inputs: usize, table: &[f32], columns: usize, to: &mut [f32]) {
    assert!(from.len() >= rows * inputs && table.len() >= inputs * columns && to.len() >= rows * columns);
    // SAFETY: all three hold what is read and written, as was checked above.
    unsafe {
        multiply(
            (from.as_ptr(), inputs),
            rows,
            inputs,
            (table.as_ptr(), columns),
            columns,
            std::ptr::null(),
            (to.as_mut_ptr(), columns),
        );
    }
}

/// A place in memory and how far its rows are apart.
type Rows = (*const f32, usize);

/// The widest way this processor has.
///
/// # Safety
/// `from` holds `rows` rows of `inputs`, `table` holds `inputs` rows of `columns`, `start` is
/// null or holds `columns`, and `to` can take `rows` rows of `columns`.
unsafe fn multiply(
    from: Rows,
    rows: usize,
    inputs: usize,
    table: Rows,
    columns: usize,
    start: *const f32,
    to: (*mut f32, usize),
) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx512f") {
            // SAFETY: the processor has it, and the rest is the caller's promise.
            return unsafe { wide::all(from, rows, inputs, table, columns, start, to) };
        }
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            // SAFETY: as above.
            return unsafe { half::all(from, rows, inputs, table, columns, start, to) };
        }
    }
    // SAFETY: the caller's promise.
    unsafe { plain(from, rows, inputs, table, 0..columns, start, to) }
}

/// One number at a time, which a compiler still makes several of where it can.
///
/// # Safety
/// As [`multiply`], for the columns in `which`.
unsafe fn plain(
    from: Rows,
    rows: usize,
    inputs: usize,
    table: Rows,
    which: std::ops::Range<usize>,
    start: *const f32,
    to: (*mut f32, usize),
) {
    for row in 0..rows {
        // SAFETY: each lies inside what the caller promised.
        unsafe {
            let out = std::slice::from_raw_parts_mut(to.0.add(row * to.1 + which.start), which.len());
            if start.is_null() {
                out.fill(0.0);
            } else {
                out.copy_from_slice(std::slice::from_raw_parts(start.add(which.start), which.len()));
            }
            for input in 0..inputs {
                let x = *from.0.add(row * from.1 + input);
                let line =
                    std::slice::from_raw_parts(table.0.add(input * table.1 + which.start), which.len());
                for (out, t) in out.iter_mut().zip(line) {
                    *out += x * t;
                }
            }
        }
    }
}

/// The same for registers of `$lanes` numbers: `$rows` rows at a time for `$vectors`
/// registers of columns, which together with the registers of the table is what fits.
#[cfg(target_arch = "x86_64")]
macro_rules! registers {
    ($name:ident, $feature:literal, $lanes:literal, $rows:literal, [$($fewer:literal),*], $vectors:literal,
     $zero:ident, $load:ident, $store:ident, $same:ident, $add:ident) => {
        mod $name {
            use super::Rows;
            use std::arch::x86_64::*;

            /// # Safety
            /// As `multiply`, on a processor with this feature.
            #[target_feature(enable = $feature)]
            pub unsafe fn all(
                from: Rows,
                rows: usize,
                inputs: usize,
                table: Rows,
                columns: usize,
                start: *const f32,
                to: (*mut f32, usize),
            ) {
                let mut column = 0;
                for vectors in [$vectors, 1] {
                    while column + vectors * $lanes <= columns {
                        let mut row = 0;
                        // SAFETY: the rows and columns named lie inside the caller's promise.
                        unsafe {
                            some::<$rows>(vectors == 1, from, &mut row, rows, inputs, table, column, start, to);
                            $(some::<$fewer>(vectors == 1, from, &mut row, rows, inputs, table, column, start, to);)*
                        }
                        column += vectors * $lanes;
                    }
                }
                if column < columns {
                    // SAFETY: the caller's promise.
                    unsafe { super::plain(from, rows, inputs, table, column..columns, start, to) }
                }
            }

            /// As many groups of `R` rows as are left from `row` on.
            #[target_feature(enable = $feature)]
            #[inline]
            #[allow(clippy::too_many_arguments)]
            unsafe fn some<const R: usize>(
                narrow: bool,
                from: Rows,
                row: &mut usize,
                rows: usize,
                inputs: usize,
                table: Rows,
                column: usize,
                start: *const f32,
                to: (*mut f32, usize),
            ) {
                while *row + R <= rows {
                    // SAFETY: the caller of `all` promised all of these places.
                    unsafe {
                        if narrow {
                            block::<R, 1>(from, *row, inputs, table, column, start, to);
                        } else {
                            block::<R, $vectors>(from, *row, inputs, table, column, start, to);
                        }
                    }
                    *row += R;
                }
            }

            /// `R` rows from `row` for `V` registers of columns from `column`, all sums kept
            /// in registers until they are done.
            #[target_feature(enable = $feature)]
            #[inline]
            unsafe fn block<const R: usize, const V: usize>(
                from: Rows,
                row: usize,
                inputs: usize,
                table: Rows,
                column: usize,
                start: *const f32,
                to: (*mut f32, usize),
            ) {
                // SAFETY: the caller of `all` promised all of these places.
                unsafe {
                    let mut sums = [[$zero(); V]; R];
                    if !start.is_null() {
                        for v in 0..V {
                            let first = $load(start.add(column + v * $lanes));
                            for sums in &mut sums {
                                sums[v] = first;
                            }
                        }
                    }
                    let first = from.0.add(row * from.1);
                    for input in 0..inputs {
                        let line = table.0.add(input * table.1 + column);
                        let mut t = [$zero(); V];
                        for v in 0..V {
                            t[v] = $load(line.add(v * $lanes));
                        }
                        for r in 0..R {
                            let x = $same(*first.add(r * from.1 + input));
                            for v in 0..V {
                                sums[r][v] = $add(x, t[v], sums[r][v]);
                            }
                        }
                    }
                    for r in 0..R {
                        let out = to.0.add((row + r) * to.1 + column);
                        for v in 0..V {
                            $store(out.add(v * $lanes), sums[r][v]);
                        }
                    }
                }
            }
        }
    };
}

#[cfg(target_arch = "x86_64")]
registers!(
    wide,
    "avx512f",
    16,
    6,
    [4, 2, 1],
    4,
    _mm512_setzero_ps,
    _mm512_loadu_ps,
    _mm512_storeu_ps,
    _mm512_set1_ps,
    _mm512_fmadd_ps
);
#[cfg(target_arch = "x86_64")]
registers!(
    half,
    "avx2,fma",
    8,
    2,
    [1],
    4,
    _mm256_setzero_ps,
    _mm256_loadu_ps,
    _mm256_storeu_ps,
    _mm256_set1_ps,
    _mm256_fmadd_ps
);

/// e to the power of `x`, to about one part in ten million. Written out so that a compiler
/// can do several at once, which it cannot with the one of the system.
#[inline(always)]
fn exp(x: f32) -> f32 {
    let x = x.clamp(-87.0, 88.0);
    // The nearest whole number, by adding and taking away a number that has no room for
    // fractions.
    const ROOM: f32 = 12_582_912.0;
    let whole = (x * std::f32::consts::LOG2_E + ROOM) - ROOM;
    let r = (x - whole * 0.693_145_75) - whole * 1.428_606_8e-6;
    let curve = 1.0
        + r * (1.0 + r * (0.5 + r * (1.0 / 6.0 + r * (1.0 / 24.0 + r * (1.0 / 120.0 + r * (1.0 / 720.0))))));
    curve * f32::from_bits(((whole as i32 + 127) as u32) << 23)
}

/// The natural logarithm of a number that is not tiny, to about one part in a hundred
/// million, written out for the same reason.
#[inline(always)]
pub(crate) fn ln(x: f32) -> f32 {
    let bits = x.to_bits();
    // The number as a power of two times something between 0.75 and 1.5.
    let part = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000);
    let large = part > 1.5;
    let part = if large { part * 0.5 } else { part };
    let power = ((bits >> 23) as i32 - 127 + i32::from(large)) as f32;
    let s = (part - 1.0) / (part + 1.0);
    let s2 = s * s;
    2.0 * s * (1.0 + s2 * (1.0 / 3.0 + s2 * (1.0 / 5.0 + s2 * (1.0 / 7.0 + s2 * (1.0 / 9.0)))))
        + power * std::f32::consts::LN_2
}

/// The curve every hidden number of the model goes through: `x` times the share of a bell
/// curve that lies below `x`.
#[inline(always)]
fn soft(x: f32) -> f32 {
    // The error function after Abramowitz and Stegun, 7.1.26.
    let z = x.abs() * std::f32::consts::FRAC_1_SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let curve =
        t * (0.254_829_6 + t * (-0.284_496_74 + t * (1.421_413_7 + t * (-1.453_152 + t * 1.061_405_4))));
    let erf = (1.0 - curve * exp(-z * z)).copysign(x);
    0.5 * x * (1.0 + erf)
}

/// Numbers that are summed side by side, which is what lets a compiler use wide registers
/// for a sum: it may not change the order of a sum by itself.
const LANES: usize = 16;

#[inline(always)]
fn sum(numbers: impl Iterator<Item = f32> + Clone) -> f32 {
    let mut lanes = [0.0f32; LANES];
    let mut numbers = numbers.peekable();
    'all: loop {
        for lane in &mut lanes {
            match numbers.next() {
                Some(x) => *lane += x,
                None => break 'all,
            }
        }
    }
    lanes.iter().sum()
}

/// Every row of as many numbers as `scale` has to a mean of nothing and a spread of one,
/// then to the scale and shift given.
#[inline(always)]
fn even_all(from: &[f32], to: &mut [f32], scale: &[f32], shift: &[f32], least: f32) {
    let width = scale.len();
    for (from, to) in from.chunks_exact(width).zip(to.chunks_exact_mut(width)) {
        let mean = sum(from.iter().copied()) / width as f32;
        let spread = sum(from.iter().map(|x| (x - mean) * (x - mean))) / width as f32;
        let by = 1.0 / (spread + least).sqrt();
        for ((to, from), (scale, shift)) in to.iter_mut().zip(from).zip(scale.iter().zip(shift)) {
            *to = (from - mean) * by * scale + shift;
        }
    }
}

#[inline(always)]
fn soften_all(numbers: &mut [f32]) {
    numbers.iter_mut().for_each(|x| *x = soft(*x));
}

/// The first `columns` numbers of every row of `width` to shares that sum to one, the
/// larger the number the larger its share. The rest of a row is left as it is.
#[inline(always)]
fn shares_all(numbers: &mut [f32], width: usize, columns: usize) {
    for row in numbers.chunks_exact_mut(width) {
        let row = &mut row[..columns];
        let mut most = [f32::MIN; LANES];
        for some in row.chunks(LANES) {
            most.iter_mut().zip(some).for_each(|(most, x)| *most = most.max(*x));
        }
        let most = most.iter().copied().fold(f32::MIN, f32::max);
        row.iter_mut().for_each(|x| *x = exp(*x - most));
        let by = 1.0 / sum(row.iter().copied());
        row.iter_mut().for_each(|x| *x *= by);
    }
}

/// A function over many numbers, built once for every width of register and chosen when the
/// program runs.
macro_rules! widest {
    ($(#[$doc:meta])* $name:ident($($arg:ident: $kind:ty),*) => $body:path) => {
        $(#[$doc])*
        pub fn $name($($arg: $kind),*) {
            #[cfg(target_arch = "x86_64")]
            {
                #[target_feature(enable = "avx512f")]
                fn wide($($arg: $kind),*) {
                    $body($($arg),*)
                }
                #[target_feature(enable = "avx2,fma")]
                fn half($($arg: $kind),*) {
                    $body($($arg),*)
                }
                if std::is_x86_feature_detected!("avx512f") {
                    // SAFETY: the processor has it.
                    return unsafe { wide($($arg),*) };
                }
                if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
                    // SAFETY: the processor has it.
                    return unsafe { half($($arg),*) };
                }
            }
            $body($($arg),*)
        }
    };
}

pub(crate) use widest;

widest!(
    /// [`soft`] for all of them.
    soften(numbers: &mut [f32]) => soften_all
);
widest!(
    /// The first `columns` numbers of every row of `width` to shares of one.
    shares(numbers: &mut [f32], width: usize, columns: usize) => shares_all
);
widest!(
    /// Every row of as many numbers as `scale` has, evened out and then scaled and shifted.
    even(from: &[f32], to: &mut [f32], scale: &[f32], shift: &[f32], least: f32) => even_all
);

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers that look random and are the same every time.
    pub(crate) fn numbers(count: usize, seed: u32) -> Vec<f32> {
        let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
        (0..count)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 8) as f32 / (1 << 23) as f32 - 1.0
            })
            .collect()
    }

    fn by_hand(
        from: &[f32],
        rows: usize,
        inputs: usize,
        at: impl Fn(usize, usize) -> f32,
        columns: usize,
    ) -> Vec<f32> {
        let mut out = vec![0.0; rows * columns];
        for row in 0..rows {
            for column in 0..columns {
                out[row * columns + column] = (0..inputs)
                    .map(|i| f64::from(from[row * inputs + i]) * f64::from(at(i, column)))
                    .sum::<f64>() as f32;
            }
        }
        out
    }

    #[test]
    fn tables_multiply_as_by_hand_for_every_shape() {
        // Shapes that fill whole blocks of rows and columns, and ones that leave some over.
        for (rows, inputs, columns) in
            [(1, 1, 1), (6, 192, 64), (7, 5, 83), (13, 64, 24), (24, 24, 64), (5, 33, 200)]
        {
            let from = numbers(rows * inputs, 1);
            let table = numbers(inputs * columns, 2);
            let mut out = vec![9.0; rows * columns];
            times(&from, rows, inputs, &table, columns, &mut out);
            let expected = by_hand(&from, rows, inputs, |i, c| table[i * columns + c], columns);
            for (got, expected) in out.iter().zip(&expected) {
                assert!((got - expected).abs() < 1e-4, "{rows}x{inputs}x{columns}: {got} for {expected}");
            }
            // The way without wide registers gives the same.
            let mut slow = vec![9.0; rows * columns];
            // SAFETY: the three hold exactly these shapes.
            unsafe {
                plain(
                    (from.as_ptr(), inputs),
                    rows,
                    inputs,
                    (table.as_ptr(), columns),
                    0..columns,
                    std::ptr::null(),
                    (slow.as_mut_ptr(), columns),
                );
            }
            for (got, expected) in slow.iter().zip(&expected) {
                assert!((got - expected).abs() < 1e-4);
            }
            // And so does the way for the narrower registers, which a processor with the
            // wide ones would otherwise never take.
            #[cfg(target_arch = "x86_64")]
            if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
                let mut narrow = vec![9.0; rows * columns];
                // SAFETY: the processor has both, and the three hold exactly these shapes.
                unsafe {
                    half::all(
                        (from.as_ptr(), inputs),
                        rows,
                        inputs,
                        (table.as_ptr(), columns),
                        columns,
                        std::ptr::null(),
                        (narrow.as_mut_ptr(), columns),
                    );
                }
                for (got, expected) in narrow.iter().zip(&expected) {
                    assert!((got - expected).abs() < 1e-4, "{rows}x{inputs}x{columns}: {got} for {expected}");
                }
            }
        }
    }

    #[test]
    fn a_layer_is_its_table_and_its_start() {
        for (rows, inputs, outputs) in [(1, 192, 527), (7, 192, 576), (3, 10, 64), (9, 7, 65)] {
            let by_output = numbers(inputs * outputs, 3);
            let start = numbers(outputs, 4);
            let from = numbers(rows * inputs, 5);
            let table = Table::new(&by_output, inputs, outputs, start.clone());
            let mut out = vec![9.0; rows * outputs];
            table.apply(&from, rows, &mut out);
            let expected = by_hand(&from, rows, inputs, |i, o| by_output[o * inputs + i], outputs);
            for (n, (got, expected)) in out.iter().zip(&expected).enumerate() {
                assert!(
                    (got - (expected + start[n % outputs])).abs() < 1e-4,
                    "{rows}x{inputs}x{outputs} at {n}"
                );
            }
        }
    }

    #[test]
    fn the_curves_are_the_ones_of_the_system() {
        for n in -870..880 {
            let x = n as f32 / 10.0;
            let (got, expected) = (exp(x), x.exp());
            assert!((got - expected).abs() <= expected * 1e-6, "e^{x}: {got} for {expected}");
        }
        for n in 1..4000 {
            let x = 1e-10 * 1.013f32.powi(n);
            assert!((ln(x) - x.ln()).abs() < 2e-6, "ln {x}: {} for {}", ln(x), x.ln());
        }
        // Known values of the soft curve.
        for (x, expected) in [
            (0.0, 0.0),
            (1.0, 0.841_344_7),
            (-1.0, -0.158_655_3),
            (3.0, 2.995_950_4),
            (-6.0, 0.0),
            (10.0, 10.0),
        ] {
            let mut one = [x; 40];
            soften(&mut one);
            assert!(
                one.iter().all(|got| (got - expected).abs() < 2e-6),
                "soft({x}) = {} for {expected}",
                one[0]
            );
        }
    }

    #[test]
    fn rows_are_evened_out_one_by_one() {
        let from: Vec<f32> =
            numbers(3 * 50, 7).iter().enumerate().map(|(n, x)| x * 5.0 + (n / 50) as f32 * 100.0).collect();
        let (scale, shift) = (vec![2.0; 50], vec![-1.0; 50]);
        let mut to = vec![0.0; 150];
        even(&from, &mut to, &scale, &shift, 1e-6);
        for row in to.as_chunks::<50>().0 {
            let mean = row.iter().sum::<f32>() / 50.0;
            let spread = row.iter().map(|x| (x - mean) * (x - mean)).sum::<f32>() / 50.0;
            assert!((mean + 1.0).abs() < 1e-4 && (spread - 4.0).abs() < 1e-3, "mean {mean}, spread {spread}");
        }
    }

    #[test]
    fn shares_sum_to_one_and_keep_the_order() {
        let mut rows = numbers(7 * 33, 6).iter().map(|x| x * 20.0).collect::<Vec<_>>();
        let before = rows.clone();
        shares(&mut rows, 33, 33);
        for (row, before) in rows.as_chunks::<33>().0.iter().zip(before.as_chunks::<33>().0) {
            assert!((row.iter().sum::<f32>() - 1.0).abs() < 1e-5);
            assert!((sum(before.iter().copied()) - before.iter().sum::<f32>()).abs() < 1e-4);
            let sum: f32 = before.iter().map(|x| x.exp()).sum();
            for (share, x) in row.iter().zip(before) {
                assert!((share - x.exp() / sum).abs() < 1e-6);
            }
        }
        // A number far above the rest takes all, without anything that is not a number.
        let mut far = [1000.0, -1000.0, 0.0, 7.0];
        shares(&mut far, 4, 3);
        // What lies behind the columns of a row is not touched.
        assert_eq!(far[3], 7.0);
        assert!(far[0] == 1.0 && far[1] < 1e-30 && far[2] < 1e-30, "{far:?}");
    }
}
