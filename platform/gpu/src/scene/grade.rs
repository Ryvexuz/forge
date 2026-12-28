//! Colours of the finished picture: white balance, brighter and darker parts apart, and tables that say
//! which colour takes the place of which.
use super::describe::Grade;
use super::eyes::{self, DAYLIGHT};
use super::renderer::{extent, texture};
use crate::GpuContext;
use wgpu::util::{DeviceExt, TextureDataOrder};

/// Most colours along a side of a table. Colour programs write 17, 33 or 65.
const MOST_SIDE: usize = 65;
/// Along each side, for tables that bend each colour by itself.
const FINE: usize = 33;

/// For each colour that a screen shows the one to show instead of it.
///
/// Set with [`super::SceneRenderer::set_lookup`] and used by [`Grade::lookup`].
#[derive(Clone, Debug, PartialEq)]
pub struct Lookup {
    side: usize,
    /// Red goes on first, then green.
    colors: Vec<[f32; 3]>,
}

impl Lookup {
    /// A table with so many colours along each side, of all from black to white. Red goes on first, then
    /// green. All are as they are sent to a screen.
    pub fn new(side: usize, colors: Vec<[f32; 3]>) -> Result<Self, String> {
        if !(2..=MOST_SIDE).contains(&side) {
            return Err(format!(
                "a side has from 2 to {MOST_SIDE} colours, not {side}"
            ));
        }
        if colors.len() != side.pow(3) {
            let (needs, has) = (side.pow(3), colors.len());
            return Err(format!("a side of {side} needs {needs} colours, not {has}"));
        }
        if !colors.as_flattened().iter().all(|v| v.is_finite()) {
            return Err("a colour is not a number".to_owned());
        }
        Ok(Self { side, colors })
    }

    /// Reads a `.cube` file, as most programs for colour write them.
    pub fn from_cube(text: &str) -> Result<Self, String> {
        let (mut side, mut rows) = (None, Vec::new());
        let (mut low, mut high) = ([0.0_f32; 3], [1.0_f32; 3]);
        for (number, line) in (1..).zip(text.lines()) {
            let wrong = |what: &str| format!("line {number}: {what}");
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut words = line.split_whitespace();
            let first = words.next().unwrap_or_default();
            let numbers = |words: std::str::SplitWhitespace<'_>| -> Option<Vec<f32>> {
                words
                    .map(|w| w.parse().ok().filter(|v: &f32| v.is_finite()))
                    .collect()
            };
            let three = |words| numbers(words).and_then(|v| <[f32; 3]>::try_from(v).ok());
            match first {
                "TITLE" => {}
                "LUT_3D_SIZE" | "LUT_1D_SIZE" => {
                    let flat = first == "LUT_1D_SIZE";
                    let most = if flat { 65_536 } else { MOST_SIDE };
                    let count = words.next().and_then(|w| w.parse().ok());
                    let count = count.filter(|count| (2..=most).contains(count));
                    let count = count
                        .ok_or_else(|| wrong(&format!("a size from 2 to {most} belongs here")))?;
                    if side.replace((flat, count)).is_some() {
                        return Err(wrong(
                            "a second size; files with two tables are not supported",
                        ));
                    }
                }
                "DOMAIN_MIN" => {
                    low = three(words).ok_or_else(|| wrong("three numbers belong here"))?
                }
                "DOMAIN_MAX" => {
                    high = three(words).ok_or_else(|| wrong("three numbers belong here"))?
                }
                "LUT_3D_INPUT_RANGE" | "LUT_1D_INPUT_RANGE" => {
                    let both = numbers(words).and_then(|v| <[f32; 2]>::try_from(v).ok());
                    let [a, b] = both.ok_or_else(|| wrong("two numbers belong here"))?;
                    (low, high) = ([a; 3], [b; 3]);
                }
                _ => {
                    let row = three(line.split_whitespace());
                    rows.push(row.ok_or_else(|| wrong("a colour of three numbers belongs here"))?);
                    if rows.len() > MOST_SIDE.pow(3) {
                        return Err(wrong("more colours than any table has"));
                    }
                }
            }
        }
        let (flat, count) = side.ok_or("the file does not say how large its table is")?;
        let needs = if flat { count } else { count.pow(3) };
        if rows.len() != needs {
            return Err(format!(
                "the table needs {needs} colours and has {}",
                rows.len()
            ));
        }
        if (0..3).any(|k| high[k] <= low[k]) {
            return Err("the largest colour has to be above the smallest".to_owned());
        }
        if !flat && (low, high) == ([0.0; 3], [1.0; 3]) {
            return Self::new(count, rows);
        }
        // Anything else is asked for what it says about colours of a screen.
        let side = if flat { FINE } else { count };
        let part = |i: usize, k: usize| {
            ((i as f32 / (side - 1) as f32 - low[k]) / (high[k] - low[k])).clamp(0.0, 1.0)
        };
        let table = (!flat).then(|| Self {
            side: count,
            colors: rows.clone(),
        });
        let color = |r: usize, g: usize, b: usize| {
            let at = [part(r, 0), part(g, 1), part(b, 2)];
            match &table {
                Some(table) => table.at(at),
                None => std::array::from_fn(|k| {
                    let place = at[k] * (count - 1) as f32;
                    let i = (place as usize).min(count - 2);
                    let (a, b) = (rows[i][k], rows[i + 1][k]);
                    a + (b - a) * (place - i as f32)
                }),
            }
        };
        let mut colors = Vec::with_capacity(side.pow(3));
        for (b, g) in (0..side).flat_map(|b| (0..side).map(move |g| (b, g))) {
            colors.extend((0..side).map(|r| color(r, g, b)));
        }
        Self::new(side, colors)
    }

    /// Every colour as it is.
    pub(super) fn plain() -> Self {
        let colors = (0..8).map(|i| [i & 1, i >> 1 & 1, i >> 2].map(|v| v as f32));
        Self {
            side: 2,
            colors: colors.collect(),
        }
    }

    /// The colour in place of this one, between the four closest of the table, as in present.wgsl.
    #[must_use]
    pub fn at(&self, color: [f32; 3]) -> [f32; 3] {
        let last = self.side - 1;
        let place = color.map(|v| v.clamp(0.0, 1.0) * last as f32);
        let low = place.map(|v| (v as usize).min(last - 1));
        let part: [f32; 3] = std::array::from_fn(|k| place[k] - low[k] as f32);
        let mut order = [0, 1, 2];
        order.sort_by(|a, b| part[*b].total_cmp(&part[*a]));
        let mut at = low;
        let mut out = [0.0; 3];
        let mut left = 1.0;
        for step in 0..4 {
            let next = order.get(step).map_or(0.0, |k| part[*k]);
            let found = self.colors[(at[2] * self.side + at[1]) * self.side + at[0]];
            out = std::array::from_fn(|k| out[k] + found[k] * (left - next));
            left = next;
            if let Some(k) = order.get(step) {
                at[*k] += 1;
            }
        }
        out
    }

    pub(super) fn upload(&self, ctx: &GpuContext) -> wgpu::TextureView {
        let side = self.side as u32;
        let what = wgpu::TextureDescriptor {
            dimension: wgpu::TextureDimension::D3,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            ..texture(
                "lookup",
                extent(side, side, side),
                wgpu::TextureFormat::Rgba32Float,
                1,
            )
        };
        let texels: Vec<[f32; 4]> = self
            .colors
            .iter()
            .map(|[r, g, b]| [*r, *g, *b, 1.0])
            .collect();
        let made = ctx.device.create_texture_with_data(
            &ctx.queue,
            &what,
            TextureDataOrder::LayerMajor,
            bytemuck::cast_slice(&texels),
        );
        made.create_view(&Default::default())
    }
}

type Rows = [[f32; 3]; 3];

fn times(a: Rows, b: Rows) -> Rows {
    a.map(|row| std::array::from_fn(|k| (0..3).map(|i| row[i] * b[i][k]).sum()))
}

fn turned(m: Rows, v: [f32; 3]) -> [f32; 3] {
    m.map(|row| (0..3).map(|k| row[k] * v[k]).sum())
}

fn inverse(m: Rows) -> Rows {
    let part = |i: usize, k: usize| {
        let [a, b, c, d] = [(i + 1) % 3, (i + 2) % 3, (k + 1) % 3, (k + 2) % 3];
        m[a][c] * m[b][d] - m[a][d] * m[b][c]
    };
    let whole: f32 = (0..3).map(|k| m[0][k] * part(0, k)).sum();
    std::array::from_fn(|i| std::array::from_fn(|k| part(k, i) / whole))
}

/// From the light of a screen to that of the standard observer.
const TO_XYZ: Rows = [
    [0.412_39, 0.357_58, 0.180_48],
    [0.212_64, 0.715_17, 0.072_19],
    [0.019_33, 0.119_19, 0.950_53],
];
/// And from there to the cones of the eye, as in CIECAM02.
const TO_CONES: Rows = [
    [0.7328, 0.4296, -0.1624],
    [-0.7036, 1.6975, 0.0061],
    [0.0030, 0.0136, 0.9834],
];
/// Where daylight is among all colours.
const DAY: [f32; 2] = [0.312_71, 0.329_02];

/// What light has to be multiplied by, so that white under a cooler or warmer light comes out as white.
pub(super) fn balance(warmth: f32, tint: f32) -> Rows {
    // Along the line of daylight for the first, across it for the second.
    let x = DAY[0] - warmth * if warmth < 0.0 { 0.1 } else { 0.05 };
    let y = 2.87 * x - 3.0 * x * x - 0.275_095_07 + (DAY[1] - 0.329_017) + tint * 0.05;
    let cones = |x: f32, y: f32| turned(TO_CONES, [x / y, 1.0, (1.0 - x - y) / y]);
    let day = cones(DAY[0], 2.87 * DAY[0] - 3.0 * DAY[0] * DAY[0] - 0.275_095_07);
    let was = cones(x, y);
    let into = times(TO_CONES, TO_XYZ);
    let scaled: Rows = std::array::from_fn(|i| into[i].map(|v| v * day[i] / was[i]));
    times(inverse(into), scaled)
}

/// As `grade` in globals.wgsl.
pub(super) fn packed(grade: &Grade, white: f32, (grain, fringe): (f32, f32)) -> [[f32; 4]; 6] {
    let mut rows = balance(grade.warmth.clamp(-1.0, 1.0), grade.tint.clamp(-1.0, 1.0));
    if white != DAYLIGHT {
        rows = times(rows, eyes::white(white));
    }
    let bends = *grade != Grade::default() || white != DAYLIGHT;
    let four = |[r, g, b]: [f32; 3], w: f32| [r, g, b, w];
    [
        four(rows[0], grain),
        four(rows[1], fringe),
        four(rows[2], grade.lookup),
        four(grade.dark, f32::from(u8::from(bends))),
        four(grade.middle, 0.0),
        four(grade.bright, 0.0),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_is_the_same_without_a_change_and_warmer_with_one() {
        let white = |warmth, tint| turned(balance(warmth, tint), [1.0; 3]);
        assert!(white(0.0, 0.0).iter().all(|v| (v - 1.0).abs() < 1e-4));
        let [r, g, b] = white(0.5, 0.0);
        assert!(r > 1.02 && b < 0.9 && r > g && g > b, "{r} {g} {b}");
        let [r, g, b] = white(-0.5, 0.0);
        assert!(r < 0.95 && b > 1.1, "{r} {g} {b}");
        let [r, g, b] = white(0.0, 0.5);
        assert!(g < r && g < b, "{r} {g} {b}");
    }

    fn bent([r, g, b]: [f32; 3]) -> [f32; 3] {
        [r * 0.5 + 0.25 * g, g * g, 1.0 - b]
    }

    /// A file for colours from `low` to `high`.
    fn file(side: usize, low: f32, high: f32) -> String {
        let mut text = format!("# made here\nTITLE \"bent\"\nLUT_3D_SIZE {side}\n");
        if (low, high) != (0.0, 1.0) {
            text += &format!("DOMAIN_MIN {low} {low} {low}\nDOMAIN_MAX {high} {high} {high}\n");
        }
        let at = |i: usize| low + (high - low) * i as f32 / (side - 1) as f32;
        for i in 0..side.pow(3) {
            let color = [i % side, i / side % side, i / side / side].map(at);
            let [r, g, b] = bent(color);
            text += &format!("{r} {g} {b}\n");
        }
        text
    }

    #[test]
    fn files_say_the_same_for_any_range() {
        for (side, low, high) in [(33, 0.0, 1.0), (65, -0.5, 1.5)] {
            let table = Lookup::from_cube(&file(side, low, high)).unwrap();
            for i in 0..200 {
                let color = [0.37, 0.61, 0.83].map(|v: f32| (v * i as f32).fract());
                let (is, wanted) = (table.at(color), bent(color));
                for (is, wanted) in is.iter().zip(wanted) {
                    assert!((is - wanted).abs() < 2e-3, "{color:?}: {is} {wanted}");
                }
            }
        }
    }

    #[test]
    fn a_table_for_each_colour_by_itself_is_read_too() {
        let mut text = "LUT_1D_SIZE 256\n".to_owned();
        for i in 0..256 {
            let v = i as f32 / 255.0;
            text += &format!("{} {} {}\n", v * v, v, 1.0 - v);
        }
        let [r, g, b] = Lookup::from_cube(&text).unwrap().at([0.5, 0.25, 0.75]);
        assert!((r - 0.25).abs() < 1e-3 && (g - 0.25).abs() < 1e-3 && (b - 0.25).abs() < 1e-3);
    }

    #[test]
    fn what_is_wrong_with_a_file_is_said() {
        let says = |text: &str| Lookup::from_cube(text).unwrap_err();
        assert!(says("0 0 0\n").contains("how large"));
        assert!(says("LUT_3D_SIZE 2\n0 0 0\n").contains("needs 8"));
        assert!(says("LUT_3D_SIZE 900\n").contains("line 1"));
        assert!(says("LUT_3D_SIZE 2\n0 zero 0\n").contains("line 2"));
        assert!(says("LUT_3D_SIZE 2\nLUT_1D_SIZE 2\n").contains("two tables"));
    }
}
