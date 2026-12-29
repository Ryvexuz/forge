//! Clouds with depth. They are worked out for the whole sky in one picture, a part of it in each frame, and the
//! sky shows what lies between the last two that are complete. That is what they light and what mirrors show.
//! What the eye sees is finer: it has a picture of its own, see [`Above`].
use super::light::View;
use super::pipelines::HDR;
use super::renderer::{extent, texture};
use super::temporal::around;
use super::timing::{Part, Stamps};
use super::{CloudLayer, Vec3, dot, sub};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable};
use wgpu::util::{BufferInitDescriptor, DeviceExt};

/// Parts of a picture across and down, one for each frame that has a turn. Half a part takes as long as a whole one, as
/// long as its longest ray.
const PARTS: [u32; 2] = [16, 8];
const ALL_PARTS: u32 = PARTS[0] * PARTS[1];
/// Texels of the picture of their shade along each side, and how many metres of the ground it shows.
const SHADE_SIDE: u32 = 384;
const SHADE_METRES: f32 = 12_000.0;
/// Light that a metre of cloud takes at most.
const THICKNESS: f32 = 0.045;
/// Seconds between frames after which a picture says nothing any more.
const OLD_S: f32 = 20.0;
/// Metres that an eye does not go from one frame to the next.
const JUMP_M: f32 = 400.0;
/// The sine of the height of the sun below which their shade does not get longer.
const LOW_SUN: f32 = 0.06;
/// The cosine of an angle that the sun does not turn from one frame to the next.
const TURN: f32 = 0.999;

/// Laid out as `Job` in clouds.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Job {
    layer: [f32; 4],
    eye: [f32; 4],
    tile: [u32; 4],
    sun: [f32; 4],
    air: [f32; 4],
    dust: [f32; 4],
    toward: [f32; 4],
}

/// Laid out as `Look` in clouds.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Look {
    last: [f32; 16],
    off: [f32; 4],
    turn: [u32; 4],
}

/// Texels along a block of what the eye sees, of which one has a new ray in each frame, and in which order they
/// have their turns, so that those which follow each other are far apart.
const BLOCK: u32 = 4;
const ORDER: [u32; 16] = [0, 10, 2, 8, 5, 15, 7, 13, 1, 11, 3, 9, 4, 14, 6, 12];
/// How much a new ray counts against what was there. Less lets less noise through, and changes come later.
const NEWS: f32 = 0.8;
/// Rays for each texel of a picture that stands alone.
const STILL_RAYS: u32 = 4;

/// Which frames have a turn, when only a part of them has.
#[derive(Clone, Copy, Debug, Default)]
struct Turns(f64);

impl Turns {
    /// Whether the next frame has one. `pace` is the part of them that do, see [`super::governor::Rays::pace`].
    fn next(&mut self, pace: f64) -> bool {
        self.0 += pace;
        let has = self.0 >= 1.0;
        if has {
            self.0 -= 1.0;
        }
        has
    }
}

/// The clouds as one picture shows them, with half as many texels each way. A part of them has new rays in each
/// frame, and the rest is where the last picture had it (Schneider 2015).
pub(super) struct Above {
    pub view: wgpu::TextureView,
    distances: wgpu::TextureView,
    /// What is shown, what is being made and what new rays have found.
    shown: wgpu::Texture,
    made: wgpu::Texture,
    fresh: wgpu::Texture,
    turn: u32,
    turns: Turns,
    /// From where the last one was taken, and how far the clouds had moved by then.
    then: Option<(View, [f32; 2])>,
}

impl Above {
    pub(super) fn new(
        device: &wgpu::Device,
        size: wgpu::Extent3d,
        distances: &wgpu::TextureView,
    ) -> Self {
        use wgpu::TextureUsages as Usage;
        let make = |label, more| {
            device.create_texture(&wgpu::TextureDescriptor {
                usage: Usage::TEXTURE_BINDING | more,
                ..texture(label, size, HDR, 1)
            })
        };
        let shown = make("clouds seen", Usage::COPY_DST);
        Self {
            view: shown.create_view(&Default::default()),
            distances: distances.clone(),
            shown,
            made: make("clouds seen next", Usage::STORAGE_BINDING | Usage::COPY_SRC),
            fresh: make("rays into clouds", Usage::STORAGE_BINDING),
            turn: 0,
            turns: Turns::default(),
            then: None,
        }
    }
}

/// What they look like depends on this, on where the eye is and on how far they have moved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Weather {
    pub layer: CloudLayer,
    /// The share of the sky that they cover.
    pub cover: f32,
    /// Toward the sun, and its light where they are.
    pub sun: Vec3,
    pub light: Vec3,
    /// What a metre of air and of dust takes of the light.
    pub air: Vec3,
    pub dust: Vec3,
}

impl Weather {
    /// Whether this is what comes next and not another time or place. What was made for the one is then of use
    /// until there is something for the other.
    fn follows(&self, last: &Self) -> bool {
        let turned: f32 = (0..3).map(|k| self.sun[k] * last.sun[k]).sum();
        let [now, then] = [self, last].map(|weather| weather.light.iter().sum::<f32>());
        (self.layer.from, self.layer.high) == (last.layer.from, last.layer.high)
            && (self.cover - last.cover).abs() < 0.05
            && turned > TURN
            && (now - then).abs() <= 0.2 * now.max(then) + 0.01
    }

    /// What a pass has to do for a picture from there, beginning with a texel.
    fn job(&self, ctx: &GpuContext, then: Taken, tile: [u32; 2]) -> wgpu::Buffer {
        let with = |v: Vec3, w: f32| [v[0], v[1], v[2], w];
        let place = |k: usize| then.eye[2 * k] - then.moved[k];
        ctx.device.create_buffer_init(&BufferInitDescriptor {
            label: Some("clouds"),
            contents: bytemuck::bytes_of(&Job {
                layer: [
                    self.above(then.eye),
                    self.layer.high.max(50.0),
                    amount(self.cover),
                    THICKNESS,
                ],
                eye: [place(0), place(1), 0.0, SHADE_METRES],
                tile: [tile[0], tile[1], 0, 0],
                sun: with(self.light, self.layer.ice),
                air: with(self.air, 0.0),
                dust: with(self.dust, 1.0 - self.cover),
                toward: with(self.sun, 0.0),
            }),
            usage: wgpu::BufferUsages::UNIFORM,
        })
    }

    /// How far above an eye they begin. One among them sees them from right below.
    fn above(&self, eye: Vec3) -> f32 {
        (self.layer.from - eye[1]).max(50.0)
    }

    /// How high above an eye most of what one sees of them from below is. Measured, by how far their pictures
    /// were off after a while.
    fn middle(&self, eye: Vec3) -> f32 {
        (self.layer.from + 0.2 * self.layer.high - eye[1]).max(50.0)
    }

    /// How far a ray of the sun goes sideways for each metre up.
    fn slope(&self) -> [f32; 2] {
        [0, 2].map(|k| self.sun[k] / self.sun[1].max(LOW_SUN))
    }
}

/// From where a picture and that of the shade were taken, how far the clouds had moved by then, and how far
/// rays of the sun went sideways for each metre up.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Taken {
    eye: Vec3,
    moved: [f32; 2],
    slope: [f32; 2],
}

/// How much of the noise has to become cloud for them to hide that share of a high sun. Measured with the test
/// `clouds_cover_the_share_that_was_asked_for`.
fn amount(cover: f32) -> f32 {
    if cover <= 0.0 {
        return 0.0;
    }
    let off = cover - 0.5;
    let full = ((cover - 0.9) / 0.1).clamp(0.0, 1.0);
    0.465 + 0.36 * off + 0.63 * off * off * off + 0.25 * full * full
}

/// The pictures that there are.
struct State {
    weather: Weather,
    /// What the next picture is made for.
    next: Weather,
    seconds: f32,
    now: Taken,
    /// By layer, of the pictures of the sky and of those of the shade.
    taken: [Taken; 3],
    /// Which layers hold the picture before the last, the last one, and the one being made.
    order: [usize; 3],
    /// How many parts of that are done.
    done: u32,
    turns: Turns,
    /// Everything has to be made at once.
    whole: bool,
}

struct Works {
    clouds: wgpu::ComputePipeline,
    shade: wgpu::ComputePipeline,
    rays: wgpu::ComputePipeline,
    look: wgpu::ComputePipeline,
    shapes: wgpu::TextureView,
    details: wgpu::TextureView,
    sampler: wgpu::Sampler,
    clamped: wgpu::Sampler,
}

pub(super) struct Clouds {
    works: Option<Works>,
    side: u32,
    maps: wgpu::Texture,
    /// All pictures, and the shade.
    pub views: [wgpu::TextureView; 2],
    shade: wgpu::Texture,
    state: Option<State>,
}

fn room(
    device: &wgpu::Device,
    side: u32,
    shade: u32,
) -> ([wgpu::Texture; 2], [wgpu::TextureView; 2]) {
    let make = |label, side, layers| {
        device.create_texture(&wgpu::TextureDescriptor {
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            ..texture(label, extent(side, side, layers), HDR, 1)
        })
    };
    let all = [make("clouds", side, 3), make("shade of clouds", shade, 3)];
    let views = all.each_ref().map(|texture| {
        texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        })
    });
    (all, views)
}

fn works(ctx: &GpuContext, source: &str) -> Works {
    let device = &ctx.device;
    let module = super::pipelines::trusted(
        device,
        wgpu::ShaderModuleDescriptor {
            label: Some("clouds"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        },
    );
    let pipeline = |entry| {
        crate::compute_pipeline(
            device,
            &wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: None,
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            },
        )
    };
    let mut encoder = device.create_command_encoder(&Default::default());
    let mut noise = |entry, side: u32| {
        let pipeline = pipeline(entry);
        let made = device.create_texture(&wgpu::TextureDescriptor {
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            dimension: wgpu::TextureDimension::D3,
            ..texture(
                entry,
                extent(side, side, side),
                wgpu::TextureFormat::Rgba8Unorm,
                1,
            )
        });
        let view = made.create_view(&Default::default());
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(entry),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 7,
                resource: wgpu::BindingResource::TextureView(&view),
            }],
        });
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        let count = side.div_ceil(4);
        pass.dispatch_workgroups(count, count, count);
        view
    };
    let shapes = noise("cs_shapes", 96);
    let details = noise("cs_details", 32);
    crate::submit(&ctx.queue, Some(encoder.finish()));
    Works {
        clouds: pipeline("cs_clouds"),
        shade: pipeline("cs_shade"),
        shapes,
        details,
        rays: pipeline("cs_rays"),
        look: pipeline("cs_look"),
        clamped: device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("clouds seen"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        }),
        sampler: device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("clouds"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        }),
    }
}

/// What the passes read besides their own.
#[derive(Clone, Copy)]
pub(super) struct Given<'a> {
    pub globals: &'a wgpu::Buffer,
    /// The computed sky.
    pub sky: &'a wgpu::TextureView,
}

impl Clouds {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let ([maps, shade], views) = room(device, 1, 1);
        Self {
            works: None,
            side: 0,
            maps,
            views,
            shade,
            state: None,
        }
    }

    /// Makes room for pictures with so many texels along each side, and says whether that is new, in which
    /// case whatever has [`Clouds::views`] bound needs them again.
    pub(super) fn fit(&mut self, ctx: &GpuContext, source: impl Fn() -> String, side: u32) -> bool {
        if self.side == side {
            return false;
        }
        let shade = if side > 0 { SHADE_SIDE } else { 1 };
        let ([maps, shade], views) = room(&ctx.device, side.max(1), shade);
        (self.maps, self.shade, self.views) = (maps, shade, views);
        (self.side, self.state) = (side, None);
        if side > 0 {
            self.works.get_or_insert_with(|| works(ctx, &source()));
        }
        true
    }

    /// There are none in this frame.
    pub(super) fn rest(&mut self) {
        self.state = None;
    }

    /// Goes on to this frame. Says whether everything has to be made at once, because the frame stands
    /// `alone` or because what was there before is of no use.
    pub(super) fn turn(&mut self, weather: Weather, seconds: f32, eye: Vec3, alone: bool) -> bool {
        let drift = weather.layer.drift;
        let mut moved = drift.map(|speed| speed * seconds);
        if let Some(state) = &mut self.state {
            let gone = seconds - state.seconds;
            let gap: f32 = (0..3).map(|k| (state.now.eye[k] - eye[k]).powi(2)).sum();
            let goes_on = !alone && (0.0..OLD_S).contains(&gone) && gap < JUMP_M * JUMP_M;
            if goes_on {
                moved = std::array::from_fn(|k| state.now.moved[k] + drift[k] * gone);
            }
            let now = Taken {
                eye,
                moved,
                slope: weather.slope(),
            };
            if alone && state.whole && state.weather == weather && state.now == now {
                return false;
            }
            if goes_on && weather.follows(&state.weather) {
                (state.now, state.seconds, state.whole) = (now, seconds, false);
                state.weather = weather;
                if state.done == 0 {
                    state.next = weather;
                    state.taken[state.order[2]] = now;
                }
                return false;
            }
        }
        let now = Taken {
            eye,
            moved,
            slope: weather.slope(),
        };
        self.state = Some(State {
            weather,
            next: weather,
            seconds,
            now,
            taken: [now; 3],
            order: [0, 0, 1],
            done: 0,
            turns: Turns::default(),
            whole: true,
        });
        true
    }

    /// `clouds` in globals.wgsl.
    pub(super) fn numbers(&self) -> [[f32; 4]; 5] {
        let Some(state) = &self.state else {
            return [[0.0; 4]; 5];
        };
        let cover = state.weather.cover;
        let now = state.now;
        let middle = state.weather.middle(now.eye);
        let [before, last, _] = state.order;
        let shown = [before, last].map(|at| state.taken[at]);
        let [a, b] = shown.map(|then| {
            [0, 1].map(|k| {
                let went = now.moved[k] - then.moved[k];
                (now.eye[2 * k] - then.eye[2 * k] - went) / middle
            })
        });
        // Where the corner of the shade is by now. It moves with the clouds and with the sun, whose rays all of
        // a cloud is in the way of.
        let within = middle + 0.2 * state.weather.layer.high;
        let [c, d] = shown.map(|then| {
            [0, 1].map(|k| {
                let went = now.moved[k] - then.moved[k] - (now.slope[k] - then.slope[k]) * within;
                then.eye[2 * k] + went - 0.5 * SHADE_METRES
            })
        });
        let share = state.done as f32 / ALL_PARTS as f32;
        [
            [1.0, before as f32, last as f32, share],
            [a[0], a[1], b[0], b[1]],
            [c[0], c[1], d[0], d[1]],
            [now.slope[0], now.slope[1], 1.0 - cover, 1.0 / SHADE_METRES],
            [shown[0].eye[1], shown[1].eye[1], 0.0, 0.0],
        ]
    }

    /// Makes the next part if it has a turn at this `pace`, or everything after [`Clouds::turn`] has asked for that.
    pub(super) fn make(
        &mut self,
        ctx: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        given: Given,
        whole: bool,
        pace: f64,
        stamps: Option<Stamps>,
    ) {
        let (Some(works), Some(state)) = (&self.works, &mut self.state) else {
            return;
        };
        if state.whole && !whole {
            // It is there already.
            return;
        }
        if !whole && !state.turns.next(pace) {
            return;
        }
        let layer = if whole { 0 } else { state.order[2] };
        let weather = state.next;
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("clouds"),
            timestamp_writes: stamps.and_then(|stamps| stamps.compute(Part::Clouds)),
        });
        let mut run = |pipeline: &wgpu::ComputePipeline,
                       job: &wgpu::Buffer,
                       to: &wgpu::TextureView,
                       size: [u32; 2]| {
            use wgpu::BindingResource::{Sampler, TextureView};
            let entries = [
                (0, given.globals.as_entire_binding()),
                (1, Sampler(&works.sampler)),
                (2, TextureView(given.sky)),
                (3, job.as_entire_binding()),
                (4, TextureView(&works.shapes)),
                (5, TextureView(&works.details)),
                (6, TextureView(to)),
            ];
            // The shade does without the sky.
            let wanted =
                |&(binding, _): &(u32, _)| ![0, 2].contains(&binding) || pipeline == &works.clouds;
            let entries: Vec<_> = entries
                .into_iter()
                .filter(wanted)
                .map(|(binding, resource)| wgpu::BindGroupEntry { binding, resource })
                .collect();
            let group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("clouds"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &entries,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(size[0].div_ceil(8), size[1].div_ceil(8), 1);
        };
        let on = |texture: &wgpu::Texture, layer: usize| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: layer as u32,
                array_layer_count: Some(1),
                ..Default::default()
            })
        };
        let parts = if whole { [1; 2] } else { PARTS };
        let part = [state.done % PARTS[0], state.done / PARTS[0]];
        let then = state.taken[layer];
        for (pipeline, texture) in [(&works.shade, &self.shade), (&works.clouds, &self.maps)] {
            let size = parts.map(|count| texture.width() / count);
            let job = weather.job(ctx, then, [part[0] * size[0], part[1] * size[1]]);
            run(pipeline, &job, &on(texture, layer), size);
        }
        if whole {
            return;
        }
        state.done += 1;
        if state.done == ALL_PARTS {
            state.done = 0;
            let [before, last, next] = state.order;
            // The first picture stands for the one before it too.
            let free = if before == last {
                3 - last - next
            } else {
                before
            };
            state.order = [last, next, free];
        }
    }

    /// Works out what a view shows of them, as far as the sky is open. How far things are must be known.
    /// A picture that stands `alone` has all of it at once, and others have new rays if they have a turn at this `pace`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn look(
        &self,
        ctx: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        given: Given,
        above: &mut Above,
        view: &View,
        alone: bool,
        pace: f64,
        stamps: Stamps,
    ) {
        use wgpu::BindingResource::{Sampler, TextureView};
        let (Some(works), Some(state)) = (&self.works, &self.state) else {
            return;
        };
        let now = state.now;
        let job = state.weather.job(ctx, now, [0; 2]);
        let last = above.then.replace((*view, now.moved)).filter(|(last, _)| {
            let way = sub(view.eye, last.eye);
            !alone && !state.whole && dot(way, way) < JUMP_M * JUMP_M
        });
        let middle = state.weather.middle(now.eye);
        let off = last.map_or([0.0; 2], |(last, moved)| {
            [0, 1].map(|k| (view.eye[2 * k] - last.eye[2 * k] - now.moved[k] + moved[k]) / middle)
        });
        let size = above.shown.size();
        let whole = |texture: &wgpu::Texture| texture.create_view(&Default::default());
        let [made, fresh] = [&above.made, &above.fresh].map(whole);
        let fires = alone || above.turns.next(pace);
        let [block, rounds] = if alone { [1, STILL_RAYS] } else { [BLOCK, 1] };
        for round in 0..rounds {
            let turn = if alone { round } else { above.turn };
            let place = ORDER[(turn % (BLOCK * BLOCK)) as usize];
            let (place, moves) = if alone {
                ([0; 2], round)
            } else if !fires {
                // In no block is there such a texel.
                ([BLOCK; 2], 0)
            } else {
                ([place % BLOCK, place / BLOCK], turn / (BLOCK * BLOCK))
            };
            let news = if alone {
                1.0 / (round + 1) as f32
            } else {
                NEWS
            };
            let look = ctx.device.create_buffer_init(&BufferInitDescriptor {
                label: Some("clouds seen"),
                contents: bytemuck::bytes_of(&Look {
                    last: last.map_or_else(
                        || around(view, view.eye),
                        |(last, _)| around(&last, last.eye),
                    ),
                    off: [
                        off[0],
                        off[1],
                        news,
                        f32::from(u8::from(last.is_some() || round > 0)),
                    ],
                    turn: [place[0], place[1], block, moves % 1024],
                }),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("clouds seen"),
                timestamp_writes: stamps.compute(Part::Clouds),
            });
            let mut run = |pipeline: &wgpu::ComputePipeline, entries: &[_], size: [u32; 2]| {
                let entries: Vec<_> = (entries.iter().cloned())
                    .map(|(binding, resource)| wgpu::BindGroupEntry { binding, resource })
                    .collect();
                let group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("clouds seen"),
                    layout: &pipeline.get_bind_group_layout(0),
                    entries: &entries,
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &group, &[]);
                pass.dispatch_workgroups(size[0].div_ceil(8), size[1].div_ceil(8), 1);
            };
            let rays = [
                (0, given.globals.as_entire_binding()),
                (1, Sampler(&works.sampler)),
                (2, TextureView(given.sky)),
                (3, job.as_entire_binding()),
                (4, TextureView(&works.shapes)),
                (5, TextureView(&works.details)),
                (6, TextureView(&fresh)),
                (11, look.as_entire_binding()),
                (12, TextureView(&above.distances)),
            ];
            let size = [size.width, size.height];
            if fires {
                run(&works.rays, &rays, size.map(|side| side.div_ceil(block)));
            }
            let seen = [
                (0, given.globals.as_entire_binding()),
                (6, TextureView(&made)),
                (8, Sampler(&works.clamped)),
                (9, TextureView(&self.views[0])),
                (11, look.as_entire_binding()),
                (13, TextureView(&fresh)),
                (14, TextureView(&above.view)),
            ];
            run(&works.look, &seen, size);
            drop(pass);
            let [from, to] = [&above.made, &above.shown].map(|texture| texture.as_image_copy());
            encoder.copy_texture_to_texture(from, to, above.shown.size());
        }
        above.turn = above.turn.wrapping_add(u32::from(fires));
    }
}
