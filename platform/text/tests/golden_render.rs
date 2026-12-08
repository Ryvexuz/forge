#[allow(dead_code)]
#[path = "../examples/textcheck/render.rs"]
mod render_cmd;
#[allow(dead_code)]
#[path = "../examples/textcheck/mixed.rs"]
mod mixed;
#[allow(dead_code)]
#[path = "../examples/textcheck/paths.rs"]
mod paths;

use std::path::Path;

use render_cmd::{RenderCase, RenderFault, render_case};
use text::image::{diff_images, read_ppm};

#[test]
fn golden_images_match() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fonts = mixed::load_fonts_ordered(&manifest.join("tests/fonts")).unwrap();

    for (case, file) in [
        (RenderCase::Ligature, "tests/golden/ligature.ppm"),
        (RenderCase::Mixed, "tests/golden/mixed.ppm"),
        (RenderCase::Rich, "tests/golden/rich.ppm"),
    ] {
        let actual = render_case(case, &fonts, RenderFault::None).unwrap();
        let golden = read_ppm(&manifest.join(file)).unwrap();
        let diff = diff_images(&actual, &golden, 0);
        assert_eq!(
            diff.bad_pixels, 0,
            "golden mismatch on {file}: bad_pixels={} max_diff={}",
            diff.bad_pixels, diff.max_diff
        );
        assert_eq!(diff.max_diff, 0);
    }
}

#[test]
fn golden_fault_no_liga_differs() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fonts = mixed::load_fonts_ordered(&manifest.join("tests/fonts")).unwrap();
    let golden = read_ppm(&manifest.join("tests/golden/ligature.ppm")).unwrap();
    let faulted = render_case(RenderCase::Ligature, &fonts, RenderFault::NoLiga).unwrap();
    let diff = diff_images(&faulted, &golden, 0);
    assert!(diff.bad_pixels > 0);
}

#[test]
fn golden_fault_no_bidi_differs() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fonts = mixed::load_fonts_ordered(&manifest.join("tests/fonts")).unwrap();
    let golden = read_ppm(&manifest.join("tests/golden/mixed.ppm")).unwrap();
    let faulted = render_case(RenderCase::Mixed, &fonts, RenderFault::NoBidi).unwrap();
    let diff = diff_images(&faulted, &golden, 0);
    assert!(diff.bad_pixels > 0);
}
