use color::linear::{linear_to_srgb_u8, srgb_to_linear_f32};
use compositor::{CompGraph, CompOp, ImageRgba};
use mediaio::{
    video::VideoFrame,
    yuv::{rgb_to_yuv_bt709_limited, yuv_bt709_limited_pixel},
};

const W: usize = 160;
const H: usize = 48;
const X: usize = 576;
const Y: usize = 352;

fn rgba(pixel: [u8; 3], alpha: f32) -> [f32; 4] {
    let [r, g, b] = pixel.map(|v| srgb_to_linear_f32(f32::from(v) / 255.));
    [r, g, b, alpha]
}

/// Twenty-five stereo peak windows per picture. The NLE provides one
/// 2,000-sample time slice at 24 fps. Blend the marks in linear light.
pub fn paint(frame: &mut VideoFrame, samples: &[[i16; 2]]) -> Result<(), String> {
    if samples.len() != 2000 || (frame.width, frame.height) != (768, 432) {
        return Err("wrong picture or sound clock".into());
    }
    let levels: Vec<i32> = samples
        .as_chunks::<80>()
        .0
        .iter()
        .map(|s| {
            let peak = s
                .iter()
                .flatten()
                .map(|&x| i32::from(x).abs())
                .max()
                .unwrap();
            (1 + peak / 1100).min(21)
        })
        .collect();
    let mut background = Vec::with_capacity(W * H);
    let mut marks = Vec::with_capacity(W * H);
    for y in 0..H {
        for x in 0..W {
            let yi = (Y + y) * 768 + X + x;
            let ci = (Y + y) / 2 * 384 + (X + x) / 2;
            let p = yuv_bt709_limited_pixel(frame.y[yi], frame.u[ci], frame.v[ci]);
            background.push(rgba([p[0], p[1], p[2]], 1.));
            let bar = x.saturating_sub(6) / 6;
            let mark = (6..156).contains(&x) && x % 6 < 3 && (y as i32 - 24).abs() <= levels[bar];
            marks.push(if mark {
                rgba(
                    if bar % 5 == 0 {
                        [255, 192, 99]
                    } else {
                        [154, 240, 225]
                    },
                    0.94,
                )
            } else {
                [0.; 4]
            });
        }
    }
    let compose = || -> Result<_, Box<dyn std::error::Error>> {
        let mut graph = CompGraph::new(3);
        let bg = graph.add_node(CompOp::Source(ImageRgba::from_pixels(W, H, W, background)?))?;
        let fg = graph.add_node(CompOp::Source(ImageRgba::from_pixels(W, H, W, marks)?))?;
        let root = graph.add_node(CompOp::TransformOver {
            bg,
            fg,
            dx: 0.,
            dy: 0.,
        })?;
        Ok(graph.eval_fused(root)?)
    };
    let result = compose().map_err(|e| e.to_string())?;
    for y in (0..H).step_by(2) {
        for x in (0..W).step_by(2) {
            let mut u = 0u16;
            let mut v = 0u16;
            for (i, j) in [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)] {
                let [r, g, b, _] = result.get(i, j).map(linear_to_srgb_u8);
                let (l, cb, cr) = rgb_to_yuv_bt709_limited(r, g, b);
                frame.y[(Y + j) * 768 + X + i] = l;
                u += u16::from(cb);
                v += u16::from(cr);
            }
            let ci = (Y + y) / 2 * 384 + (X + x) / 2;
            frame.u[ci] = ((u + 2) / 4) as u8;
            frame.v[ci] = ((v + 2) / 4) as u8;
        }
    }
    Ok(())
}

pub fn fade(image: &mut VideoFrame, remaining: usize) {
    for (plane, black) in [(&mut image.y, 16), (&mut image.u, 128), (&mut image.v, 128)] {
        for v in plane.iter_mut() {
            *v = ((usize::from(*v) * remaining + black * (36 - remaining) + 18) / 36) as u8;
        }
    }
}
