//! What `gpu::flat` draws, pixel by pixel.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gpu::flat::{FlatClip, FlatFrame, FlatQuad, FlatRenderer, FlatSource, Letters};
use gpu::{GpuContext, pollster, shared_context, wgpu};

const STILL: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const WHITE: [f32; 4] = [1.0; 4];

fn serial() -> MutexGuard<'static, ()> {
    static GPU: Mutex<()> = Mutex::new(());
    GPU.lock().unwrap_or_else(PoisonError::into_inner)
}

fn quad(rect: [f32; 4], color: [f32; 4]) -> FlatQuad {
    FlatQuad {
        place: STILL,
        rect,
        part: [0.0, 0.0, 1.0, 1.0],
        colors: [color; 2],
        along: [1.0, 0.0],
        ..FlatQuad::default()
    }
}

struct Paper {
    ctx: Arc<GpuContext>,
    flat: FlatRenderer,
    format: wgpu::TextureFormat,
}

impl Paper {
    fn new(format: wgpu::TextureFormat) -> Self {
        let ctx = shared_context().expect("a Vulkan or DX12 adapter");
        let flat = FlatRenderer::new(ctx.clone(), format);
        Self { ctx, flat, format }
    }

    /// 64 by 64 pixels, black where nothing is drawn.
    fn draw(&mut self, frame: &FlatFrame<'_>) -> Vec<[u8; 4]> {
        let device = &self.ctx.device;
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("paper"),
            size: wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        self.ctx.queue.submit([encoder.finish()]);
        self.flat.render(frame, &view, (64, 64)).unwrap();
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 64 * 256,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        self.ctx.queue.submit([encoder.finish()]);
        buffer.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let data = buffer.get_mapped_range(..).unwrap();
        let error = pollster::block_on(scope.pop());
        assert!(error.is_none(), "{error:?}");
        data.as_chunks::<4>().0.to_vec()
    }

    fn quads(&mut self, quads: &[FlatQuad]) -> Vec<[u8; 4]> {
        self.draw(&FlatFrame {
            quads,
            ..FlatFrame::default()
        })
    }
}

fn paper() -> Paper {
    Paper::new(wgpu::TextureFormat::Rgba8Unorm)
}

fn at(image: &[[u8; 4]], x: usize, y: usize) -> [u8; 3] {
    let [r, g, b, _] = image[y * 64 + x];
    [r, g, b]
}

fn near(a: [u8; 3], b: [u8; 3]) -> bool {
    (0..3).all(|i| a[i].abs_diff(b[i]) <= 2)
}

#[test]
fn a_box_covers_its_pixels_and_no_others() {
    let _gpu = serial();
    let mut paper = paper();
    let image = paper.quads(&[quad([10.0, 20.0, 30.0, 8.0], RED)]);
    for y in 0..64 {
        for x in 0..64 {
            let inside = (10..40).contains(&x) && (20..28).contains(&y);
            let wanted = if inside { [255, 0, 0] } else { [0; 3] };
            assert_eq!(at(&image, x, y), wanted, "{x} {y}");
        }
    }
    // Half a pixel is half as strong, as colour code.
    let image = paper.quads(&[quad([10.5, 20.0, 30.0, 8.0], WHITE)]);
    assert!(near(at(&image, 10, 22), [128; 3]));
    let image = paper.quads(&[quad([0.0, 0.0, 64.0, 64.0], [1.0, 1.0, 1.0, 0.5])]);
    assert!(near(at(&image, 5, 5), [128; 3]));
}

#[test]
fn corners_borders_gradients_and_soft_edges() {
    let _gpu = serial();
    let mut paper = paper();
    let round = FlatQuad {
        radius: [32.0, 32.0, 0.0, 32.0],
        border: 4.0,
        border_color: BLUE,
        ..quad([0.0, 0.0, 64.0, 64.0], RED)
    };
    let image = paper.quads(&[round]);
    // Only the lower right corner is there.
    let corners = [at(&image, 2, 2), at(&image, 61, 2), at(&image, 2, 61)];
    assert_eq!(corners, [[0; 3]; 3]);
    assert_eq!(at(&image, 61, 61), [0, 0, 255]);
    assert_eq!(at(&image, 32, 1), [0, 0, 255]);
    assert_eq!(at(&image, 32, 32), [255, 0, 0]);
    let area = image.iter().filter(|p| p[0] > 128 || p[2] > 128).count() as f32;
    let expected = 64.0 * 64.0 - 3.0 * 32.0 * 32.0 * (1.0 - std::f32::consts::FRAC_PI_4);
    assert!((area - expected).abs() < 12.0, "{area} of {expected}");

    let down = FlatQuad {
        colors: [RED, BLUE],
        along: [0.0, 1.0],
        ..quad([0.0, 0.0, 64.0, 64.0], RED)
    };
    let image = paper.quads(&[down]);
    assert!(near(at(&image, 3, 0), [253, 0, 2]) && near(at(&image, 60, 63), [2, 0, 253]));
    assert!(near(at(&image, 9, 32), [126, 0, 129]));

    let shadow = FlatQuad {
        blur: 8.0,
        ..quad([20.0, 20.0, 24.0, 24.0], WHITE)
    };
    let image = paper.quads(&[shadow]);
    let row: Vec<u8> = (0..32).map(|x| at(&image, x, 32)[0]).collect();
    assert!(row.is_sorted() && row[10] == 0 && row[31] == 255, "{row:?}");
    assert!((100..=155).contains(&row[20]), "{row:?}");
}

#[test]
fn turned_boxes_and_clips() {
    let _gpu = serial();
    let mut paper = paper();
    // A quarter turn around the middle of the picture.
    let turned = FlatQuad {
        place: [0.0, 1.0, -1.0, 0.0, 64.0, 0.0],
        ..quad([0.0, 28.0, 64.0, 8.0], RED)
    };
    let image = paper.quads(&[turned]);
    assert_eq!(at(&image, 32, 2), [255, 0, 0]);
    assert_eq!(at(&image, 2, 32), [0; 3]);
    let clips = [FlatClip {
        back: STILL,
        rect: [16.0, 16.0, 32.0, 32.0],
        radius: [16.0; 4],
    }];
    let quads = [
        FlatQuad {
            clip: Some(0),
            ..quad([0.0, 0.0, 64.0, 64.0], RED)
        },
        quad([0.0, 0.0, 4.0, 4.0], BLUE),
    ];
    let image = paper.draw(&FlatFrame {
        quads: &quads,
        clips: &clips,
        ..FlatFrame::default()
    });
    let red = image.iter().filter(|p| p[0] > 128).count() as f32;
    assert!((red - std::f32::consts::PI * 256.0).abs() < 8.0, "{red}");
    assert_eq!(at(&image, 1, 1), [0, 0, 255]);
}

#[test]
fn letters_and_pictures_keep_their_order() {
    let _gpu = serial();
    let mut paper = paper();
    let mut rgba = Vec::new();
    for y in 0..8 {
        for x in 0..8 {
            rgba.extend(if (x + y) % 2 == 0 {
                [255, 255, 0, 255]
            } else {
                [0; 4]
            });
        }
    }
    let checks = paper.flat.add_picture(8, 8, &rgba).unwrap();
    let green = paper.flat.add_picture(1, 1, &[0, 255, 0, 255]).unwrap();
    assert!(paper.flat.add_picture(2, 2, &[0; 4]).is_err());
    let picture = |number, rect| FlatQuad {
        source: FlatSource::Picture(number),
        ..quad(rect, WHITE)
    };
    // One letter that is a full square in the lower right quarter.
    let pixels: Vec<u8> = (0..16)
        .map(|i| if i % 4 >= 2 && i / 4 >= 2 { 255 } else { 0 })
        .collect();
    let letter = FlatQuad {
        source: FlatSource::Letters,
        part: [0.5, 0.5, 0.5, 0.5],
        ..quad([40.0, 8.0, 2.0, 2.0], RED)
    };
    let quads = [
        picture(checks, [0.0, 0.0, 32.0, 32.0]),
        quad([30.0, 0.0, 20.0, 20.0], BLUE),
        letter,
        picture(green, [46.0, 0.0, 10.0, 10.0]),
        quad([54.0, 0.0, 10.0, 10.0], WHITE),
    ];
    let mut frame = FlatFrame {
        quads: &quads,
        letters: Some(Letters {
            side: 4,
            pixels: &pixels,
            revision: 1,
        }),
        ..FlatFrame::default()
    };
    let image = paper.draw(&frame);
    // Enlarged four times it is smooth. These pixels are an eighth of a square off the middle of
    // theirs both ways, so they have 7/8 * 7/8 + 1/8 * 1/8 of the yellow, and the rest.
    assert!(near(at(&image, 2, 2), [199, 199, 0]));
    assert!(near(at(&image, 6, 2), [56, 56, 0]));
    assert_eq!(at(&image, 31, 2), [0, 0, 255]);
    assert_eq!(at(&image, 40, 8), [255, 0, 0]);
    assert_eq!(at(&image, 42, 8), [0, 0, 255]);
    assert_eq!(at(&image, 48, 2), [0, 255, 0]);
    assert_eq!(at(&image, 55, 2), [255; 3]);
    // Other letters under another revision, in a larger sheet.
    let empty = vec![0; 64];
    frame.letters = Some(Letters {
        side: 8,
        pixels: &empty,
        revision: 2,
    });
    let image = paper.draw(&frame);
    assert_eq!(at(&image, 40, 8), [0, 0, 255]);

    // Shown small, a pattern becomes its mean and does not flicker.
    let image = paper.quads(&[picture(checks, [0.0, 0.0, 2.0, 2.0])]);
    assert!(
        near(at(&image, 0, 0), [128, 128, 0]),
        "{:?}",
        at(&image, 0, 0)
    );
}

#[test]
fn a_target_that_encodes_shows_the_same_colours() {
    let _gpu = serial();
    let grey = [0.2, 0.5, 0.8, 1.0];
    let boxes = [quad([0.0, 0.0, 64.0, 64.0], grey)];
    let plain = paper().quads(&boxes);
    let encoding = Paper::new(wgpu::TextureFormat::Rgba8UnormSrgb).quads(&boxes);
    assert!(near(at(&plain, 9, 9), [51, 128, 204]));
    assert!(near(at(&plain, 9, 9), at(&encoding, 9, 9)));
}
