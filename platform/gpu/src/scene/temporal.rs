//! Pictures that add up: each has its samples in other places than the ones before, and what those
//! have found goes on to count. See past.wgsl and upscale.wgsl.
use super::light::View;
use super::pipelines::{COUNT, WAY};
use super::renderer::{color_target, extent, texture};
use super::timing::{Part, Stamps};
use super::{Vec3, dot, sub};

/// What the textures of all surfaces are finer by than one sample for each pixel asks for, in levels:
/// samples in several places show more than one does. Surfaces that move get closer to what they are
/// with each step up to here, though fewer samples add up there.
pub(super) const FINER: f32 = 1.0;
/// A camera that turns this far from one picture to the next has jumped, and one that goes this far.
const TURNED: f32 = 0.7;
const JUMPED_M: f32 = 12.0;
/// Seconds after which nothing of a picture is left worth keeping.
const STALE: f32 = 0.5;

/// Numbers from -0.5 to 0.5 that fill a square evenly however many are taken.
fn place(step: u32) -> [f32; 2] {
    // Halton's, from one on, for it starts in a corner.
    let spread = |base: u32| {
        let (mut n, mut share, mut sum) = (step + 1, 1.0, 0.0);
        while n > 0 {
            share /= base as f32;
            sum += share * (n % base) as f32;
            n /= base;
        }
        sum - 0.5
    };
    [spread(2), spread(3)]
}

/// After how many pictures the samples are where they were: once each pixel of the target has had
/// about eight.
fn round(scale: f32) -> u32 {
    ((8.0 / (scale * scale)).ceil() as u32).clamp(8, 64)
}

/// What the next picture has to know of this one.
struct Last {
    view: View,
    seconds: f32,
}

/// What a picture needs to add up with the ones before.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Step {
    /// From metres around the eye to the clip space of the last picture.
    pub before: [f32; 16],
    /// `shift` and `past` in globals.wgsl.
    pub shift: [f32; 4],
    pub past: [f32; 4],
}

/// Where pictures add up.
pub(super) struct Temporal {
    pub size: (u32, u32),
    /// Two by turns, for one cannot be read while it is drawn to.
    pub pictures: [wgpu::TextureView; 2],
    /// How much has added up in each.
    pub counts: [wgpu::TextureView; 2],
    /// What past.wgsl has found for the last picture.
    pub was: Option<wgpu::TextureView>,
    last: Option<Last>,
    /// Pictures since it has begun.
    steps: u32,
}

fn drawn(
    device: &wgpu::Device,
    label: &'static str,
    size: wgpu::Extent3d,
    format: wgpu::TextureFormat,
) -> wgpu::TextureView {
    use wgpu::TextureUsages as Usage;
    let made = device.create_texture(&wgpu::TextureDescriptor {
        usage: Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING,
        ..texture(label, size, format, 1)
    });
    made.create_view(&Default::default())
}

/// Draws what upscale.wgsl adds up, and how much that is. Light is in the format of the scene, for these pictures are
/// as large as the screen, and one is written and read three times for each picture.
pub(super) fn upscaling(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    module: &wgpu::ShaderModule,
    light: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("upscale"),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    crate::render_pipeline(
        device,
        &wgpu::RenderPipelineDescriptor {
            label: Some("upscale"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some("vs_full"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some("fs_upscale"),
                compilation_options: Default::default(),
                targets: &[light, COUNT].map(|format| Some(format.into())),
            }),
            multiview_mask: None,
            cache: None,
        },
    )
}

/// What pictures of one size take turns with.
pub(super) struct Turns {
    /// Where everything was.
    pub ways: [wgpu::TextureView; 2],
    /// Where things that move by themselves were, once something does.
    pub movers: Option<wgpu::TextureView>,
    /// The scene without what is seen through, once there is some of that.
    pub solid: Option<(wgpu::Texture, wgpu::TextureView)>,
}

impl Turns {
    pub(super) fn new(device: &wgpu::Device, inner: (u32, u32)) -> Self {
        Self {
            ways: [(); 2].map(|()| drawn(device, "ways", extent(inner.0, inner.1, 1), WAY)),
            movers: None,
            solid: None,
        }
    }

    pub(super) fn need_movers(&mut self, device: &wgpu::Device, (width, height): (u32, u32)) {
        self.movers
            .get_or_insert_with(|| drawn(device, "movers", extent(width, height, 1), WAY));
    }

    pub(super) fn need_solid(
        &mut self,
        device: &wgpu::Device,
        (width, height): (u32, u32),
        light: wgpu::TextureFormat,
    ) {
        use wgpu::TextureUsages as Usage;
        self.solid.get_or_insert_with(|| {
            let made = device.create_texture(&wgpu::TextureDescriptor {
                usage: Usage::COPY_DST | Usage::TEXTURE_BINDING | Usage::RENDER_ATTACHMENT,
                ..texture("solid scene", extent(width, height, 1), light, 1)
            });
            let view = made.create_view(&Default::default());
            (made, view)
        });
    }
}

impl Temporal {
    pub(super) fn new(device: &wgpu::Device, size: (u32, u32), light: wgpu::TextureFormat) -> Self {
        let whole = extent(size.0, size.1, 1);
        let two = |label, format| [(); 2].map(|()| drawn(device, label, whole, format));
        Self {
            size,
            pictures: two("history", light),
            counts: two("how much has added up", COUNT),
            was: None,
            last: None,
            steps: 0,
        }
    }

    /// Which of the two pictures the next one goes to.
    pub(super) const fn turn(&self) -> usize {
        self.steps as usize % 2
    }

    /// Adds the samples of a picture to those before, into the one whose turn it is.
    pub(super) fn add(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::RenderPipeline,
        from: &wgpu::BindGroup,
        stamps: Stamps,
    ) {
        let turn = self.turn();
        let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("upscale"),
            color_attachments: &[
                Some(color_target(&self.pictures[turn], clear)),
                Some(color_target(&self.counts[turn], clear)),
            ],
            timestamp_writes: stamps.pass(Part::Resolve),
            ..Default::default()
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, from, &[]);
        pass.draw(0..3, 0..1);
    }

    /// Starts over with the next picture.
    pub(super) fn forget(&mut self) {
        self.last = None;
        self.was = None;
        self.steps = 0;
    }

    /// Seconds since the last picture, if there is one that counts.
    pub(super) fn since(&self, seconds: f32) -> Option<f32> {
        self.last.as_ref().map(|last| seconds - last.seconds)
    }

    /// Finds out where the samples of the next picture go and what the last one is good for. `cut` says
    /// that it is good for nothing.
    pub(super) fn begin(
        &mut self,
        view: &View,
        seconds: f32,
        inner: (u32, u32),
        cut: bool,
    ) -> Step {
        let follows = |last: &Last| {
            let gap = sub(view.eye, last.view.eye);
            let since = seconds - last.seconds;
            let wider = view.tan[1] / last.view.tan[1];
            (0.0..STALE).contains(&since)
                && dot(gap, gap) < JUMPED_M * JUMPED_M
                && dot(view.forward, last.view.forward) > TURNED
                && (0.8..1.25).contains(&wider)
        };
        if cut || !self.last.as_ref().is_some_and(follows) {
            self.forget();
        }
        let scale = inner.1 as f32 / self.size.1 as f32;
        let [x, y] = place(self.steps % round(scale));
        let finer = scale.log2() - FINER;
        let last = self.last.as_ref();
        let before = last.map_or(view, |last| &last.view);
        Step {
            before: around(before, view.eye),
            shift: [
                x * 2.0 / inner.0 as f32,
                y * 2.0 / inner.1 as f32,
                // This much along the pattern of interleaved noise it looks new (Jimenez 2016).
                (self.steps % 64) as f32 * 5.588_238,
                finer,
            ],
            past: [
                last.map_or(seconds, |last| last.seconds),
                finer.exp2(),
                f32::from(u8::from(last.is_some())),
                0.0,
            ],
        }
    }

    /// Notes that the picture is drawn.
    pub(super) fn end(&mut self, view: View, seconds: f32, ways: wgpu::TextureView) {
        self.last = Some(Last { view, seconds });
        self.was = Some(ways);
        self.steps += 1;
    }
}

/// The matrix of a view for places counted from `eye`, so that nothing is lost far from the origin.
pub(super) fn around(view: &View, eye: Vec3) -> [f32; 16] {
    let gap = sub(eye, view.eye);
    let rows = [
        view.right.map(|v| v / view.tan[0]),
        view.up.map(|v| v / view.tan[1]),
        [0.0; 3],
        view.forward,
    ];
    let mut out = [0.0; 16];
    for (r, row) in rows.iter().enumerate() {
        for k in 0..3 {
            out[k * 4 + r] = row[k];
        }
        out[12 + r] = dot(*row, gap);
    }
    out[14] = view.near;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::Camera;

    #[test]
    fn samples_fill_a_pixel_evenly() {
        for scale in [1.0, 0.77, 0.5] {
            let count = round(scale);
            let mut cells = [0; 4];
            let mut middle = [0.0; 2];
            for step in 0..count {
                let at = place(step);
                assert!(at.iter().all(|v| (-0.5..0.5).contains(v)), "{at:?}");
                cells[usize::from(at[0] > 0.0) + 2 * usize::from(at[1] > 0.0)] += 1;
                middle = std::array::from_fn(|k| middle[k] + at[k] / count as f32);
            }
            let least = count / 4 - 1;
            assert!(cells.iter().all(|n| *n >= least), "{scale}: {cells:?}");
            assert!(middle.iter().all(|v| v.abs() < 0.07), "{scale}: {middle:?}");
        }
    }

    #[test]
    fn a_place_is_found_where_the_last_picture_had_it() {
        let shows = |view: &View, p: Vec3| {
            let rel = sub(p, view.eye);
            let away = dot(rel, view.forward);
            [
                dot(rel, view.right) / view.tan[0] / away,
                dot(rel, view.up) / view.tan[1] / away,
                away,
            ]
        };
        // Twenty kilometres out, where a float is a millimetre or two apart from the next.
        let camera = |x: f32, look: f32| {
            Camera::look_at([20_000.0 + x, 3.0, 5.0], [20_000.0 + look, 2.0, -9.0], 1.0)
        };
        let [before, now] = [camera(0.0, 0.5), camera(0.25, 1.0)].map(|c| View::new(&c, 1.6));
        let matrix = around(&before, now.eye);
        let p = [20_001.5, 1.0, -4.0];
        let rel = sub(p, now.eye);
        let [x, y, _, w] = std::array::from_fn(|r| {
            (0..3).map(|k| matrix[k * 4 + r] * rel[k]).sum::<f32>() + matrix[12 + r]
        });
        let expected = shows(&before, p);
        for (got, expected) in [x / w, y / w, w].into_iter().zip(expected) {
            assert!((got - expected).abs() < 1e-5, "{got} not {expected}");
        }
    }
}
