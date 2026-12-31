//! Runs the net that cleans noise out of pictures on the graphics card.
//!
//! [`mediaio::clean_net`] has the net and does the same on the processor; `shaders/clean_net.wgsl` has the
//! steps. Cards round otherwise than processors, so the pictures differ in what no eye sees.

use std::sync::{Arc, Mutex, PoisonError};

use bytemuck::{bytes_of, cast_slice};
use mediaio::clean_net::{LEVELS, Layer, Middles, NONE, Net, Seen, WHOLE};
use threads::Pool;
use wgpu::util::DeviceExt;

use crate::pipelines::compute_pipeline;
use crate::{GpuContext, GpuError};

const SHADERS: &str = include_str!("../shaders/clean_net.wgsl");
/// Pixels to a side of what one group of threads does.
const GROUP: u32 = 8;

/// The numbers of one step of the net, on the card.
struct Numbers {
    weights: wgpu::Buffer,
    more: wgpu::Buffer,
    pipeline: wgpu::ComputePipeline,
    /// Vectors of four for each pixel that it writes.
    to: u32,
}

struct Steps {
    begin: Numbers,
    down: Vec<Numbers>,
    up: Vec<Numbers>,
    after: Vec<Numbers>,
    fine: Numbers,
    last: Numbers,
    say: Numbers,
    coarse: Vec<Numbers>,
}

/// One dispatch: what to run with which buffers, and for how many groups.
struct Dispatch {
    pipeline: wgpu::ComputePipeline,
    with: wgpu::BindGroup,
    groups: [u32; 3],
}

/// Everything that only fits pictures of one size.
struct Sized {
    wide: usize,
    high: usize,
    /// Two halves, albedo, normals and depth.
    seen: [wgpu::Buffer; 5],
    middles: wgpu::Buffer,
    cleaned: wgpu::Buffer,
    back: wgpu::Buffer,
    all: Vec<Dispatch>,
}

/// The net on a graphics card.
pub struct CleanNet {
    context: Arc<GpuContext>,
    /// Whether numbers are of two bytes.
    half: bool,
    /// Vectors of four that the net is told for each four pixels.
    known: u32,
    steps: Steps,
    trust: wgpu::ComputePipeline,
    tell: wgpu::ComputePipeline,
    detail: wgpu::ComputePipeline,
    smaller: wgpu::ComputePipeline,
    /// For the full picture and for smaller scales.
    both: [wgpu::ComputePipeline; 2],
    mixed: [wgpu::ComputePipeline; 2],
    /// From one deepness to the next scale, for each scale but the first.
    largest: Vec<wgpu::ComputePipeline>,
    sized: Mutex<Option<Sized>>,
}

/// A number of two bytes, the nearest one.
fn halved(v: f32) -> u16 {
    let sign = ((v.to_bits() >> 16) & 0x8000) as u16;
    let v = v.abs().min(65504.0);
    // Below the smallest whole exponent steps are of one size.
    if v < 6.103_515_6e-5 {
        return sign | (v * 16_777_216.0).round() as u16;
    }
    sign | (((v.to_bits() + 0x0000_1000) >> 13) - (112 << 10)).min(0x7BFF) as u16
}

fn packed(numbers: &[f32], half: bool) -> Vec<u8> {
    if half {
        cast_slice(&numbers.iter().map(|v| halved(*v)).collect::<Vec<u16>>()).to_vec()
    } else {
        cast_slice(numbers).to_vec()
    }
}

/// One part of the shaders, with what is the same for all before it.
fn shader(name: &str, half: bool, constants: &[(&str, usize)]) -> String {
    let mut parts = SHADERS.split("//# ");
    let common = parts.next().unwrap_or_default();
    let own = parts
        .find_map(|part| part.strip_prefix(name))
        .unwrap_or_default();
    let (enable, half) = if half {
        ("enable f16;\n", "f16")
    } else {
        ("", "f32")
    };
    let mut all = format!(
        "{enable}alias half = {half};\nalias half4 = vec4<{half}>;\nalias half4x4 = mat4x4<{half}>;\n\
         const NONE = {NONE:?};\n"
    );
    for (name, value) in constants {
        all += &format!("const {name} = {value}u;\n");
    }
    all + common + own
}

impl CleanNet {
    /// Brings the net to the card.
    ///
    /// # Errors
    /// If the card refuses it.
    pub fn new(context: Arc<GpuContext>, net: &Net) -> Result<Self, GpuError> {
        let device = &context.device;
        let half = context.features.contains(wgpu::Features::SHADER_F16);
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let pipeline = |name: &str, constants: &[(&str, usize)], flags: &str| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl((shader(name, half, constants) + flags).into()),
            });
            compute_pipeline(
                device,
                &wgpu::ComputePipelineDescriptor {
                    label: Some(name),
                    layout: None,
                    module: &module,
                    entry_point: Some(name),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    cache: None,
                },
            )
        };
        let buffer = |label: &str, numbers: &[f32]| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: &packed(numbers, half),
                usage: wgpu::BufferUsages::STORAGE,
            })
        };
        // Weights stand as the shader wants them: for each four outputs all places, for each place all
        // fours of inputs, and there for each input the weights of the four outputs.
        let numbers = |layer: &Layer, below: usize, cut: bool| {
            let (from, to) = (layer.from.div_ceil(4), layer.to.div_ceil(4));
            let one = |o: usize, place: usize, i: usize| {
                if o < layer.to && i < layer.from {
                    layer.weight(o, place, i)
                } else {
                    0.0
                }
            };
            let mut weights = Vec::with_capacity(to * layer.side * layer.side * from * 16);
            for block in 0..to {
                for place in 0..layer.side * layer.side {
                    for i in 0..4 * from {
                        weights.extend((0..4).map(|k| one(4 * block + k, place, i)));
                    }
                }
            }
            let more: Vec<f32> = (0..4 * to)
                .map(|o| if o < layer.to { layer.more(o) } else { 0.0 })
                .collect();
            let constants = [
                ("OWN", from - below / 4),
                ("BELOW", below / 4),
                ("TO", to),
                ("SIDE", layer.side),
            ];
            Numbers {
                weights: buffer("weights of a net", &weights),
                more: buffer("sums of a net", &more),
                pipeline: pipeline("layer", &constants, &format!("const CUT = {cut};\n")),
                to: to as u32,
            }
        };
        let steps = Steps {
            begin: numbers(&net.begin, 0, true),
            down: net.down.iter().map(|l| numbers(l, 0, true)).collect(),
            up: net
                .up
                .iter()
                .zip(&net.down[1..])
                .map(|(l, below)| numbers(l, below.to, true))
                .collect(),
            after: net.after.iter().map(|l| numbers(l, 0, true)).collect(),
            fine: numbers(&net.fine, 0, false),
            last: numbers(&net.last, 0, true),
            say: numbers(&net.say, 0, false),
            coarse: net.coarse.iter().map(|l| numbers(l, 0, false)).collect(),
        };
        let full = |name| {
            [(true, &steps.say, 5), (false, &steps.coarse[0], 3)].map(|(full, says, near)| {
                let deep = [("DEEP", says.to as usize), ("NEAR", near)];
                pipeline(name, &deep, &format!("const FULL = {full};\n"))
            })
        };
        let known = net.begin.from / 4;
        let made = Self {
            half,
            known: known as u32,
            trust: pipeline("trust", &[("DEEP", steps.say.to as usize)], ""),
            tell: pipeline("tell", &[("KNOWN", known)], ""),
            detail: pipeline(
                "detail",
                &[("DETAIL", net.fine.to / 4), ("KNOWN", known)],
                "",
            ),
            smaller: pipeline("smaller", &[], ""),
            both: full("both"),
            mixed: full("mixed"),
            largest: net.down[..LEVELS - 1]
                .iter()
                .map(|l| pipeline("largest", &[("OWN", l.to / 4)], ""))
                .collect(),
            steps,
            sized: Mutex::new(None),
            context: context.clone(),
        };
        if let Some(error) = pollster::block_on(scope.pop()) {
            return Err(GpuError::Rejected(error.to_string()));
        }
        Ok(made)
    }

    /// Buffers and dispatches for pictures of this size.
    fn sized(&self, wide: usize, high: usize) -> Result<Sized, GpuError> {
        let device = &self.context.device;
        let full = [
            wide.next_multiple_of(WHOLE) as u32,
            high.next_multiple_of(WHOLE) as u32,
        ];
        // The size of each scale, the full picture first.
        let of = |scale: usize| full.map(|side| side >> scale);
        let pixels = |scale: usize| u64::from(of(scale)[0]) * u64::from(of(scale)[1]);
        let most = self.context.limits.max_storage_buffer_binding_size;
        let four = if self.half { 8 } else { 16 };
        let deepest = self.steps.last.to.max(self.steps.say.to);
        let largest = pixels(0) * u64::from(deepest) * four;
        if largest > most {
            return Err(GpuError::InvalidInput(format!(
                "a picture of {wide} by {high} is too large to be cleaned on this card at once"
            )));
        }
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let buffer = |label: &str, size: u64, more: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: more,
                mapped_at_creation: false,
            })
        };
        let storage = wgpu::BufferUsages::STORAGE;
        // Numbers of the net on a scale, so many vectors for each pixel.
        let map = |scale: usize, deep: u32| {
            buffer(
                "numbers of a net",
                pixels(scale) * u64::from(deep) * four,
                storage,
            )
        };
        let light = |scale: usize| buffer("light", pixels(scale) * 16, storage);
        let seen = [3, 3, 3, 3, 1].map(|deep| {
            let size = (wide * high * 4 * deep) as u64;
            buffer(
                "what is known of a picture",
                size,
                storage | wgpu::BufferUsages::COPY_DST,
            )
        });
        let middles = buffer(
            "middles of a picture",
            16,
            wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        );

        let sizes: Vec<wgpu::Buffer> = (0..=LEVELS)
            .map(|scale| {
                let [across, down] = of(scale);
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("size of a scale"),
                    contents: bytes_of(&[across, down, wide as u32, high as u32]),
                    usage: wgpu::BufferUsages::UNIFORM,
                })
            })
            .collect();
        let dispatch = |pipeline: &wgpu::ComputePipeline,
                        scale: usize,
                        deep: u32,
                        first: u32,
                        buffers: &[&wgpu::Buffer]| {
            let mut entries = vec![wgpu::BindGroupEntry {
                binding: 0,
                resource: sizes[scale].as_entire_binding(),
            }];
            entries.extend(buffers.iter().zip(first..).map(|(buffer, binding)| {
                wgpu::BindGroupEntry {
                    binding,
                    resource: buffer.as_entire_binding(),
                }
            }));
            let [across, down] = of(scale);
            Dispatch {
                pipeline: pipeline.clone(),
                with: device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("cleaning"),
                    layout: &pipeline.get_bind_group_layout(0),
                    entries: &entries,
                }),
                groups: [across.div_ceil(GROUP), down.div_ceil(GROUP), deep],
            }
        };
        let nothing = map(LEVELS, 1);
        let layer = |step: &Numbers,
                     scale: usize,
                     own: &wgpu::Buffer,
                     below: Option<&wgpu::Buffer>,
                     after: &wgpu::Buffer| {
            let below = below.unwrap_or(&nothing);
            dispatch(
                &step.pipeline,
                scale,
                step.to,
                2,
                &[&step.weights, &step.more, own, below, after],
            )
        };

        let steps = &self.steps;
        // The net has two maps for each of its scales, and writes them in turns: `kept` is what waits for
        // the way up. Its first scale is half as wide as the picture.
        let kept: Vec<_> = (0..LEVELS).map(|i| map(i + 1, steps.down[i].to)).collect();
        let turn: Vec<_> = (0..LEVELS)
            .map(|i| map(i + 1, steps.down[i].to.max(steps.down[i.max(1) - 1].to)))
            .collect();
        let says: Vec<_> = (0..LEVELS)
            .map(|i| map(i + 1, steps.coarse[i].to))
            .collect();
        let known = map(1, self.known);
        let back = map(1, steps.fine.to);
        // Of the full picture: two maps in turns, and what the net says.
        let details = [(); 2].map(|()| map(0, steps.last.to));
        let fine = map(0, steps.say.to);
        let lights: Vec<_> = (0..=LEVELS).map(light).collect();
        let surface = light(0);
        let cleaned: Vec<_> = (0..=LEVELS)
            .map(|scale| {
                let more = if scale == 0 {
                    wgpu::BufferUsages::COPY_SRC
                } else {
                    storage
                };
                buffer("cleaned light", pixels(scale) * 16, storage | more)
            })
            .collect();

        let mut all = Vec::new();
        let mut told = vec![&middles];
        told.extend(&seen);
        told.extend([&known, &lights[0], &surface]);
        let mut tell = dispatch(&self.tell, 0, 1, 1, &told);
        let [across, down] = of(1);
        tell.groups = [across.div_ceil(GROUP), down.div_ceil(GROUP), 1];
        all.push(tell);
        all.push(layer(&steps.begin, 1, &known, None, &turn[0]));
        for i in 0..LEVELS {
            if i > 0 {
                let to = [&kept[i - 1], &turn[i]];
                all.push(dispatch(&self.largest[i - 1], i + 1, 1, 2, &to));
            }
            all.push(layer(&steps.down[i], i + 1, &turn[i], None, &kept[i]));
        }
        let last = LEVELS - 1;
        all.push(layer(
            &steps.coarse[last],
            last + 1,
            &kept[last],
            None,
            &says[last],
        ));
        for i in (0..last).rev() {
            let below = Some(&kept[i + 1]);
            all.push(layer(&steps.up[i], i + 1, &kept[i], below, &turn[i]));
            all.push(layer(&steps.after[i], i + 1, &turn[i], None, &kept[i]));
            all.push(layer(&steps.coarse[i], i + 1, &kept[i], None, &says[i]));
        }
        all.push(layer(&steps.fine, 1, &kept[0], None, &back));
        let [first, second] = &details;
        all.push(dispatch(&self.detail, 0, 1, 2, &[&back, &known, first]));
        all.push(layer(&steps.last, 0, first, None, second));
        all.push(layer(&steps.say, 0, second, None, &fine));

        all.push(dispatch(&self.trust, 0, 1, 2, &[&fine, &lights[0]]));
        for scale in 1..=LEVELS {
            let to = [&lights[scale - 1], &lights[scale]];
            all.push(dispatch(&self.smaller, scale, 1, 2, &to));
        }
        for scale in (0..=LEVELS).rev() {
            let kind = usize::from(scale > 0);
            let says = if scale == 0 { &fine } else { &says[scale - 1] };
            if scale < LEVELS {
                let to = [says, &cleaned[scale + 1], &lights[scale]];
                all.push(dispatch(&self.both[kind], scale, 1, 2, &to));
            }
            if scale == 0 {
                let to = [says, &lights[0], &surface, &cleaned[0]];
                all.push(dispatch(&self.mixed[kind], scale, 1, 2, &to));
            } else {
                let to = [says, &lights[scale], &lights[0], &cleaned[scale]];
                all.push(dispatch(&self.mixed[kind], scale, 1, 2, &to));
            }
        }
        let home = buffer(
            "cleaned picture on its way back",
            pixels(0) * 16,
            wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        );
        for scope in [scope, memory] {
            if let Some(error) = pollster::block_on(scope.pop()) {
                return Err(GpuError::Rejected(error.to_string()));
            }
        }
        let [cleaned, ..] = &cleaned[..] else {
            unreachable!("one for each scale")
        };
        Ok(Sized {
            wide,
            high,
            seen,
            middles,
            cleaned: cleaned.clone(),
            back: home,
            all,
        })
    }

    /// The picture without noise, as [`Net::clean`] makes it. `samples` is how many each pixel had, both
    /// halves together.
    ///
    /// # Errors
    /// If the parts are not of one size, or the card cannot do it.
    pub fn clean(
        &self,
        seen: &Seen<'_>,
        samples: u32,
        pool: &Pool,
    ) -> Result<Vec<[f32; 3]>, GpuError> {
        let high = seen.high().map_err(GpuError::InvalidInput)?;
        let wide = seen.wide;
        let mut slot = self.sized.lock().unwrap_or_else(PoisonError::into_inner);
        if !slot
            .as_ref()
            .is_some_and(|s| (s.wide, s.high) == (wide, high))
        {
            // The old one goes first, so that there is room.
            *slot = None;
            *slot = Some(self.sized(wide, high)?);
        }
        let sized = slot.as_ref().expect("just made");

        let queue = &self.context.queue;
        let device = &self.context.device;
        let size = (wide.next_multiple_of(WHOLE), high.next_multiple_of(WHOLE));
        let middles = Middles::of(seen, high, size, pool);
        let many = samples.max(1).ilog2();
        let rest = f64::from(samples.max(1)) / f64::from(1_u32 << many);
        let many = ((f64::from(many) + rest.log2()) / 8.0) as f32;
        let sharp = f32::from(u8::from(seen.sharp));
        queue.write_buffer(
            &sized.middles,
            0,
            bytes_of(&[middles.bright, middles.far, many, sharp]),
        );
        let light = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
        let number = |v: f32| if v.is_finite() { v } else { 0.0 };
        let halves = [seen.halves.0, seen.halves.1.unwrap_or(seen.halves.0)];
        let three = [halves[0], halves[1], seen.albedo, seen.normal];
        for (i, (from, to)) in three.into_iter().zip(&sized.seen).enumerate() {
            let rows = pool.each(high, |y| {
                let row = from[y * wide..(y + 1) * wide].as_flattened();
                let good = row
                    .iter()
                    .map(|v| if i == 3 { number(*v) } else { light(*v) });
                good.collect::<Vec<f32>>()
            });
            queue.write_buffer(to, 0, cast_slice(&rows.concat()));
        }
        let depth: Vec<f32> = seen.depth.iter().map(|v| light(*v)).collect();
        queue.write_buffer(&sized.seen[4], 0, cast_slice(&depth));

        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        // One after another, so that a screen can be drawn between them.
        for step in &sized.all {
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
                pass.set_pipeline(&step.pipeline);
                pass.set_bind_group(0, &step.with, &[]);
                let [x, y, z] = step.groups;
                pass.dispatch_workgroups(x, y, z);
            }
            crate::submit(queue, Some(encoder.finish()));
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_buffer_to_buffer(&sized.cleaned, 0, &sized.back, 0, sized.back.size());
        crate::submit(queue, Some(encoder.finish()));
        if let Some(error) = pollster::block_on(scope.pop()) {
            return Err(GpuError::Rejected(error.to_string()));
        }

        let slice = sized.back.slice(..);
        let (said, hears) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |done| {
            let _ = said.send(done);
        });
        crate::wait_idle(device);
        hears
            .recv()
            .map_err(|e| GpuError::BufferMap(e.to_string()))?
            .map_err(|e| GpuError::BufferMap(e.to_string()))?;
        let rows = {
            let all = slice
                .get_mapped_range()
                .map_err(|e| GpuError::BufferMap(e.to_string()))?;
            let all: &[[f32; 4]] = cast_slice(&all);
            pool.each(high, |y| {
                let row = &all[y * size.0..][..wide];
                row.iter().map(|c| [c[0], c[1], c[2]]).collect::<Vec<_>>()
            })
        };
        sized.back.unmap();
        if let Some(reason) = self.context.lost() {
            return Err(GpuError::DeviceLost(reason));
        }
        Ok(rows.concat())
    }
}
