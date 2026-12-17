use gpu::{GpuError, OffscreenPresenter, shared_context};

fn pattern(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let checker = ((x / 13) ^ (y / 17)) & 1;
            bytes.extend_from_slice(&[
                (x * 255 / width) as u8,
                (y * 255 / height) as u8,
                (checker * 255) as u8,
                ((x + y) & 255) as u8,
            ]);
        }
    }
    bytes
}

#[test]
fn opaque_blit_survives_padded_rows_and_resize() {
    let ctx = shared_context().expect("headless wgpu context");
    let info = ctx.adapter.get_info();
    println!(
        "adapter={:?} backend={:?} driver={:?} driver_info={:?} is_software_fallback={}",
        info.name,
        info.backend,
        info.driver,
        info.driver_info,
        ctx.is_software_fallback()
    );
    let mut presenter = OffscreenPresenter::new(ctx, 1280, 720).unwrap();
    for (width, height) in [(1280, 720), (1279, 720), (1279, 37), (1, 1), (1280, 720)] {
        let mut expected = pattern(width, height);
        presenter.present_rgba8(&expected, width, height).unwrap();
        for px in expected.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let actual = presenter.read_back_rgba8().unwrap();
        assert_eq!(actual.len(), expected.len());
        for (row, (got, want)) in actual
            .chunks_exact(width as usize * 4)
            .zip(expected.chunks_exact(width as usize * 4))
            .enumerate()
        {
            if let Some(byte) = got.iter().zip(want).position(|(a, b)| a != b) {
                panic!(
                    "{width}x{height} row {row}, byte {byte}: got {}, expected {}",
                    got[byte], want[byte]
                );
            }
        }
    }
}

#[test]
fn invalid_input_does_not_replace_the_last_frame() {
    let ctx = shared_context().expect("headless wgpu context");
    for (width, height) in [(0, 1), (1, 0), (u32::MAX, u32::MAX)] {
        assert!(matches!(
            OffscreenPresenter::new(ctx.clone(), width, height),
            Err(GpuError::InvalidInput(_))
        ));
    }
    let mut presenter = OffscreenPresenter::new(ctx, 1, 1).unwrap();
    presenter.present_rgba8(&[1, 2, 3, 0], 1, 1).unwrap();
    for (len, width, height) in [
        (7, 2, 1),
        (5, 1, 1),
        (0, 0, 1),
        (0, 1, 0),
        (0, u32::MAX, u32::MAX),
    ] {
        assert!(matches!(
            presenter.present_rgba8(&vec![0; len], width, height),
            Err(GpuError::InvalidInput(_))
        ));
    }
    assert_eq!(presenter.read_back_rgba8().unwrap(), [1, 2, 3, 255]);
}
